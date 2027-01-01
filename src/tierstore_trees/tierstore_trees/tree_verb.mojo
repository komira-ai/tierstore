# =============================================================================
# tree_verb.mojo: the command `tierstore tree put [--config PATH]
# [--key-file PATH] [--ttl DURATION] <DIR>` (crates/tierstore/src/server/
# verbs/tree.rs; docs/design/trees-for-users.md, section 3).
#
# In order: the arguments (a usage error exits 2, `--help` prints the usage
# and exits 0); the node file (`--config`, else the system's), read by
# src/tierstore_config, for its S3 front (the first address, on loopback when
# it is a wildcard), its bucket, region, key file and content-addressed
# folder; the tree of the folder; a warning on stderr for each `[trees]`
# limit of a node the tree passes; the key (`--key-file`, else the node's
# `server.access_key_file`, either form of an access key or a scoped key);
# then the put. On success the id goes to stdout, alone, and the report to
# stderr: `files <n>, folders <n>, bytes <n>, packs <n>, whole objects <n>,
# uploaded <n> bytes in <n> objects, kept until <deleted or a UTC time>`.
# Any failure prints `tierstore tree put: <why>` and exits 1.
#
# Where the command differs from the Rust release's: the usage text is this
# module's, not clap's (the same exit statuses, the same refusals of a time to
# live, of a repeated flag and of a missing value; `--` ends the flags, as
# there); the node file is refused in the Mojo loader's words, which refuse a
# file that serves HTTPS before this command would; and the counts of the
# report are the walk's, not a second reading of the list (the same
# numbers).
# =============================================================================

from std.collections import Optional
from std.sys.info import CompilationTarget

from http_client.scheme_connector import kernel_plain_scheme_connector
from http_core.transport.io_stream import Connector
from tierstore_config import HostFacts, RunFlags, load_config
from tierstore_config.keys import read_access_key
from tstree_codec import NoSpans, TreeListV2
from tstr_codec import TreeLimits

from .folder_tree import FolderTree, ObjectKind, tree_from_folder
from .s3_store import S3TreeStore
from .seams import Dice, Speaker, SystemDice, SystemSpeaker, SystemTicks, Ticks
from .store import TreeStore
from .tree_lock import LockKind
from .tree_put import Done, Put

comptime VERB = "tierstore tree put"
comptime USAGE = "Usage: tierstore tree put [OPTIONS] <DIR>"


def _default_config() -> String:
    """The node file of a node installed on this system."""
    comptime if CompilationTarget.is_macos():
        return String("/usr/local/tierstore/etc/tierstore.toml")
    else:
        return String("/etc/tierstore/config.toml")


# ---- the arguments ----------------------------------------------------------


def _quoted(text: String) -> String:
    """`text` in double quotes, as Rust's `{:?}` writes a string: a quote, a
    backslash, a tab, a line feed, a carriage return and NUL escaped, any
    other control byte as `\\u{..}` in hex."""
    var out = List[UInt8]()
    out.append(34)
    for b in text.as_bytes():
        if b == 34 or b == 92:
            out.append(92)
            out.append(b)
        elif b == 9:
            out.extend("\\t".as_bytes())
        elif b == 10:
            out.extend("\\n".as_bytes())
        elif b == 13:
            out.extend("\\r".as_bytes())
        elif b == 0:
            out.extend("\\0".as_bytes())
        elif b < 32 or b == 127:
            var digits = "0123456789abcdef".as_bytes()
            out.extend("\\u{".as_bytes())
            if b >= 16:
                out.append(digits[Int(b >> 4)])
            out.append(digits[Int(b & 15)])
            out.append(125)
        else:
            out.append(b)
    out.append(34)
    return String(unsafe_from_utf8=Span(out))


def parse_ttl(text: String) raises -> UInt64:
    """A time to live, a number above 0 and a unit (s, m, h or d), in
    seconds."""
    var why = String(_quoted(text), " is not a time to live; use a number above 0 and s, m, h or d, as in 7d")
    var bytes = text.as_bytes()
    var digits = 0
    while digits < len(bytes) and bytes[digits] >= 48 and bytes[digits] <= 57:
        digits += 1
    if digits == 0 or digits == len(bytes):
        raise Error(why)
    var count = UInt64(0)
    for i in range(digits):
        var digit = UInt64(bytes[i] - 48)
        if count > (UInt64.MAX - digit) // 10:
            raise Error(why)
        count = count * 10 + digit
    var unit = String(text[byte=digits:])
    var seconds: UInt64
    if unit == "s":
        seconds = 1
    elif unit == "m":
        seconds = 60
    elif unit == "h":
        seconds = 3600
    elif unit == "d":
        seconds = 86_400
    else:
        raise Error(why)
    if count == 0 or count > UInt64.MAX // seconds:
        raise Error(why)
    return count * seconds


struct PutArgs(Movable):
    """The arguments of `tree put`."""

    var config: String
    var key_file: Optional[String]
    var ttl_s: Optional[UInt64]
    var dir: String
    var help: Bool

    def __init__(out self):
        self.config = _default_config()
        self.key_file = None
        self.ttl_s = None
        self.dir = String()
        self.help = False


def _parse_put_args(argv: List[String]) raises -> PutArgs:
    """The arguments of `tierstore tree put ...`, `argv` from the program's
    name on; raises the usage error."""
    if len(argv) < 3:
        raise Error("error: 'tierstore tree' requires a subcommand but one was not provided")
    if argv[2] != "put":
        raise Error(String("error: unrecognized subcommand '", argv[2], "'"))
    var args = PutArgs()
    var dirs = List[String]()
    var seen = List[String]()
    var i = 3
    while i < len(argv):
        var arg = argv[i]
        i += 1
        if arg == "--":
            while i < len(argv):
                dirs.append(argv[i])
                i += 1
            break
        if arg == "--help" or arg == "-h":
            args.help = True
            continue
        if not arg.startswith("-") or arg == "-":
            dirs.append(arg)
            continue
        var name = arg
        var value = Optional[String](None)
        var eq = arg.find("=").or_else(-1)
        if arg.startswith("--") and eq > 0:
            name = String(arg[byte=0:eq])
            value = String(arg[byte = eq + 1 :])
        if name != "--config" and name != "--key-file" and name != "--ttl":
            raise Error(String("error: unexpected argument '", arg, "' found"))
        var shown = String(name, " <DURATION>") if name == "--ttl" else String(name, " <PATH>")
        if name in seen:
            raise Error(String("error: the argument '", shown, "' cannot be used multiple times"))
        seen.append(name)
        if not value:
            if i >= len(argv):
                raise Error(String("error: a value is required for '", shown, "' but none was supplied"))
            value = argv[i]
            i += 1
        if name == "--config":
            args.config = value.value()
        elif name == "--key-file":
            args.key_file = value
        else:
            try:
                args.ttl_s = parse_ttl(value.value())
            except e:
                raise Error(String("error: invalid value '", value.value(), "' for '--ttl <DURATION>': ", e))
    if args.help:
        return args^
    if len(dirs) == 0:
        raise Error("error: the following required arguments were not provided: <DIR>")
    if len(dirs) > 1:
        raise Error(String("error: unexpected argument '", dirs[1], "' found"))
    args.dir = dirs[0]
    return args^


# ---- the node file ----------------------------------------------------------


@fieldwise_init
struct Node(Copyable, Movable):
    """What a put reads of a node file."""

    var endpoint: String
    """The S3 front, `http://<address>`."""
    var bucket: String
    var region: String
    var key_file: String
    """`server.access_key_file`."""
    var prefix: String
    """The content-addressed folder, `[content_addressed] prefix`."""


def loopback(address: String) -> String:
    """`address`, a socket address in the loader's form, with a wildcard host
    made the loopback of its family."""
    if address.startswith("0.0.0.0:"):
        return String("127.0.0.1:", address[byte=8:])
    comptime ANY6 = "[0:0:0:0:0:0:0:0]:"
    if address.startswith(ANY6):
        return String("[::1]:", address[byte = ANY6.byte_length() :])
    return address


def read_node(path: String, host: HostFacts) raises -> Node:
    """The node file at `path`, as `host` reads it."""
    var loaded = load_config(path, host, RunFlags.none())
    ref settings = loaded.settings
    # The loader refuses a node file without an `s3` interface, and one whose
    # interface has no address.
    var listen = settings.list("interface.s3.addresses")
    return Node(
        String("http://", loopback(listen[0])),
        settings.text("server.bucket"),
        settings.text("server.region"),
        settings.text("server.access_key_file"),
        settings.text("content_addressed.prefix"),
    )


# ---- what is printed --------------------------------------------------------


def utc_seconds(ms: UInt64) -> String:
    """Milliseconds since 1970 as a UTC time to the second,
    `YYYY-MM-DDTHH:MM:SSZ`."""
    var secs = Int(ms // 1000)
    var days = secs // 86_400
    var rest = secs % 86_400
    var z = days + 719_468
    var era = z // 146_097
    var doe = z - era * 146_097
    var yoe = (doe - doe // 1460 + doe // 36_524 - doe // 146_096) // 365
    var doy = doe - (365 * yoe + yoe // 4 - yoe // 100)
    var mp = (5 * doy + 2) // 153
    var day = doy - (153 * mp + 2) // 5 + 1
    var month = mp + 3 if mp < 10 else mp - 9
    var year = yoe + era * 400 + (1 if month <= 2 else 0)
    return String(
        _two(year // 100), _two(year % 100), "-", _two(month), "-", _two(day), "T",
        _two(rest // 3600), ":", _two(rest % 3600 // 60), ":", _two(rest % 60), "Z",
    )


def _two(n: Int) -> String:
    if n < 10:
        return String("0", n)
    return String(n)


@fieldwise_init
struct Limits(Copyable, Movable):
    """The `[trees]` limits of a node that a put warns of."""

    var max_entries: UInt64
    var max_depth: Int
    var max_dir_entries: Int
    var max_bytes: UInt64

    @staticmethod
    def defaults() -> Limits:
        """The defaults of `[trees]`."""
        return Limits((1 << 24) - 1, 4096, 1_000_000, 32 << 30)


def _passes(list: List[UInt8], limits: TreeLimits) -> Optional[String]:
    """Why the list passes `limits`, or none."""
    try:
        var v2 = TreeListV2.open(Span(list))
        var sink = NoSpans()
        _ = v2.build(limits, sink)
    except e:
        return String(e)
    return None


def passed(list: List[UInt8], bytes: UInt64, limits: Limits) -> List[String]:
    """A warning for each limit of `limits` the tree of `list`, whose files
    are `bytes` long, passes: max_entries, max_depth, max_dir_entries, then
    max_bytes."""
    comptime TAIL = "; a node that keeps that limit refuses to mount it"
    var out = List[String]()
    var wide = Int.MAX
    var checks = List[TreeLimits]()
    checks.append(TreeLimits(limits.max_entries, wide, wide))
    checks.append(TreeLimits(UInt64.MAX, limits.max_depth, wide))
    checks.append(TreeLimits(UInt64.MAX, wide, limits.max_dir_entries))
    var names = List[String]()
    names.append(String("trees.max_entries = ", limits.max_entries))
    names.append(String("trees.max_depth = ", limits.max_depth))
    names.append(String("trees.max_dir_entries = ", limits.max_dir_entries))
    for i in range(3):
        var why = _passes(list, checks[i])
        if why:
            out.append(String("the tree passes the [trees] limit ", names[i], ": ", why.value(), TAIL))
    if bytes > limits.max_bytes:
        out.append(
            String("the tree passes the [trees] limit trees.max_bytes = ", limits.max_bytes, ": its files are ", bytes, " bytes", TAIL)
        )
    return out^


def warn_limits[P: Speaker](mut speaker: P, tree: FolderTree, limits: Limits):
    """Says each `[trees]` limit `tree` passes on stderr."""
    for line in passed(tree.list, tree.bytes, limits):
        speaker.print_err(String(VERB, ": warning: ", line))


def finish_put[
    S: TreeStore, T: Ticks, D: Dice, P: Speaker
](mut put: Put[S, T, D, P], dir: String, tree: FolderTree, ttl_s: Optional[UInt64]) -> Int:
    """Puts `tree`, made of the folder `dir`, then prints its id and the
    report, or why it failed: the exit status."""
    var done: Done
    try:
        done = put.put(dir, tree, ttl_s)
    except e:
        put.speaker.print_err(String(VERB, ": ", e))
        return 1
    var packs = 0
    for i in range(len(tree.objects)):
        if tree.objects[i].kind == ObjectKind.PACK:
            packs += 1
    var kept = String("deleted") if done.expiry.never else utc_seconds(done.expiry.at)
    put.speaker.print_out(tree.id.hex())
    put.speaker.print_err(
        String(
            "files ", tree.files, ", folders ", tree.folders, ", bytes ", tree.bytes, ", packs ", packs,
            ", whole objects ", len(tree.objects) - packs, ", uploaded ", done.bytes, " bytes in ", done.objects,
            " objects, kept until ", kept,
        )
    )
    return 0


# ---- the command ------------------------------------------------------------


def tree_main_with[
    C: Connector, T: Ticks, D: Dice, P: Speaker
](
    argv: List[String],
    mk_connector: def () raises thin -> C,
    host_of: def () thin -> HostFacts,
    var ticks: T,
    var dice: D,
    var speaker: P,
) -> Int:
    """`tierstore tree put ...` (`argv` from the program's name on) on the
    connections `mk_connector` makes, the host `host_of` reads once the
    arguments are good, the clock `ticks`, the dice `dice` and the output
    `speaker`: the exit status."""
    var args: PutArgs
    try:
        args = _parse_put_args(argv)
    except e:
        speaker.print_err(String(e))
        speaker.print_err("")
        speaker.print_err(USAGE)
        speaker.print_err("")
        speaker.print_err("For more information, try '--help'.")
        return 2
    if args.help:
        speaker.print_out(USAGE)
        speaker.print_out("")
        speaker.print_out("Puts the folder <DIR> to the node's S3 front as a tree and prints its id.")
        speaker.print_out("")
        speaker.print_out("Options:")
        speaker.print_out("      --config <PATH>      the node file")
        speaker.print_out("      --key-file <PATH>    the key to sign with, in place of server.access_key_file")
        speaker.print_out("      --ttl <DURATION>     keep the tree this long (as in 7d), not until it is deleted")
        return 0
    var host = host_of()
    try:
        var node = read_node(args.config, host)
        var tree = tree_from_folder(args.dir, node.prefix)
        warn_limits(speaker, tree, Limits.defaults())
        var flag = String("--key-file") if args.key_file else String("server.access_key_file")
        var path = args.key_file.value() if args.key_file else node.key_file
        var key = read_access_key(flag, path, host)
        var store = S3TreeStore[C](node.endpoint, node.region, node.bucket, key.id, key.secret, mk_connector)
        var put = Put(store^, ticks^, dice^, speaker.copy(), node.prefix, LockKind.PUT)
        return finish_put(put, args.dir, tree, args.ttl_s)
    except e:
        speaker.print_err(String(VERB, ": ", e))
        return 1


def _system_host() -> HostFacts:
    """This host: its user and its accounts (the loader reads no memory size
    for a put, which serves nothing)."""
    return HostFacts.read(0, String(), "/etc/passwd", "/etc/group")


def tree_main(argv: List[String]) -> Int:
    """`tierstore tree put ...` on this system: its exit status."""
    return tree_main_with(
        argv, kernel_plain_scheme_connector, _system_host, SystemTicks(), SystemDice(), SystemSpeaker()
    )
