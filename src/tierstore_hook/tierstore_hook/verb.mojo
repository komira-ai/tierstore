# =============================================================================
# verb.mojo: the run of a verb, from the command line to the last line of
# standard output and the exit status (the Rust release's
# crates/tierstore/src/server/update_hook/mod.rs: `run_verb`, `step_of`,
# `unsuccessful` and `Refusal`; system.rs's dispatch by service manager; and
# config_hook/steps.rs's `not_a_step`).
#
# `update-hook` and `config-hook` are one contract: the same command line, the
# same last line, the same exit status. They differ in how the params file is
# read (the config hook fills in defaults) and in the steps they run. The steps
# are a `StepRunner`, so that a test can run a verb over a runner of its own;
# `SystemdArm` is the update hook's steps over the ports of a machine, and
# `ConfigArm` the config hook's.
#
# `BinaryArm` is the update hook's steps of a program that has no ports of a
# real machine: it refuses each step by name. The program of this release runs
# `SystemdArm` over `Machine` instead (here.mojo).
#
# A command line, a params file or an artifact that is refused runs no step:
# the words go to standard error and the last line is a `bad_args` or
# `bad_params` failure of the class `environment`. A step that did not succeed
# also writes one line to standard error with its step, status, reason and
# detail, so that whoever keeps the hook's standard error can read why.
# =============================================================================

from std.collections import Optional

from tierstore_config.units import quoted

from .args import Invocation, Step
from .params import Params, ServiceManager, STAGED_RELEASE_KEY, read_config_params
from .ports import SystemdPorts
from .report import Done, Outcome, Reason
from .systemd import run_step

comptime UPDATE_HOOK_VERB = "update-hook"
"""The word that selects the update hook."""
comptime CONFIG_HOOK_VERB = "config-hook"
"""The word that selects the config hook."""


struct VerbRun(Copyable, Movable):
    """What a verb did: its exit status and the two streams."""

    var code: Int
    """The exit status: 0 success, 1 failure, 75 deferred."""
    var out: String
    """Standard output: the last line, one JSON object, and a newline."""
    var err: String
    """Standard error: the words for a person, empty for a success."""

    def __init__(out self, code: Int, var out_text: String, var err_text: String):
        self.code = code
        self.out = out_text^
        self.err = err_text^


trait StepRunner:
    """What runs a step once the command line and the params are read."""

    def run(mut self, invocation: Invocation, params: Params) -> Done:
        """Runs the step `invocation` names with `params` and says how it
        ended."""
        ...


struct Refusal(Copyable, Movable):
    """Why no step ran: the reason hostkeeper is told, and the words."""

    var reason: Reason
    """`BAD_ARGS` for a command line or an artifact, `BAD_PARAMS` for the
    params file."""
    var message: String
    """The error's words."""

    def __init__(out self, reason: Reason, var message: String):
        self.reason = reason
        self.message = message^


def _artifact_refusal(given: String, staged: String) -> Refusal:
    return Refusal(
        Reason.BAD_ARGS,
        String(
            "the artifact ",
            quoted(given),
            " is not the staged release ",
            STAGED_RELEASE_KEY,
            " names (",
            quoted(staged),
            ")",
        ),
    )


def _parse_invocation(args: List[String]) raises Refusal -> Invocation:
    """The invocation the words after the verb name."""
    var rest = List[String]()
    for i in range(2, len(args)):
        rest.append(args[i])
    try:
        return Invocation.parse(rest)
    except e:
        raise Refusal(Reason.BAD_ARGS, String(e))


def _read_params(config: Bool, path: String) raises Refusal -> Params:
    """The params file at `path`, read as the verb reads it."""
    try:
        if config:
            return read_config_params(path)
        return Params.read(path)
    except e:
        raise Refusal(Reason.BAD_PARAMS, String(e))


def _step_of[S: StepRunner](config: Bool, args: List[String], mut steps: S) raises Refusal -> Done:
    """Reads the command line and the params file and runs the step they
    name."""
    var invocation = _parse_invocation(args)
    var params = _read_params(config, invocation.params)
    # `prepare` is given the staged tree twice, by argument and by the table;
    # they must agree.
    if invocation.artifact:
        var given = invocation.artifact.value()
        if given != params.staged_release:
            raise _artifact_refusal(given, params.staged_release)
    return steps.run(invocation, params)


def _unsuccessful(verb: String, args: List[String], done: Done) -> Optional[String]:
    """The line a step that did not succeed writes to standard error, beside
    its last line: the step, the exit status, the reason and the detail.
    None for a success."""
    if done.outcome == Outcome.SUCCESS:
        return None
    var step = String()
    if len(args) > 2:
        step = args[2]
    var reason = String()
    if done.report.reason:
        reason = done.report.reason.value().as_str()
    return Optional(
        String(
            "tierstore ", verb, " ", step, ": exit ", done.outcome.code(), " ", reason, ": ", done.detail_text()
        )
    )


def _run_verb[S: StepRunner](verb: String, config: Bool, args: List[String], mut steps: S) -> VerbRun:
    var done = Done.ok(String())
    var err = String()
    try:
        done = _step_of(config, args, steps)
        var words = _unsuccessful(verb, args, done)
        if words:
            err = String(words.value(), "\n")
    except refusal:
        err = String("tierstore ", verb, ": ", refusal.message, "\n")
        done = Done.fail(refusal.reason, refusal.message)
    return VerbRun(done.outcome.code(), String(done.report.to_line(), "\n"), err^)


def run_update_hook[S: StepRunner](args: List[String], mut steps: S) -> VerbRun:
    """Runs the update hook on `args` (the program name and the verb first):
    the last line is `out` of the result, the words for a person `err`, and
    the exit status `code`. The params file is read by `Params.read`."""
    return _run_verb(UPDATE_HOOK_VERB, False, args, steps)


def run_config_hook[S: StepRunner](args: List[String], mut steps: S) -> VerbRun:
    """Runs the config hook on `args` (the program name and the verb first),
    as `run_update_hook` does, but reads the params file with
    `read_config_params`, which fills in what a config package leaves out."""
    return _run_verb(CONFIG_HOOK_VERB, True, args, steps)


def _unknown_manager(manager: ServiceManager) -> Done:
    """The refusal of a service manager that is neither systemd nor launchd."""
    return Done.fail(
        Reason.SERVICE_MANAGER_UNKNOWN,
        String("service_manager ", quoted(manager.word), " is neither \"systemd\" nor \"launchd\""),
    )


struct SystemdArm[P: SystemdPorts](Movable, StepRunner):
    """The update hook's steps on a machine of ports `P`, as the Rust
    release's `run_on` dispatches them by service manager: an unknown one
    refuses every step before anything is touched, launchd is not in this
    release, systemd runs the step."""

    var ports: Self.P
    """The machine's ports; a test reads them after the run."""

    def __init__(out self, var ports: Self.P):
        self.ports = ports^

    def run(mut self, invocation: Invocation, params: Params) -> Done:
        """Runs the step on the arm the params name."""
        if params.service_manager.kind == ServiceManager.UNKNOWN_KIND:
            return _unknown_manager(params.service_manager)
        if params.service_manager.kind == ServiceManager.LAUNCHD_KIND:
            return Done.fail(
                Reason.BAD_ARGS,
                "update-hook of the launchd arm is not in this release of the Mojo tierstore",
            )
        return run_step(invocation.step, params, self.ports)


struct ConfigArm(Movable, StepRunner):
    """The config hook's steps in this release: none is ported. A service
    manager that is neither systemd nor launchd is refused first, as the
    Rust release does for every step; `restore` is not a step of the config
    hook; every other step is not in this release."""

    def __init__(out self):
        pass

    def run(mut self, invocation: Invocation, params: Params) -> Done:
        """Refuses the step, with the words that say why."""
        if params.service_manager.kind == ServiceManager.UNKNOWN_KIND:
            return _unknown_manager(params.service_manager)
        if invocation.step == Step.RESTORE:
            return Done.fail(
                Reason.BAD_ARGS,
                "restore is not a step of config-hook: a config package has no boot step",
            )
        return Done.fail(
            Reason.BAD_ARGS,
            String("config-hook ", invocation.step.name(), " is not in this release of the Mojo tierstore"),
        )


struct BinaryArm(Movable, StepRunner):
    """The update hook's steps of a program that has no ports of a real machine
    (no units, markers or state directory; the program of this release has them,
    `run_update_hook_here` in here.mojo):
    a service manager that is neither systemd nor launchd is refused first,
    as the Rust release does for every step, and every step is then refused
    by name."""

    def __init__(out self):
        pass

    def run(mut self, invocation: Invocation, params: Params) -> Done:
        """Refuses the step, with the words that say why."""
        if params.service_manager.kind == ServiceManager.UNKNOWN_KIND:
            return _unknown_manager(params.service_manager)
        return Done.fail(
            Reason.BAD_ARGS,
            String(
                UPDATE_HOOK_VERB,
                " ",
                invocation.step.name(),
                " is not in this release of the Mojo tierstore: it has no ports of a real machine yet",
            ),
        )
