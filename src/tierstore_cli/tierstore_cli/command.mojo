# =============================================================================
# command.mojo: which part of the program a command line reaches (the Rust
# release's crates/tierstore/src/server/cli.rs, `main`, and
# server/verbs/mod.rs, `answer`).
#
# In the order the Rust release answers them:
#
# 1. A verb in first place, before any flag is read: `update-hook` (its
#    `install-binary` form when that word follows), `config-hook`, `tree`,
#    and the Rust release's other verbs, which this release does not have
#    (`verbs_not_here`) and refuses by name.
# 2. `--capabilities` anywhere: it takes no other argument, and a line with
#    another is refused naming the first other one.
# 3. `--version`, `-V`, `--help` or `-h` anywhere, once the arguments before it are
#    ones a run takes (those after it are not read, as the Rust release's
#    parser does not): the first of them answers, the version or the help.
# 4. The run of a node file (`parse_run_args`): a check with
#    `--check-config`, a start without it.
#
# A line refused here raises `CommandRefusal`, which holds the whole of what
# the program writes to standard error; its exit status is 2.
# =============================================================================

from std.collections import Optional

from tierstore_config import RunArgs, RunFlags, parse_run_args
from tierstore_hook.args import InstallBinary
from tierstore_hook.install_binary import run_install_binary, selects_install_binary
from tierstore_hook.verb import CONFIG_HOOK_VERB, UPDATE_HOOK_VERB

comptime CAPABILITIES_FLAG = "--capabilities"
"""The flag that asks for the capabilities."""
comptime HELP_FLAG = "--help"
"""The flag that asks for the help."""
comptime HELP_SHORT_FLAG = "-h"
"""The short flag that asks for the help."""
comptime VERSION_FLAG = "--version"
"""The flag that asks for the version."""
comptime VERSION_SHORT_FLAG = "-V"
"""The short flag that asks for the version."""
comptime TREE_VERB = "tree"
"""The verb of `tierstore tree put`."""


def verbs_not_here() -> List[String]:
    """The verbs of the Rust release this release does not have, sorted."""
    var verbs = List[String]()
    verbs.append("attachments")
    verbs.append("cache-volume")
    verbs.append("command-helper")
    verbs.append("entries")
    verbs.append("format-epoch")
    verbs.append("fs")
    verbs.append("gc")
    verbs.append("mount")
    verbs.append("outbox")
    verbs.append("stub-backfill")
    verbs.append("unmount")
    return verbs^


struct CommandRefusal(Copyable, Movable, Writable):
    """A command line the program refuses: what it writes to standard
    error."""

    var text: String
    """The words, each line ending in a newline."""

    def __init__(out self, var text: String):
        self.text = text^

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.text)


struct Command(Copyable, Movable):
    """The part of the program a command line reaches, and what it was
    given."""

    var kind: Int
    """One of the kinds below."""
    var run: RunArgs
    """The arguments of a run: the file and the flags, for `CHECK` and
    `SERVE`; none for any other kind."""
    var install: Optional[InstallBinary]
    """The install form's command line, for `INSTALL_BINARY`."""
    var verb: String
    """The verb in first place, for `UPDATE_HOOK`, `INSTALL_BINARY`,
    `CONFIG_HOOK`, `TREE` and `NOT_HERE`."""

    comptime VERSION = 0
    """`--version` or `-V`."""
    comptime CAPABILITIES = 1
    """`--capabilities`."""
    comptime CHECK = 2
    """A check of a node file: `--config <file> --check-config`."""
    comptime SERVE = 3
    """A start: a run without `--check-config`."""
    comptime UPDATE_HOOK = 4
    """`update-hook <step> ...`."""
    comptime INSTALL_BINARY = 5
    """`update-hook install-binary ...`."""
    comptime CONFIG_HOOK = 6
    """`config-hook <step> ...`."""
    comptime TREE = 7
    """`tree ...`."""
    comptime NOT_HERE = 8
    """A verb of the Rust release this release does not have."""
    comptime HELP = 9
    """`--help` or `-h`."""

    def __init__(
        out self,
        kind: Int,
        var verb: String = String(),
        var run: RunArgs = RunArgs(None, False, RunFlags.none()),
        var install: Optional[InstallBinary] = None,
    ):
        self.kind = kind
        self.verb = verb^
        self.run = run^
        self.install = install^

    @staticmethod
    def parse(argv: List[String]) raises CommandRefusal -> Command:
        """The command `argv` (the program's name first) names (the module
        header)."""
        var rest = List[String]()
        for i in range(1, len(argv)):
            rest.append(argv[i])
        if len(rest) > 0:
            var first = rest[0]
            if first == UPDATE_HOOK_VERB:
                if not selects_install_binary(argv):
                    return Command(Command.UPDATE_HOOK, first)
                var words = List[String]()
                for i in range(3, len(argv)):
                    words.append(argv[i])
                try:
                    return Command(Command.INSTALL_BINARY, first, install=InstallBinary.parse(words))
                except:
                    # The form's own run writes its refusal and usage.
                    raise CommandRefusal(run_install_binary(argv).err)
            if first == CONFIG_HOOK_VERB:
                return Command(Command.CONFIG_HOOK, first)
            if first == TREE_VERB:
                return Command(Command.TREE, first)
            if first in verbs_not_here():
                return Command(Command.NOT_HERE, first)
        var capabilities = False
        for arg in rest:
            if arg == CAPABILITIES_FLAG:
                capabilities = True
        if capabilities:
            for arg in rest:
                if arg != CAPABILITIES_FLAG:
                    raise CommandRefusal(String("tierstore: ", CAPABILITIES_FLAG, " takes no other flag, got ", arg, "\n"))
            return Command(Command.CAPABILITIES)
        # As the Rust release's parser reads it: the arguments before the
        # first `--version`, `-V`, `--help` or `-h` must be ones a run takes, and
        # the flag answers without reading those after it.
        var before = List[String]()
        var answer = Optional[Int]()
        for arg in rest:
            if arg == VERSION_FLAG or arg == VERSION_SHORT_FLAG:
                answer = Command.VERSION
                break
            if arg == HELP_FLAG or arg == HELP_SHORT_FLAG:
                answer = Command.HELP
                break
            before.append(arg)
        var run: RunArgs
        try:
            run = parse_run_args(before)
        except e:
            raise CommandRefusal(String("tierstore: ", e, "\n"))
        if answer:
            return Command(answer.value())
        var kind = Command.CHECK if run.check else Command.SERVE
        return Command(kind, run=run^)
