# =============================================================================
# test_gc_legacy.mojo: the verb `tierstore gc legacy` (src/tierstore_cache/
# tierstore_cache/gc_legacy.mojo).
#
# It ports crates/tierstore/src/server/verbs/gc_legacy_tests.rs:
#   - a_dry_run_counts_the_legacy_layout_and_removes_nothing
#   - apply_removes_the_legacy_layout_and_leaves_packs_v2_and_the_lock
#   - a_held_cache_lock_refuses_the_removal_and_removes_nothing
#   - legacy_directories_that_are_not_there_count_as_zero
#   - a_cache_directory_that_is_not_there_cannot_be_locked_for_removal
#   - a_link_inside_obj_is_removed_and_its_target_is_kept
#   - a_file_that_names_no_cache_directory_is_refused
#   - a_cache_path_that_is_empty_or_only_spaces_is_refused (here also run in a
#     scratch working directory, which is checked to be left empty)
#   - a_priority_that_cannot_be_lowered_is_a_warning
#   - a_file_that_cannot_be_removed_stops_the_removal_with_status_1
#   - an_output_that_cannot_be_written_is_a_failure
#   - a_directory_that_cannot_be_looked_at_is_a_failure_with_status_1
# (the arguments of the verb are in test_gc_legacy_args.mojo, its help in
# test_gc_legacy_reference.mojo). A system error is komira's words
# (`EACCES (errno 13)`), where the Rust release writes the operating system's
# (`Permission denied (os error 13)`). The two tests that need a directory the
# verb may not read or write are skipped, with the reason printed, when the
# process is root, which the farm's runner may be: root reads and removes
# anything. The same failures are tested another way that holds for root too.
# =============================================================================

from std.collections import Optional
from std.os import chdir, makedirs, remove
from std.pathlib import cwd
from std.testing import assert_equal, assert_true

from libc.at_calls import at_cwd, fchmodat, symlinkat
from libc.dir_walk import walk_dir
from libc.path_calls import FileKind, lstat, readlink
from libc.process_calls import geteuid
from runtime_paths import test_tmpdir

from tierstore_cache.gc_legacy import (
    GcLines,
    LoweredNicer,
    RefusedNicer,
    RefusingOut,
    gc_main_with,
    legacy,
    lowered,
)
from tierstore_cache.gc_legacy_lock import try_take


struct Node(Copyable, Movable):
    """A scratch directory with a configuration file whose `local_cache.path`
    is `cache` under it."""

    var dir: String
    var cache: String
    var config: String

    def __init__(out self, name: String) raises:
        self.dir = String(test_tmpdir(), "/", name)
        makedirs(self.dir, exist_ok=True)
        self.cache = String(self.dir, "/cache")
        self.config = String(self.dir, "/node.toml")
        put(
            self.config,
            String(
                "[server]\nproxy_id = \"c1\"\n\n[local_cache]\npath = \"", self.cache, "\"\nbudget = \"1MiB\"\n"
            ),
        )

    def layout(self) raises:
        """The legacy layout and the files beside it: 2 files of 7 bytes in
        `obj/`, 1 of 5 in `.stage/`, 2 of 6 in `extents-v1/`; and `packs-v2/`,
        `.lock` and a file of another kind."""
        put(String(self.cache, "/obj/ab/cd/abcd"), "hello")
        put(String(self.cache, "/obj/ab/cd/abcd.meta"), "{}")
        put(String(self.cache, "/.stage/fill-1"), "stage")
        put(String(self.cache, "/extents-v1/ef/01/ef01"), "data")
        put(String(self.cache, "/extents-v1/ef/01/ef01.ext"), "[]")
        self.new_layout()

    def new_layout(self) raises:
        """What is not legacy: the new cache's entry, its lock, the
        directory's lock and a socket's stand-in."""
        put(String(self.cache, "/packs-v2/aa/bb/aabb.pack"), "pack bytes")
        put(String(self.cache, "/packs-v2/aa/bb/aabb.jnl"), "journal")
        put(String(self.cache, "/packs-v2/.lock"), "")
        put(String(self.cache, "/.lock"), "")
        put(String(self.cache, "/fill.sock"), "other")

    def said(self, done: String, tallies: List[List[UInt64]]) -> String:
        """The lines a run says for the directories with these tallies
        (files, bytes), in order."""
        var names = List[String]()
        names.append("obj")
        names.append(".stage")
        names.append("extents-v1")
        var text = String()
        for i in range(3):
            text += String(done, " ", self.cache, "/", names[i], ": ", tallies[i][0], " files, ", tallies[i][1], " bytes\n")
        text += String("left as it is: ", self.cache, "/packs-v2\n")
        return text^


def tally(files: UInt64, bytes: UInt64) -> List[UInt64]:
    var out = List[UInt64]()
    out.append(files)
    out.append(bytes)
    return out^


def tallies(a: List[UInt64], b: List[UInt64], c: List[UInt64]) -> List[List[UInt64]]:
    var out = List[List[UInt64]]()
    out.append(a.copy())
    out.append(b.copy())
    out.append(c.copy())
    return out^


def put(path: String, text: String) raises:
    """Writes `text` to `path`, making its directories."""
    var at = path.rfind("/").or_else(-1)
    makedirs(String(path[byte=0:at]), exist_ok=True)
    with open(path, "w") as file:
        file.write(text)


def files(root: String) raises -> String:
    """Every entry under `root` (links as the text of their target), with its
    bytes, one per line, in a fixed order."""
    var text = String()
    var entries = walk_dir(root)
    for i in range(len(entries)):
        var path = String(root, "/", entries[i].path)
        if entries[i].stat.kind == FileKind.SYMLINK:
            text += String("link ", entries[i].path, " -> ", readlink(path), "\n")
        elif entries[i].stat.kind == FileKind.DIRECTORY:
            text += String("dir ", entries[i].path, "\n")
        else:
            with open(path, "r") as file:
                text += String("file ", entries[i].path, " = ", file.read(), "\n")
    return text^


struct Run(Movable):
    var code: Int
    var out: String
    var err: String

    def __init__(out self, code: Int, out_text: String, err_text: String):
        self.code = code
        self.out = out_text
        self.err = err_text


def _text(lines: List[String]) -> String:
    var text = String()
    for i in range(len(lines)):
        text += String(lines[i], "\n")
    return text^


def run_gc(words: List[String]) -> Run:
    """Runs `tierstore gc <words>` on a priority that is lowered and gives its
    status and what it wrote to stdout and stderr."""
    var argv = List[String]()
    argv.append("tierstore")
    argv.append("gc")
    for i in range(len(words)):
        argv.append(words[i])
    var lines = GcLines()
    var code = gc_main_with(argv, lines.copy(), LoweredNicer())
    return Run(code, _text(lines.out_lines()), _text(lines.err_lines()))


def legacy_argv(node: Node) -> List[String]:
    """`tierstore gc legacy --config <file>`, from the program's name on."""
    var argv = List[String]()
    argv.append("tierstore")
    argv.append("gc")
    argv.append("legacy")
    argv.append("--config")
    argv.append(node.config)
    return argv^


def run_legacy(node: Node, extra: String = "") -> Run:
    """`gc legacy --config <file>` and `extra`."""
    var words = List[String]()
    words.append("legacy")
    words.append("--config")
    words.append(node.config)
    if extra.byte_length() > 0:
        words.append(extra)
    return run_gc(words)


def test_a_dry_run_counts_the_legacy_layout_and_removes_nothing() raises:
    """A run without `--apply` says, for each legacy directory, its files and
    bytes, writes nothing to stderr, and leaves every file of the cache
    directory as it was. Catches a dry run that removes, or counts a file
    wrongly."""
    var node = Node("gc-legacy-dry")
    node.layout()
    var before = files(node.cache)
    var got = run_legacy(node)
    assert_equal(got.code, 0, got.err)
    assert_equal(got.out, node.said("would remove", tallies(tally(2, 7), tally(1, 5), tally(2, 6))))
    assert_equal(got.err, "")
    assert_equal(files(node.cache), before)


def test_apply_removes_the_legacy_layout_and_leaves_packs_v2_and_the_lock() raises:
    """`--apply` removes `obj/`, `.stage/` and `extents-v1/` with everything
    in them, says what it removed, leaves `packs-v2/` (its pack, journal and
    lock), `.lock` and the other file byte for byte, and frees the lock when it
    is done. Catches a removal that reaches the new cache or the lock file, or
    keeps the lock."""
    var node = Node("gc-legacy-apply")
    node.layout()
    var got = run_legacy(node, "--apply")
    assert_equal(got.code, 0, got.err)
    assert_equal(got.out, node.said("removed", tallies(tally(2, 7), tally(1, 5), tally(2, 6))))
    assert_equal(got.err, "")
    assert_true(not lstat(String(node.cache, "/obj")))
    assert_true(not lstat(String(node.cache, "/.stage")))
    assert_true(not lstat(String(node.cache, "/extents-v1")))
    var expected = String(
        "file .lock = \n",
        "file fill.sock = other\n",
        "file packs-v2/.lock = \n",
        "file packs-v2/aa/bb/aabb.jnl = journal\n",
        "file packs-v2/aa/bb/aabb.pack = pack bytes\n",
        "dir packs-v2/aa/bb\n",
        "dir packs-v2/aa\n",
        "dir packs-v2\n",
    )
    assert_equal(files(node.cache), expected)
    var again = try_take(String(node.cache, "/.lock"))
    assert_true(Bool(again), "the lock is free once the verb is done")
    _ = again^


def test_a_second_apply_finds_nothing_to_remove() raises:
    """Once the layout is removed, another `--apply` says zero files and bytes
    for each directory and succeeds. Catches a removal that fails on what is
    already gone."""
    var node = Node("gc-legacy-twice")
    node.layout()
    var first = run_legacy(node, "--apply")
    assert_equal(first.code, 0, first.err)
    var second = run_legacy(node, "--apply")
    assert_equal(second.code, 0, second.err)
    assert_equal(second.out, node.said("removed", tallies(tally(0, 0), tally(0, 0), tally(0, 0))))


def test_a_legacy_directory_that_is_a_file_counts_as_one_file() raises:
    """A file where `obj/` should be is one file of its bytes, removed with
    `--apply` and kept without it. Catches a sweep that takes only
    directories."""
    var node = Node("gc-legacy-plain")
    put(String(node.cache, "/obj"), "abc")
    var dry = run_legacy(node)
    assert_equal(dry.code, 0, dry.err)
    assert_equal(dry.out, node.said("would remove", tallies(tally(1, 3), tally(0, 0), tally(0, 0))))
    assert_true(Bool(lstat(String(node.cache, "/obj"))))
    var applied = run_legacy(node, "--apply")
    assert_equal(applied.code, 0, applied.err)
    assert_equal(applied.out, node.said("removed", tallies(tally(1, 3), tally(0, 0), tally(0, 0))))
    assert_true(not lstat(String(node.cache, "/obj")))


def test_a_held_cache_lock_refuses_the_removal_and_removes_nothing() raises:
    """While another open file holds the cache directory's `.lock` (a
    tierstore that serves the cache), `--apply` is status 1, says the lock is
    held, writes nothing to stdout and removes nothing; a dry run takes no
    lock and succeeds. Catches a removal that does not take the lock, or
    waits for it."""
    var node = Node("gc-legacy-held")
    node.layout()
    var before = files(node.cache)
    var lock_file = String(node.cache, "/.lock")
    var held = try_take(lock_file)
    assert_true(Bool(held))
    var got = run_legacy(node, "--apply")
    assert_equal(got.code, 1)
    assert_equal(got.out, "")
    assert_equal(
        got.err,
        String(
            "tierstore gc legacy: ",
            lock_file,
            " is held by another process, a tierstore that serves this cache: stop it first; nothing was removed\n",
        ),
    )
    assert_equal(files(node.cache), before)
    var dry = run_legacy(node)
    assert_equal(dry.code, 0, dry.err)
    _ = held^


def test_legacy_directories_that_are_not_there_count_as_zero() raises:
    """Legacy directories that are not there count as zero files and bytes,
    with and without `--apply`, and the new layout is left. Catches a missing
    directory taken for a failure."""
    var node = Node("gc-legacy-none")
    node.new_layout()
    var before = files(node.cache)
    var dry = run_legacy(node)
    assert_equal(dry.code, 0, dry.err)
    assert_equal(dry.out, node.said("would remove", tallies(tally(0, 0), tally(0, 0), tally(0, 0))))
    var applied = run_legacy(node, "--apply")
    assert_equal(applied.code, 0, applied.err)
    assert_equal(applied.out, node.said("removed", tallies(tally(0, 0), tally(0, 0), tally(0, 0))))
    assert_equal(files(node.cache), before)


def test_a_cache_directory_that_is_not_there_cannot_be_locked_for_removal() raises:
    """A cache directory that is not there is zero for a dry run, and
    `--apply`, which cannot take its lock, is status 1, says so after the lock
    file's name, and makes nothing. Catches a lock that makes the cache
    directory, or a removal that goes on without the lock."""
    var node = Node("gc-legacy-missing")
    var dry = run_legacy(node)
    assert_equal(dry.code, 0, dry.err)
    assert_equal(dry.out, node.said("would remove", tallies(tally(0, 0), tally(0, 0), tally(0, 0))))
    var got = run_legacy(node, "--apply")
    assert_equal(got.code, 1)
    assert_equal(got.out, "")
    var prefix = String("tierstore gc legacy: ", node.cache, "/.lock: ")
    assert_true(got.err.startswith(prefix), got.err)
    assert_true(got.err.endswith("; nothing was removed\n"), got.err)
    assert_true(not lstat(node.cache))


def test_a_link_inside_obj_is_removed_and_its_target_is_kept() raises:
    """A link inside `obj/`, to a file and to a directory outside the cache,
    is removed as a file of its own, counted with the length of the link, and
    neither target is touched. Catches a sweep that follows a link."""
    var node = Node("gc-legacy-link")
    var outside = String(node.dir, "/outside")
    put(String(outside, "/keep"), "keep me")
    makedirs(String(node.cache, "/obj/ab"), exist_ok=True)
    var file_link = String(node.cache, "/obj/ab/file")
    var dir_link = String(node.cache, "/obj/ab/dir")
    symlinkat(String(outside, "/keep"), at_cwd(), file_link)
    symlinkat(outside, at_cwd(), dir_link)
    var lengths = UInt64(lstat(file_link).value().size + lstat(dir_link).value().size)
    var got = run_legacy(node, "--apply")
    assert_equal(got.code, 0, got.err)
    assert_equal(got.out, node.said("removed", tallies(tally(2, lengths), tally(0, 0), tally(0, 0))))
    assert_true(not lstat(String(node.cache, "/obj")))
    assert_equal(files(outside), "file keep = keep me\n")


def test_a_file_that_names_no_cache_directory_is_refused() raises:
    """A file with no `[local_cache]` path, a path that is not a string, a
    file that is not TOML and a file that is not there are status 2, and the
    message names the key or the file, never what the file says. Catches a
    secret of the file in an error, or a missing key taken for a path."""
    var node = Node("gc-legacy-config")
    var no_path = String(
        "tierstore gc legacy: local_cache.path: the file names no cache directory, whose legacy layout the verb removes\n"
    )
    put(node.config, "[server]\nproxy_id = \"c1\"\n")
    var none = run_legacy(node)
    assert_equal(none.code, 2)
    assert_equal(none.err, no_path)
    assert_equal(none.out, "")
    put(node.config, "[local_cache]\npath = 3\n")
    var number = run_legacy(node)
    assert_equal(number.code, 2)
    assert_equal(number.err, no_path)
    put(node.config, "[local_cache\nsecret = \"s3cr3t\"\n")
    var bad = run_legacy(node)
    assert_equal(bad.code, 2)
    assert_equal(bad.err, String("tierstore gc legacy: ", node.config, ": the file is not TOML\n"))
    remove(node.config)
    var gone = run_legacy(node)
    assert_equal(gone.code, 2)
    assert_true(gone.err.startswith(String("tierstore gc legacy: ", node.config, ": ")), gone.err)


def test_a_cache_path_that_is_empty_or_only_spaces_is_refused() raises:
    """A `local_cache.path` that is there but empty, only spaces, or only
    spaces and a tab is refused as a missing one is: status 2, the same
    message, nothing on stdout, in a dry run and with `--apply`. Each run is
    made in a scratch working directory, which is still empty afterwards (no
    `.lock` taken there, no `obj`, `.stage` or `extents-v1` read or made), and
    the node's directory holds only its file and that directory. Each dry run
    comes before its `--apply`, and each run is checked before the next, so on
    a verb that took the path the first dry run fails and no `--apply` runs.
    Catches an empty path taken as the root (`/.lock`, `/obj`) or as the
    working directory."""
    var home = String(cwd())
    var node = Node("gc-legacy-empty-path")
    # The runner's TEST_TMPDIR may be relative, and the runs are made from
    # another directory: every path the test names there is absolute.
    if not node.dir.startswith("/"):
        node.dir = String(home, "/", node.dir)
        node.config = String(home, "/", node.config)
    var work = String(node.dir, "/work")
    makedirs(work, exist_ok=True)
    var no_path = String(
        "tierstore gc legacy: local_cache.path: the file names no cache directory, whose legacy layout the verb removes\n"
    )
    var paths = List[String]()
    paths.append("\"\"")
    paths.append("\"   \"")
    paths.append("\" \\t \"")
    chdir(work)
    for i in range(len(paths)):
        var text = String("[local_cache]\npath = ", paths[i], "\nbudget = \"1MiB\"\n")
        put(node.config, text)
        var dry = run_legacy(node)
        assert_equal(dry.code, 2, paths[i])
        assert_equal(dry.out, "", paths[i])
        assert_equal(dry.err, no_path, paths[i])
        assert_equal(files(work), "", paths[i])
        var apply = run_legacy(node, "--apply")
        assert_equal(apply.code, 2, paths[i])
        assert_equal(apply.out, "", paths[i])
        assert_equal(apply.err, no_path, paths[i])
        assert_equal(files(work), "", paths[i])
        assert_equal(files(node.dir), String("file node.toml = ", text, "\ndir work\n"), paths[i])
    chdir(home)


def test_a_relative_cache_path_is_taken_as_it_is() raises:
    """The verb reads `local_cache.path` raw, as the Rust release does: a
    relative path is a directory under the working directory, and nothing else
    of the file is checked. Catches a loader that refuses what the Rust verb
    accepts."""
    var node = Node("gc-legacy-relative")
    put(node.config, "[local_cache]\npath = \"gc-legacy-no-such-dir\"\n")
    var got = run_legacy(node)
    assert_equal(got.code, 0, got.err)
    assert_true(got.out.startswith("would remove gc-legacy-no-such-dir/obj: 0 files, 0 bytes\n"), got.out)
    assert_true(got.out.endswith("left as it is: gc-legacy-no-such-dir/packs-v2\n"), got.out)


def test_a_priority_that_cannot_be_lowered_is_a_warning() raises:
    """A priority that could not be lowered is one warning on stderr, before
    the verb reads a directory, and the run goes on; a priority that was
    lowered says nothing; a file that is refused is refused before the
    priority is touched. Catches a warning that is dropped, that stops the
    run, or that comes with a refusal of the file."""
    var lines = GcLines()
    var copy = lines.copy()
    lowered(Optional[String]("EPERM (errno 1)"), copy)
    assert_equal(
        _text(lines.err_lines()),
        "tierstore gc legacy: warning: the CPU priority was not lowered: EPERM (errno 1)\n",
    )
    var quiet = GcLines()
    var quiet_copy = quiet.copy()
    lowered(Optional[String](None), quiet_copy)
    assert_equal(len(quiet.err_lines()), 0)
    assert_equal(len(quiet.out_lines()), 0)

    var node = Node("gc-legacy-nice")
    node.layout()
    var argv = legacy_argv(node)
    var refused = GcLines()
    var code = gc_main_with(argv, refused.copy(), RefusedNicer("EACCES (errno 13)"))
    assert_equal(code, 0)
    assert_equal(
        _text(refused.err_lines()),
        "tierstore gc legacy: warning: the CPU priority was not lowered: EACCES (errno 13)\n",
    )
    assert_equal(len(refused.out_lines()), 4)

    put(node.config, "[server]\n")
    var bad = GcLines()
    var bad_code = gc_main_with(argv, bad.copy(), RefusedNicer("EACCES (errno 13)"))
    assert_equal(bad_code, 2)
    assert_equal(len(bad.err_lines()), 1)


def test_a_file_that_cannot_be_removed_stops_the_removal_with_status_1() raises:
    """A file the verb cannot remove (its directory may not be written) stops
    the removal with status 1 and a message naming the legacy directory and the
    system's error, and what was not reached is left. Skipped for root, which
    removes anything. Catches a removal that goes past a failure or hides it."""
    if geteuid() == 0:
        print("skipped: the process is root, which may write any directory, so no directory refuses a removal")
        return
    var node = Node("gc-legacy-unremovable")
    put(String(node.cache, "/obj/ab/x"), "kept")
    var locked = String(node.cache, "/obj/ab")
    fchmodat(at_cwd(), locked, 0o500)
    var got = run_legacy(node, "--apply")
    fchmodat(at_cwd(), locked, 0o755)
    assert_equal(got.code, 1)
    assert_equal(got.err, String("tierstore gc legacy: ", node.cache, "/obj: EACCES (errno 13)\n"))
    with open(String(node.cache, "/obj/ab/x"), "r") as file:
        assert_equal(file.read(), "kept")


def test_an_output_that_cannot_be_written_is_a_failure() raises:
    """An output that cannot be written is the verb's failure, naming the
    output, from `legacy` and as status 1 from the verb. Catches a write error
    that is ignored."""
    var node = Node("gc-legacy-output")
    var refusing = RefusingOut()
    var message = String()
    try:
        legacy(node.cache, False, refusing)
    except e:
        message = String(e)
    assert_equal(message, "writing the output: closed")
    var argv = legacy_argv(node)
    var again = RefusingOut()
    assert_equal(gc_main_with(argv, again.copy(), LoweredNicer()), 1)
    assert_equal(_text(again.err_lines()), "tierstore gc legacy: writing the output: closed\n")


def test_a_directory_that_cannot_be_looked_at_is_a_failure_with_status_1() raises:
    """A legacy directory the verb cannot look at is a failure with status 1
    naming it, in a dry run too, and nothing is removed: with the cache
    directory a file (for any process), and with the cache directory not
    searchable (skipped for root, which searches anything). Catches an
    unreadable directory counted as zero."""
    var node = Node("gc-legacy-unsearchable")
    put(node.cache, "not a directory")
    var plain = run_legacy(node)
    assert_equal(plain.code, 1)
    assert_equal(plain.out, "")
    assert_equal(plain.err, String("tierstore gc legacy: ", node.cache, "/obj: ENOTDIR (errno 20)\n"))
    with open(node.cache, "r") as file:
        assert_equal(file.read(), "not a directory")
    if geteuid() == 0:
        print("skipped: the process is root, which may search any directory, so no directory refuses a look")
        return
    var other = Node("gc-legacy-unsearchable-mode")
    put(String(other.cache, "/obj/ab/x"), "kept")
    fchmodat(at_cwd(), other.cache, 0o600)
    var got = run_legacy(other)
    fchmodat(at_cwd(), other.cache, 0o755)
    assert_equal(got.code, 1)
    assert_equal(got.out, "")
    assert_equal(got.err, String("tierstore gc legacy: ", other.cache, "/obj: EACCES (errno 13)\n"))
    with open(String(other.cache, "/obj/ab/x"), "r") as file:
        assert_equal(file.read(), "kept")


def main() raises:
    test_a_dry_run_counts_the_legacy_layout_and_removes_nothing()
    test_apply_removes_the_legacy_layout_and_leaves_packs_v2_and_the_lock()
    test_a_second_apply_finds_nothing_to_remove()
    test_a_legacy_directory_that_is_a_file_counts_as_one_file()
    test_a_held_cache_lock_refuses_the_removal_and_removes_nothing()
    test_legacy_directories_that_are_not_there_count_as_zero()
    test_a_cache_directory_that_is_not_there_cannot_be_locked_for_removal()
    test_a_link_inside_obj_is_removed_and_its_target_is_kept()
    test_a_file_that_names_no_cache_directory_is_refused()
    test_a_cache_path_that_is_empty_or_only_spaces_is_refused()
    test_a_relative_cache_path_is_taken_as_it_is()
    test_a_priority_that_cannot_be_lowered_is_a_warning()
    test_a_file_that_cannot_be_removed_stops_the_removal_with_status_1()
    test_an_output_that_cannot_be_written_is_a_failure()
    test_a_directory_that_cannot_be_looked_at_is_a_failure_with_status_1()
    print("test_gc_legacy: PASS")
