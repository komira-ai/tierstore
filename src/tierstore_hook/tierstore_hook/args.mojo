# =============================================================================
# args.mojo: the command line of the hook, `tierstore update-hook <step>
# [<artifact>] --params <file>`, and of its install form, `tierstore
# update-hook install-binary [--release <dir>] [--run-as <account> --
# <program> <args>...]` (the Rust release's
# crates/tierstore/src/server/update_hook/args.rs).
#
# hostkeeper runs `<command> <step> --params <file>`. This module parses what
# follows the verb: the step, the staged release directory (`prepare` only)
# and the params file, which every step takes. A unit runs the install form
# before it starts the service (`InstallBinary`). Flags only: no value comes
# from the environment.
# =============================================================================

from tierstore_config.units import quoted


struct Step(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """One step of the hook."""

    var _id: UInt8

    comptime PREPARE = Step(id=UInt8(0))
    """Check the host can take the update and record it."""
    comptime CUTOVER = Step(id=UInt8(1))
    """The visible change: the new release serves."""
    comptime VERIFY = Step(id=UInt8(2))
    """Observe that the new release serves."""
    comptime ROLLBACK = Step(id=UInt8(3))
    """Undo what `prepare` and `cutover` did, before the commit."""
    comptime CLEANUP = Step(id=UInt8(4))
    """Retire what only the update needed; the commit."""
    comptime UNINSTALL = Step(id=UInt8(5))
    """Stop the service for good; its data stays."""
    comptime RESTORE = Step(id=UInt8(6))
    """The boot step: start the instance the record names, and only that
    one."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: Step) -> Bool:
        return self._id == other._id

    def __ne__(self, other: Step) -> Bool:
        return self._id != other._id

    @staticmethod
    def all() -> List[Step]:
        """Every step: the five of an update in the order of the contract's
        table, then `uninstall` and the boot step."""
        var steps = List[Step]()
        steps.append(Step.PREPARE)
        steps.append(Step.CUTOVER)
        steps.append(Step.VERIFY)
        steps.append(Step.ROLLBACK)
        steps.append(Step.CLEANUP)
        steps.append(Step.UNINSTALL)
        steps.append(Step.RESTORE)
        return steps^

    def name(self) -> String:
        """The word hostkeeper puts on the command line."""
        if self._id == 0:
            return "prepare"
        if self._id == 1:
            return "cutover"
        if self._id == 2:
            return "verify"
        if self._id == 3:
            return "rollback"
        if self._id == 4:
            return "cleanup"
        if self._id == 5:
            return "uninstall"
        return "restore"

    @staticmethod
    def parse(word: String) raises ArgsError -> Step:
        """The step `word` names. Raises `UNKNOWN_STEP` for any other word."""
        for step in Step.all():
            if step.name() == word:
                return step
        raise ArgsError.unknown_step(word)

    def write_to[W: Writer](self, mut writer: W):
        """The step's word."""
        writer.write(self.name())


struct ArgsError(Copyable, Movable, Writable):
    """Why a command line was refused: its kind, and the word the kind names."""

    var kind: Int
    """Which refusal it is: one of the `comptime` kinds below."""
    var word: String
    """The word that was refused, for `UNKNOWN_STEP` and `UNEXPECTED`."""

    comptime MISSING_STEP = 0
    """Nothing follows the verb."""
    comptime UNKNOWN_STEP = 1
    """The first word is not one of the steps."""
    comptime MISSING_ARTIFACT = 2
    """`prepare` without the staged release directory."""
    comptime UNEXPECTED = 3
    """An argument the step does not take."""
    comptime MISSING_PARAMS_FILE = 4
    """`--params` is the last word."""
    comptime DUPLICATE_PARAMS = 5
    """`--params` twice."""
    comptime MISSING_PARAMS = 6
    """No `--params`."""
    comptime MISSING_RELEASE_DIR = 7
    """`--release` is the last word."""
    comptime DUPLICATE_RELEASE = 8
    """`--release` twice."""
    comptime MISSING_ACCOUNT = 9
    """`--run-as` is the last word."""
    comptime DUPLICATE_RUN_AS = 10
    """`--run-as` twice."""
    comptime MISSING_PROGRAM = 11
    """`--run-as <account>` not followed by `--` and a program."""

    def __init__(out self, kind: Int, var word: String = String()):
        self.kind = kind
        self.word = word^

    @staticmethod
    def unknown_step(word: String) -> ArgsError:
        """The first word, `word`, is not a step."""
        return ArgsError(ArgsError.UNKNOWN_STEP, word)

    @staticmethod
    def unexpected(word: String) -> ArgsError:
        """The argument `word` is not one the step takes."""
        return ArgsError(ArgsError.UNEXPECTED, word)

    def write_to[W: Writer](self, mut writer: W):
        """The Rust release's message."""
        if self.kind == ArgsError.MISSING_STEP:
            writer.write("no step given")
        elif self.kind == ArgsError.UNKNOWN_STEP:
            writer.write("unknown step ", quoted(self.word))
        elif self.kind == ArgsError.MISSING_ARTIFACT:
            writer.write("prepare needs the staged release directory")
        elif self.kind == ArgsError.UNEXPECTED:
            writer.write("unexpected argument ", quoted(self.word))
        elif self.kind == ArgsError.MISSING_PARAMS_FILE:
            writer.write("--params needs a file")
        elif self.kind == ArgsError.DUPLICATE_PARAMS:
            writer.write("--params given twice")
        elif self.kind == ArgsError.MISSING_PARAMS:
            writer.write("--params <file> is required")
        elif self.kind == ArgsError.MISSING_RELEASE_DIR:
            writer.write("--release needs a directory")
        elif self.kind == ArgsError.DUPLICATE_RELEASE:
            writer.write("--release given twice")
        elif self.kind == ArgsError.MISSING_ACCOUNT:
            writer.write("--run-as needs an account")
        elif self.kind == ArgsError.DUPLICATE_RUN_AS:
            writer.write("--run-as given twice")
        else:
            writer.write("--run-as <account> needs `-- <program> [<args>...]` after it")


struct Invocation(Copyable, Movable):
    """The step a hook was asked to run, with its arguments."""

    var step: Step
    """The step."""
    var artifact: Optional[String]
    """The staged release directory: given to `prepare` and to no other step."""
    var params: String
    """The params file hostkeeper wrote for this run."""

    def __init__(out self, step: Step, artifact: Optional[String], params: String):
        self.step = step
        self.artifact = artifact.copy()
        self.params = params

    @staticmethod
    def parse(args: List[String]) raises ArgsError -> Invocation:
        """Parses the arguments that follow the verb, the step first.

        Raises `ArgsError` for an unknown step, a missing or extra argument,
        or a missing `--params`.
        """
        if len(args) == 0:
            raise ArgsError(ArgsError.MISSING_STEP)
        var step = Step.parse(args[0])
        var artifact = Optional[String]()
        var params = Optional[String]()
        var i = 1
        while i < len(args):
            var arg = args[i]
            i += 1
            if arg == "--params":
                if i >= len(args):
                    raise ArgsError(ArgsError.MISSING_PARAMS_FILE)
                var file = args[i]
                i += 1
                if params:
                    raise ArgsError(ArgsError.DUPLICATE_PARAMS)
                params = Optional(file)
            elif step == Step.PREPARE and not artifact:
                artifact = Optional(arg)
            else:
                raise ArgsError.unexpected(arg)
        if step == Step.PREPARE and not artifact:
            raise ArgsError(ArgsError.MISSING_ARTIFACT)
        if not params:
            raise ArgsError(ArgsError.MISSING_PARAMS)
        return Invocation(step, artifact, params.value())


struct RunAs(Copyable, Movable):
    """The program `install-binary` runs once the binary is in place, and the
    account it runs it as."""

    var account: String
    """The account the program runs as."""
    var program: String
    """The program: the first word after `--`."""
    var args: List[String]
    """Every word after the program, flags of the program included."""

    def __init__(out self, var account: String, var program: String, var args: List[String]):
        self.account = account^
        self.program = program^
        self.args = args^


struct InstallBinary(Copyable, Movable):
    """What `install-binary` was asked: the release whose binary to put in
    place, and the program to run after, if any."""

    var release: Optional[String]
    """The release directory: the link `current` or a version directory.
    Without it, the release of the binary that runs the verb."""
    var run_as: Optional[RunAs]
    """The program to run when the binary is in place, if any."""

    def __init__(out self, var release: Optional[String], var run_as: Optional[RunAs]):
        self.release = release^
        self.run_as = run_as^

    @staticmethod
    def parse(args: List[String]) raises ArgsError -> InstallBinary:
        """Parses the arguments that follow `install-binary`: optionally
        `--release <dir>`, and optionally `--run-as <account> -- <program>
        <args>...`. Everything after the `--` belongs to the program.

        Raises `ArgsError` for a missing, repeated or incomplete flag, a
        `--run-as` with no program after it, and any other argument.
        """
        var release = Optional[String]()
        var account = Optional[String]()
        var program = Optional[List[String]]()
        var i = 0
        while i < len(args):
            var arg = args[i]
            i += 1
            if arg == "--release":
                if i >= len(args):
                    raise ArgsError(ArgsError.MISSING_RELEASE_DIR)
                var dir = args[i]
                i += 1
                if release:
                    raise ArgsError(ArgsError.DUPLICATE_RELEASE)
                release = Optional(dir)
            elif arg == "--run-as":
                if i >= len(args):
                    raise ArgsError(ArgsError.MISSING_ACCOUNT)
                var name = args[i]
                i += 1
                if account:
                    raise ArgsError(ArgsError.DUPLICATE_RUN_AS)
                account = Optional(name)
            elif arg == "--" and account:
                var words = List[String]()
                while i < len(args):
                    words.append(args[i])
                    i += 1
                program = Optional(words^)
            else:
                raise ArgsError.unexpected(arg)
        if not account:
            return InstallBinary(release^, None)
        if not program or len(program.value()) == 0:
            raise ArgsError(ArgsError.MISSING_PROGRAM)
        var words = program.value().copy()
        var rest = List[String]()
        for j in range(1, len(words)):
            rest.append(words[j])
        return InstallBinary(release^, Optional(RunAs(account.value(), words[0], rest^)))
