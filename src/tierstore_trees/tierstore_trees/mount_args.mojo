# =============================================================================
# mount_args.mojo: the command lines of `tierstore mount [--config <node
# file>] <id> <path>` and `tierstore unmount [--config <node file>] <path>`
# (the Rust release's crates/tierstore/src/server/verbs/mount.rs, `MountArgs`
# and `UnmountArgs`, which clap reads).
#
# `--help` (or `-h`) prints the verb's section of the command reference, word
# for word (`mount_help`, `unmount_help`: crates/tierstore/tests/
# command_reference.md, which the Rust release's test crates/tierstore/src/
# server/verbs/reference_tests.rs holds its `--help` to), on stdout, exit 0. A command line the verb cannot read
# raises `Error` whose text is what goes to stderr, line by line, in clap's
# form: the message, a blank line, the usage (the verb's whole usage line, or
# for missing arguments the required arguments alone, as clap writes them), a
# blank line, `For more information, try '--help'.`; an invalid value has no
# usage line. The exit status is 2.
#
# An id that is not 64 lower-case hex digits is refused as it is read, in
# clap's words: `error: invalid value 'xyz' for '<ID>': not a tree id: xyz`.
# The arguments are read left to right as clap reads them: a `--help` ends
# the reading at once, an error comes at the argument that causes it, and
# arguments left out are told at the end. `--config` takes the next argument
# or `--config=<value>`; `--` ends the flags.
#
# Where it differs from the Rust release: the error texts are clap's as this
# module's author knows them, not clap's own (the exit statuses, the words of
# the invalid id and of the missing arguments are the same).
# =============================================================================

from std.collections import Optional

from tstr_codec import TreeDigest

from .tree_verb import _default_config

comptime MOUNT_USAGE = "Usage: tierstore mount [OPTIONS] <ID> <PATH>"
comptime MOUNT_USAGE_REQUIRED = "Usage: tierstore mount <ID> <PATH>"
comptime UNMOUNT_USAGE = "Usage: tierstore unmount [OPTIONS] <PATH>"
comptime UNMOUNT_USAGE_REQUIRED = "Usage: tierstore unmount <PATH>"
comptime MORE_INFORMATION = "For more information, try '--help'."


def mount_help() -> List[String]:
    """The lines `tierstore mount --help` prints: its section of the command
    reference, word for word."""
    var out = List[String]()
    out.append("Mount a tree of the node's store at a path, read-only, and stay in the foreground until Ctrl-C, SIGTERM or `tierstore unmount <path>`; its source names the agent tierstore-mount, so no host may be called that")
    out.append("")
    out.append("Usage: tierstore mount [OPTIONS] <ID> <PATH>")
    out.append("")
    out.append("Arguments:")
    out.append("  <ID>    The tree's id: 64 lower-case hex digits")
    out.append("  <PATH>  Where the tree is shown: on Linux, with CAP_SYS_ADMIN (root), an empty directory, bind-mounted; on macOS, and on Linux without CAP_SYS_ADMIN, a path where nothing is, made a link to the tree")
    out.append("")
    out.append("Options:")
    out.append("      --config <PATH>  The node's configuration file, whose `mount-provider` interface, `trees.ttl_max` and `[content_addressed]` folder the mount uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory)")
    out.append("  -h, --help           Print help")
    return out^


def unmount_help() -> List[String]:
    """The lines `tierstore unmount --help` prints: its section of the command
    reference, word for word."""
    var out = List[String]()
    out.append("Remove the mount `tierstore mount` made at a path and release its tree; it succeeds also when the tree was released already")
    out.append("")
    out.append("Usage: tierstore unmount [OPTIONS] <PATH>")
    out.append("")
    out.append("Arguments:")
    out.append("  <PATH>  The path the tree was mounted at")
    out.append("")
    out.append("Options:")
    out.append("      --config <PATH>  The node's configuration file, whose `mount-provider` interface the unmount uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory)")
    out.append("  -h, --help           Print help")
    return out^


struct MountArgs(Movable):
    """The arguments of `tierstore mount`, or of `tierstore unmount` (no id)."""

    var config: String
    var id: String
    """The tree's id (mount only): 64 lower-case hex digits."""
    var path: String
    var help: Bool

    def __init__(out self):
        self.config = _default_config()
        self.id = String()
        self.path = String()
        self.help = False


def parse_id(text: String) raises -> String:
    """`text` as a tree's id, 64 lower-case hex digits; raises `not a tree id:
    <text>` otherwise."""
    try:
        return TreeDigest.from_hex(text).hex()
    except:
        raise Error(String("not a tree id: ", text))


def _refuse(message: String, usage: String) raises:
    """Raises the lines of a usage error: `message`, then the usage when there
    is one, then the pointer to `--help`."""
    var text = message.copy()
    if usage.byte_length() > 0:
        text += String("\n\n", usage)
    text += String("\n\n", MORE_INFORMATION)
    raise Error(text)


def _unexpected(arg: String, usage: String) raises:
    var message = String("error: unexpected argument '", arg, "' found")
    if arg.startswith("-"):
        message += String("\n\n  tip: to pass '", arg, "' as a value, use '-- ", arg, "'")
    _refuse(message, usage)


def _parse(argv: List[String], with_id: Bool) raises -> MountArgs:
    """The arguments after the verb (`argv[2:]`) of `mount` (with an id) or
    `unmount`; raises the usage error."""
    var usage = String(MOUNT_USAGE) if with_id else String(UNMOUNT_USAGE)
    var required = String(MOUNT_USAGE_REQUIRED) if with_id else String(UNMOUNT_USAGE_REQUIRED)
    var args = MountArgs()
    var given = 0
    var seen_config = False
    var flags_end = False
    var i = 2
    while i < len(argv):
        var arg = argv[i]
        i += 1
        if not flags_end and arg == "--":
            flags_end = True
            continue
        if not flags_end and (arg == "--help" or arg == "-h"):
            args.help = True
            return args^
        if not flags_end and arg.startswith("-") and arg != "-":
            var name = arg.copy()
            var value = Optional[String](None)
            var eq = arg.find("=").or_else(-1)
            if arg.startswith("--") and eq > 0:
                name = String(arg[byte=0:eq])
                value = String(arg[byte = eq + 1 :])
            if name != "--config":
                _unexpected(arg, usage)
            if seen_config:
                _refuse("error: the argument '--config <PATH>' cannot be used multiple times", usage)
            seen_config = True
            if not value:
                if i >= len(argv) or (argv[i].startswith("-") and argv[i] != "-"):
                    _refuse("error: a value is required for '--config <PATH>' but none was supplied", "")
                value = argv[i]
                i += 1
            args.config = value.value()
            continue
        if with_id and given == 0:
            try:
                args.id = parse_id(arg)
            except e:
                _refuse(String("error: invalid value '", arg, "' for '<ID>': ", e), "")
        elif given == (1 if with_id else 0):
            args.path = arg
        else:
            _unexpected(arg, usage)
        given += 1
    var wanted = 2 if with_id else 1
    if given < wanted:
        var message = String("error: the following required arguments were not provided:")
        if with_id and given == 0:
            message += "\n  <ID>"
        message += "\n  <PATH>"
        _refuse(message, required)
    return args^


def parse_mount(argv: List[String]) raises -> MountArgs:
    """The arguments of `tierstore mount ...` (`argv` from the program's name
    on); raises the usage error, whose lines go to stderr."""
    return _parse(argv, True)


def parse_unmount(argv: List[String]) raises -> MountArgs:
    """The arguments of `tierstore unmount ...` (`argv` from the program's
    name on); raises the usage error, whose lines go to stderr."""
    return _parse(argv, False)
