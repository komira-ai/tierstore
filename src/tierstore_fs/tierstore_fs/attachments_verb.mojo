# =============================================================================
# attachments_verb.mojo: the command `tierstore attachments --config PATH`
# (crates/tierstore/src/server/verbs/attachments.rs; the server's side of its
# line protocol is crates/tierstore/src/server/treefs/control.rs).
#
# In order: the arguments (a usage error exits 2, `--help` prints the page of
# the command reference and exits 0); the node file (`--config`, needed),
# loaded whole by src/tierstore_config as a start loads it, for the control
# socket of its fs interface (`fs.control_socket`; a file with none is
# refused); then one request on that socket: `attachments` and a line feed,
# one line of JSON answered. Each element of the answer's `attachments` is
# one line on stdout, `<tree> <run>`, in the order the node gives (the order
# of the runs). A file that does not load, or has no fs interface, exits 2; a
# socket that cannot be asked, that hangs up, that answers what is not JSON or
# a line longer than 64 KiB (the most the server answers), or that answers
# `"ok": false`, exits 1 with `tierstore attachments: the control socket
# <path>: <why>`. The command serves nothing and changes nothing.
#
# Where the command differs from the Rust release's: the usage errors are
# this module's mimicry of clap's (the same lines for a flag that is not
# known, a value that is missing and a flag given twice); the reason a
# socket cannot be asked is komira's (`unix_connect('<path>'): <errno text>
# (errno N)`, and the JSON parser's `JsonError: ...`), not Rust's io::Error
# and serde_json's; a hang-up before any byte has its own words; the
# answer is read to its first line feed in chunks and refused past 64 KiB (the
# Rust release reads a line of any length); the output goes through the
# Speaker, which cannot fail, so there is no `writing the output` refusal.
# =============================================================================

from std.collections import Optional

from json import JsonValue, parse_json_bytes
from libc.unix_socket import recv_frame, send_frame, unix_connect
from tierstore_config import HostFacts, RunFlags, load_config
from tierstore_trees.seams import Speaker, SystemSpeaker

comptime VERB = "tierstore attachments"
comptime USAGE = "Usage: tierstore attachments [OPTIONS]"
comptime NO_FS_INTERFACE = 'the file has no [[interface]] with type = "fs": there is no file system whose attachments could be listed'
comptime MOST_ANSWER = 64 * 1024
"""The longest line the control socket answers, without its line feed."""
comptime _CHUNK = 4096

def help_page() -> String:
    """The page of `tierstore attachments --help`, which the command
    reference holds (crates/tierstore/tests/command_reference.md), without
    its last line feed."""
    return String(
        "The attachments of the virtual build file system of a node; it serves nothing\n",
        "\n",
        USAGE,
        "\n",
        "\n",
        "Options:\n",
        "      --config <CONFIG>  The node's configuration file, which has an `[[interface]]` with `type = \"fs\"` (needed)\n",
        "  -h, --help             Print help",
    )


# ---- the arguments ----------------------------------------------------------


struct AttachmentsArgs(Movable):
    """The arguments of `attachments`."""

    var config: Optional[String]
    var help: Bool

    def __init__(out self):
        self.config = None
        self.help = False


def parse_attachments_args(argv: List[String]) raises -> AttachmentsArgs:
    """The arguments of `tierstore attachments ...`, `argv` from the program's
    name on; raises the usage error, as clap words it. The first of a help
    flag and a fault, in the order given, decides."""
    var args = AttachmentsArgs()
    var i = 2
    var flags_end = False
    while i < len(argv):
        var arg = argv[i]
        i += 1
        if not flags_end and arg == "--":
            flags_end = True
            continue
        if not flags_end and (arg == "--help" or arg == "-h"):
            args.help = True
            return args^
        var is_flag = (not flags_end) and arg.startswith("-") and arg != "-"
        if not is_flag:
            raise Error(String("error: unexpected argument '", arg, "' found"))
        var name = arg
        var value = Optional[String](None)
        var eq = arg.find("=").or_else(-1)
        if arg.startswith("--") and eq > 0:
            name = String(arg[byte=0:eq])
            value = String(arg[byte = eq + 1 :])
        if name != "--config":
            raise Error(String("error: unexpected argument '", arg, "' found"))
        if args.config:
            raise Error("error: the argument '--config <CONFIG>' cannot be used multiple times")
        if not value:
            if i >= len(argv) or (argv[i].startswith("-") and argv[i] != "-"):
                raise Error("error: a value is required for '--config <CONFIG>' but none was supplied")
            value = argv[i]
            i += 1
        args.config = value
    return args^


# ---- the control socket -----------------------------------------------------


def _send_all(fd: Int32, data: Span[UInt8, _]) raises:
    """Sends all of `data` on the stream `fd` (a send never raises SIGPIPE)."""
    var sent = 0
    while sent < len(data):
        var count = send_frame(fd, data[sent:])
        if count <= 0:
            raise Error("the socket took no bytes")
        sent += count


def _read_line(fd: Int32) raises -> List[UInt8]:
    """The first line the peer sends on `fd`, without its line feed, or what
    came before the hang-up when it hangs up in the middle of one. Raises when
    the peer hangs up before any byte, and when the line is longer than
    `MOST_ANSWER`: no more than that and one chunk is ever held."""
    var line = List[UInt8]()
    var chunk = List[UInt8](length=_CHUNK, fill=UInt8(0))
    var any = False
    while True:
        var got = recv_frame(fd, Span(chunk))
        if got.byte_count == 0:
            if not any:
                raise Error("the socket hung up before it answered")
            return line^
        any = True
        for i in range(got.byte_count):
            if chunk[i] == 10:
                return line^
            if len(line) >= MOST_ANSWER:
                raise Error(String("the answer is a line of more than ", MOST_ANSWER, " bytes"))
            line.append(chunk[i])


def control_answer(socket: String) raises -> JsonValue:
    """The control socket's answer to `attachments`."""
    var fd = unix_connect(socket)
    _send_all(fd.raw(), "attachments\n".as_bytes())
    var line = _read_line(fd.raw())
    _ = fd^
    return parse_json_bytes(line)


def list_attachments[P: Speaker](answer: JsonValue, mut speaker: P) raises:
    """Says the attachments of `answer`, a line each: the digest of the tree
    and the run (nothing for a field that is not a string)."""
    if not answer.is_object() or not answer.has("attachments"):
        return
    var all = answer.get("attachments")
    if not all.is_array():
        return
    for i in range(all.array_len()):
        var one = all.element_at(i)
        var tree = String()
        var run = String()
        if one.is_object():
            if one.has("tree") and one.get("tree").is_string():
                tree = one.get("tree").as_string()
            if one.has("run") and one.get("run").is_string():
                run = one.get("run").as_string()
        speaker.print_out(String(tree, " ", run))


def attachments[P: Speaker](socket: String, mut speaker: P) raises:
    """What listing the attachments asks of the control socket `socket`;
    raises why it cannot, as the verb says it."""
    var answer: JsonValue
    try:
        answer = control_answer(socket)
    except e:
        raise Error(String("the control socket ", socket, ": ", e))
    if answer.is_object() and answer.has("ok") and answer.get("ok").is_bool() and not answer.get("ok").as_bool():
        var why = String("no reason given")
        if answer.has("error") and answer.get("error").is_string():
            why = answer.get("error").as_string()
        raise Error(String("the control socket ", socket, ": ", why))
    list_attachments(answer, speaker)


def control_socket(config: String, host: HostFacts) raises -> String:
    """The control socket of the fs interface of the node file `config`,
    which is loaded whole; raises why it does not load, or that it has no fs
    interface."""
    var loaded = load_config(config, host, RunFlags.none())
    if not loaded.settings.has("fs.control_socket"):
        raise Error(NO_FS_INTERFACE)
    return loaded.settings.text("fs.control_socket")


# ---- the command ------------------------------------------------------------


def attachments_main_with[
    P: Speaker
](argv: List[String], host_of: def () thin -> HostFacts, var speaker: P) -> Int:
    """`tierstore attachments ...` (`argv` from the program's name on) as the
    host `host_of` reads once the arguments are good, and the output
    `speaker`: the exit status."""
    var args: AttachmentsArgs
    try:
        args = parse_attachments_args(argv)
    except e:
        speaker.print_err(String(e))
        speaker.print_err("")
        speaker.print_err(USAGE)
        speaker.print_err("")
        speaker.print_err("For more information, try '--help'.")
        return 2
    if args.help:
        speaker.print_out(help_page())
        return 0
    if not args.config:
        speaker.print_err(String(VERB, ": --config is needed"))
        return 2
    var socket: String
    try:
        socket = control_socket(args.config.value(), host_of())
    except e:
        speaker.print_err(String(VERB, ": ", e))
        return 2
    try:
        attachments(socket, speaker)
    except e:
        speaker.print_err(String(VERB, ": ", e))
        return 1
    return 0


def _system_host() -> HostFacts:
    """This host: its user and its accounts (the loader reads no memory size
    for a verb that serves nothing)."""
    return HostFacts.read(0, String(), "/etc/passwd", "/etc/group")


def attachments_main(argv: List[String]) -> Int:
    """`tierstore attachments ...` on this system: its exit status."""
    return attachments_main_with(argv, _system_host, SystemSpeaker())
