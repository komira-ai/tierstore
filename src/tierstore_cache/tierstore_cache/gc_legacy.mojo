# =============================================================================
# gc_legacy.mojo: the verb `tierstore gc legacy --config <file> [--apply]`
# (crates/tierstore/src/server/verbs/gc_legacy.rs): removes the digest-v1
# layout of a cache node's cache directory, the files the new cache
# (`packs-v2/`) does not read.
#
#   tierstore gc legacy --config <file>           say what the legacy layout
#                                                 holds, remove nothing
#   tierstore gc legacy --config <file> --apply   remove it
#
# The cache directory is `local_cache.path` of the file, read as a raw TOML
# table (not the node loader: nothing else in the file is checked, and what the
# file says is never shown in an error). A file without it, or whose
# `local_cache.path` is not a string, is empty or is only ASCII whitespace,
# names no cache directory and is refused with status 2 before anything is
# read or locked (an empty path would name `/.lock` and `/obj` at the root).
# The legacy layout is three directories under the cache directory: `obj/`,
# `.stage/` and `extents-v1/`. Nothing else is touched: not `packs-v2/`, not the lock file `.lock`, no other file. Each
# directory is walked depth first; every file is removed on its own, then each
# directory once it is empty; a symbolic link is removed itself and never
# followed. Without `--apply` the verb reads the directories, says what they
# hold and writes nothing. With it, the verb first takes `<cache>/.lock`
# without waiting (`gc_legacy_lock.mojo`) and holds it for the whole removal:
# a process that holds it makes the verb refuse, status 1, nothing removed.
# The verb lowers its own CPU priority to the lowest (nice 19) once the file
# is read and before it reads a directory; a priority that cannot be lowered
# is a warning.
#
# The exit status is 0 when the verb did what it said, 1 when the lock is held
# or a file could not be read or removed or the output could not be written,
# and 2 for a usage error or a file that names no cache directory.
#
# Where it differs from the Rust release's: a failed system call is worded by
# komira's libc (`EACCES (errno 13)`), where Rust writes the operating
# system's (`Permission denied (os error 13)`), after the same
# `<directory>: `; a directory's names are read all at once (`list_dir`),
# each entry then swept on its own, not streamed; the node file is refused
# above `MAX_CONFIG_BYTES` (1 MiB), and so is a name that is not UTF-8; the
# output and the priority are seams (`GcOut`, `Nicer`) so a test can collect
# the lines and make the lowering fail.
# =============================================================================

from std.collections import Optional
from std.io import BorrowedFileDescriptor
from std.memory import ArcPointer
from std.sys import stderr, stdout

from libc.at_calls import at_cwd, unlinkat
from libc.dir_walk import DirEntry, list_dir
from libc.path_calls import FileKind, FileStat, lstat
from libc.process_calls import setpriority
from toml import TomlKind, parse_toml

from .gc_legacy_args import (
    GcArgs,
    SHOW_GC_HELP,
    SHOW_GC_USAGE_ERROR,
    SHOW_LEGACY_HELP,
    TRY_HELP,
    help_gc,
    help_legacy,
    parse_gc,
)
from .gc_legacy_lock import CacheLock, try_take

comptime VERB = "tierstore gc legacy"
comptime LEGACY_DIRS = 3
"""How many directories make the legacy layout."""
comptime LOCK = ".lock"
"""The lock file of the cache directory, which the process that writes to it
holds."""
comptime PACKS = "packs-v2"
"""The directory of the new cache, which the verb never touches."""
comptime LOWEST = 19
"""The lowest CPU priority, as `nice` counts it."""
comptime MAX_CONFIG_BYTES = 1 << 20
"""The longest node file the verb reads."""


def legacy_dir(index: Int) -> String:
    """The name of legacy directory `index` (0 to 2), in the order they are
    removed: `obj`, `.stage`, `extents-v1`."""
    if index == 0:
        return "obj"
    if index == 1:
        return ".stage"
    return "extents-v1"


# ---- the seams --------------------------------------------------------------


trait GcOut(Copyable, Deinitable, Movable):
    """Where the lines of the verb go."""

    def out_line(mut self, line: String) raises:
        """A line of stdout (without its newline); raises when it cannot be
        written."""
        ...

    def err_line(mut self, line: String):
        """A line of stderr (without its newline); a line that cannot be
        written is lost."""
        ...


trait Nicer(Deinitable, Movable):
    """What lowers the CPU priority of the process."""

    def lower(mut self) raises:
        """Lowers it to the lowest; raises why it could not."""
        ...


struct SystemOut(GcOut):
    """Prints each line as it comes, to the process's stdout and stderr."""

    var stdout: BorrowedFileDescriptor[ImmStaticOrigin]
    var stderr: BorrowedFileDescriptor[ImmStaticOrigin]

    def __init__(out self):
        self.stdout = stdout
        self.stderr = stderr

    def out_line(mut self, line: String) raises:
        print(line, file=self.stdout, flush=True)

    def err_line(mut self, line: String):
        print(line, file=self.stderr, flush=True)


struct SystemNicer(Nicer):
    """`setpriority(2)` of the calling thread to `LOWEST`."""

    def __init__(out self):
        pass

    def lower(mut self) raises:
        try:
            setpriority(LOWEST)
        except e:
            raise Error(String(e))


struct _Lines(Movable):
    var out: List[String]
    var err: List[String]

    def __init__(out self):
        self.out = List[String]()
        self.err = List[String]()


struct GcLines(GcOut):
    """Keeps the lines; every copy keeps them in the same place, so a test
    keeps one copy and hands the other to the verb."""

    var _lines: ArcPointer[_Lines]

    def __init__(out self):
        self._lines = ArcPointer(_Lines())

    def __init__(out self, *, copy: Self):
        self._lines = copy._lines

    def out_line(mut self, line: String) raises:
        self._lines[].out.append(line)

    def err_line(mut self, line: String):
        self._lines[].err.append(line)

    def out_lines(self) -> List[String]:
        """The lines of stdout so far."""
        return self._lines[].out.copy()

    def err_lines(self) -> List[String]:
        """The lines of stderr so far."""
        return self._lines[].err.copy()


struct RefusingOut(GcOut):
    """An output whose stdout refuses every line with `closed`, and whose
    stderr keeps its lines as `GcLines` does."""

    var _lines: ArcPointer[_Lines]

    def __init__(out self):
        self._lines = ArcPointer(_Lines())

    def __init__(out self, *, copy: Self):
        self._lines = copy._lines

    def out_line(mut self, line: String) raises:
        raise Error("closed")

    def err_line(mut self, line: String):
        self._lines[].err.append(line)

    def err_lines(self) -> List[String]:
        """The lines of stderr so far."""
        return self._lines[].err.copy()


struct LoweredNicer(Nicer):
    """A priority that is lowered, as far as a test can tell: nothing is
    changed."""

    var calls: Int

    def __init__(out self):
        self.calls = 0

    def lower(mut self) raises:
        self.calls += 1


struct RefusedNicer(Nicer):
    """A priority that cannot be lowered: `lower` raises `why`."""

    var why: String

    def __init__(out self, why: String):
        self.why = why

    def lower(mut self) raises:
        raise Error(self.why)


# ---- the node file ----------------------------------------------------------


def _blank(text: String) -> Bool:
    """Whether `text` is empty or only ASCII whitespace (space, tab, line
    feed, form feed, carriage return: Rust's `u8::is_ascii_whitespace`)."""
    for b in text.as_bytes():
        if b != 32 and b != 9 and b != 10 and b != 12 and b != 13:
            return False
    return True


def cache_path(config: String) raises -> String:
    """The cache directory the file at `config` names: `local_cache.path`,
    unless it is empty or only ASCII whitespace, which names no directory.
    Raises why not, in the words after `tierstore gc legacy: `."""
    var bytes = List[UInt8]()
    try:
        with open(config, "r") as file:
            bytes = file.read_bytes(MAX_CONFIG_BYTES + 1)
    except e:
        raise Error(String(config, ": ", e))
    if len(bytes) > MAX_CONFIG_BYTES:
        raise Error(String(config, ": the file is longer than ", MAX_CONFIG_BYTES, " bytes"))
    # What the file says is not shown: a file may hold a secret.
    try:
        var table = parse_toml(Span(bytes))
        if table.has("local_cache"):
            ref cache = table.get("local_cache")
            if cache.has("path"):
                ref path = cache.get("path")
                if path.kind() == TomlKind.STRING and not _blank(path.as_string()):
                    return path.as_string()
    except:
        raise Error(String(config, ": the file is not TOML"))
    raise Error("local_cache.path: the file names no cache directory, whose legacy layout the verb removes")


# ---- the sweep --------------------------------------------------------------


@fieldwise_init
struct Tally(Copyable, Movable):
    """What one directory of the legacy layout held: its files (links
    included) and their bytes."""

    var files: UInt64
    var bytes: UInt64


def _why(text: String) -> String:
    """What komira's text of a failed call says of the failure, without the
    call: `EACCES (errno 13)` of `lstat('x'): EACCES (errno 13)`."""
    var at = text.rfind(": ").or_else(-1)
    if at < 0:
        return text
    return String(text[byte = at + 2 :])


def _remove(path: String, directory: Bool) raises:
    try:
        unlinkat(at_cwd(), path, directory)
    except e:
        raise Error(_why(String(e)))


def sweep(path: String, apply: Bool, mut tally: Tally) raises:
    """Counts `path`, and with `apply` removes it: a file or a link is one
    file, a directory is everything under it and then itself. A path that is
    not there counts nothing. Raises the system's words for the first failure,
    and stops there."""
    var meta: Optional[FileStat]
    try:
        meta = lstat(path)
    except e:
        raise Error(_why(String(e)))
    if not meta:
        return
    var seen = meta.value()
    if seen.kind != FileKind.DIRECTORY:
        tally.files += 1
        tally.bytes += UInt64(seen.size)
        if apply:
            _remove(path, False)
        return
    var entries: List[DirEntry]
    try:
        entries = list_dir(path)
    except e:
        raise Error(_why(String(e)))
    for i in range(len(entries)):
        sweep(String(path, "/", entries[i].path), apply, tally)
    if apply:
        _remove(path, True)


# ---- the verb ---------------------------------------------------------------


def lowered[O: GcOut](failure: Optional[String], mut out: O):
    """Says on stderr that the priority could not be lowered, if `failure`
    says why it could not."""
    if failure:
        out.err_line(String(VERB, ": warning: the CPU priority was not lowered: ", failure.value()))


def take_lock(path: String) raises -> CacheLock:
    """The lock of the cache directory `path`, held, or why it cannot be had."""
    var file = String(path, "/", LOCK)
    var held: Optional[CacheLock]
    try:
        held = try_take(file)
    except e:
        raise Error(String(file, ": ", e, "; nothing was removed"))
    if not held:
        raise Error(
            String(
                file,
                " is held by another process, a tierstore that serves this cache: stop it first; nothing was removed",
            )
        )
    return held.take()


def legacy[O: GcOut](path: String, apply: Bool, mut out: O) raises:
    """Counts, and with `apply` removes, the legacy layout of the cache
    directory `path`, saying on `out` what each directory held. Raises why it
    stopped, in the words after `tierstore gc legacy: `."""
    var held = Optional[CacheLock](None)
    if apply:
        held = take_lock(path)
    var done = String("removed") if apply else String("would remove")
    for i in range(LEGACY_DIRS):
        var dir = String(path, "/", legacy_dir(i))
        var tally = Tally(0, 0)
        try:
            sweep(dir, apply, tally)
        except e:
            raise Error(String(dir, ": ", e))
        try:
            out.out_line(String(done, " ", dir, ": ", tally.files, " files, ", tally.bytes, " bytes"))
        except e:
            raise Error(String("writing the output: ", e))
    try:
        out.out_line(String("left as it is: ", path, "/", PACKS))
    except e:
        raise Error(String("writing the output: ", e))
    # The lock is held to here, not released when it is last read.
    _ = held^


def _print_page[O: GcOut](lines: List[String], to_err: Bool, mut out: O):
    for i in range(len(lines)):
        if to_err:
            out.err_line(lines[i])
            continue
        try:
            out.out_line(lines[i])
        except:
            return


def gc_main_with[N: Nicer, O: GcOut](argv: List[String], var out: O, var nicer: N) -> Int:
    """`tierstore gc ...` (`argv` from the program's name on) on the output
    `out` and the priority `nicer` lowers: the exit status."""
    var usage = String()
    var args: GcArgs
    try:
        args = parse_gc(argv, usage)
    except e:
        for line in String(e).split("\n"):
            out.err_line(String(line))
        out.err_line("")
        out.err_line(usage)
        out.err_line("")
        out.err_line(TRY_HELP)
        return 2
    if args.show == SHOW_GC_HELP:
        _print_page(help_gc(), False, out)
        return 0
    if args.show == SHOW_LEGACY_HELP:
        _print_page(help_legacy(), False, out)
        return 0
    if args.show == SHOW_GC_USAGE_ERROR:
        _print_page(help_gc(), True, out)
        return 2
    var path: String
    try:
        path = cache_path(args.config)
    except e:
        out.err_line(String(VERB, ": ", e))
        return 2
    try:
        nicer.lower()
    except e:
        lowered(Optional[String](String(e)), out)
    try:
        legacy(path, args.apply, out)
    except e:
        out.err_line(String(VERB, ": ", e))
        return 1
    return 0


def gc_main(argv: List[String]) -> Int:
    """`tierstore gc ...` on this system: its exit status."""
    return gc_main_with(argv, SystemOut(), SystemNicer())
