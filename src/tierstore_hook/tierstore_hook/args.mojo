# =============================================================================
# args.mojo: the command line of the hook, `tierstore update-hook <step>
# [<artifact>] --params <file>` (the Rust release's
# crates/tierstore/src/server/update_hook/args.rs, without `install-binary`,
# which this release does not have).
#
# hostkeeper runs `<command> <step> --params <file>`. This module parses what
# follows the verb: the step, the staged release directory (`prepare` only)
# and the params file, which every step takes. Flags only: no value comes from
# the environment.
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
        else:
            writer.write("--params <file> is required")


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
