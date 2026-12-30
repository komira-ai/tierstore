# =============================================================================
# test_verb.mojo: the verb, from the command line to the last line and the
# exit status (the Rust release's
# crates/tierstore/src/server/update_hook/verb_tests.rs), and the arms that
# run the steps: `SystemdArm` over the fake machine and `ConfigArm` (the
# dispatch of system.rs by service manager, and config_hook/steps.rs's
# refusal of `restore`).
#
# Not ported: `a_closed_standard_output_does_not_change_the_status` (the Mojo
# verb returns its streams and writes to none) and
# `the_binary_answers_the_verb_before_its_flags` (the entry of the binary is
# not part of this package).
# =============================================================================

from std.collections import Optional
from std.os import makedirs
from std.testing import assert_equal, assert_false, assert_true

from runtime_paths import test_tmpdir

from tierstore_hook.args import Invocation, Step
from tierstore_hook.params import LINUX_CONFIG_FILE, Params, ServiceManager
from tierstore_hook.ports import HANDOFF_CAPABILITY, HANDOFF_STATE_DIR_CAPABILITY
from tierstore_hook.report import Done, Reason
from tierstore_hook.testing import FakeSystemd, NEW, params_text
from tierstore_hook.verb import (
    CONFIG_HOOK_VERB,
    ConfigArm,
    StepRunner,
    SystemdArm,
    UPDATE_HOOK_VERB,
    VerbRun,
    run_config_hook,
    run_update_hook,
)

comptime PARAMS = "\"updater.staged_release\" = \"/releases/new\"\n\"updater.target_version\" = \"0.5.0\"\n"


struct Recorder(Movable, StepRunner):
    """A step runner that records what it was given and answers with a `Done`
    the test chose: `fixed`, or by step when `by_step` is set (`cutover`
    succeeds, `verify` fails with `wrong_build`, any other step defers)."""

    var steps: List[Step]
    var artifacts: List[Optional[String]]
    var params_files: List[String]
    var versions: List[String]
    var configs: List[Optional[String]]
    var managers: List[Int]
    var by_step: Bool
    var fixed: Done

    def __init__(out self, var fixed: Done, by_step: Bool = False):
        self.steps = List[Step]()
        self.artifacts = List[Optional[String]]()
        self.params_files = List[String]()
        self.versions = List[String]()
        self.configs = List[Optional[String]]()
        self.managers = List[Int]()
        self.by_step = by_step
        self.fixed = fixed^

    def run(mut self, invocation: Invocation, params: Params) -> Done:
        self.steps.append(invocation.step)
        self.artifacts.append(invocation.artifact.copy())
        self.params_files.append(invocation.params)
        self.versions.append(params.target_version)
        self.configs.append(params.config_file.copy())
        self.managers.append(params.service_manager.kind)
        if self.by_step:
            if invocation.step == Step.CUTOVER:
                return Done.ok("served")
            if invocation.step == Step.VERIFY:
                return Done.fail(Reason.WRONG_BUILD, "old")
            return Done.deferred(Reason.HOST_NOT_READY, "later", 7)
        return self.fixed.copy()


def _never() -> Recorder:
    """A runner that must not be reached: the test asserts it saw nothing."""
    return Recorder(Done.fail(Reason.HOST_FAILED, "a step ran"))


def _words(line: String) -> List[String]:
    """The words of `line`, split at single spaces."""
    var out = List[String]()
    for part in line.split(" "):
        out.append(String(part))
    return out^


def _cmd(verb: String, line: String) -> List[String]:
    """The command line of `verb` with the words of `line`, as the program
    gets it: its own name first."""
    var out = List[String]()
    out.append("tierstore")
    out.append(verb)
    if line.byte_length() > 0:
        out.extend(_words(line))
    return out^


def _params_file(name: String, text: String) raises -> String:
    """A params file of `text` in a scratch directory of this test run; its
    path."""
    var dir = String(test_tmpdir(), "/hook_verb_", name)
    makedirs(dir, exist_ok=True)
    var path = String(dir, "/params.toml")
    with open(path, "w") as file:
        file.write(text)
    return path^


def _line_of(done: Done) -> String:
    """The last line of standard output a step that ended as `done` leaves."""
    return String(done.report.to_line(), "\n")


def _lines(text: String) -> Int:
    """How many lines `text` has."""
    var count = 0
    for byte in text.as_bytes():
        if byte == 10:
            count += 1
    return count


def test_the_step_is_run_with_the_params_and_its_report_is_the_line() raises:
    """A step is handed what the command line and the params file say; its
    report is the last line (one object and a newline) and its outcome the
    status: 0 for a success, 1 for a failure, 75 for a deferral; a step that
    did not succeed also writes one line to standard error with its step,
    status, reason and detail, and a success writes nothing there. Catches: a
    verb that runs a step with the wrong params, loses the report, exits with
    a status hostkeeper reads as another outcome, or leaves a failure's
    reason off standard error."""
    var file = _params_file("line", PARAMS)
    var recorder = Recorder(Done.ok(""), by_step=True)

    var ok = run_update_hook(_cmd(UPDATE_HOOK_VERB, String("cutover --params ", file)), recorder)
    assert_equal(ok.code, 0)
    assert_equal(ok.out, _line_of(Done.ok("served")))
    assert_false("\"reason\"" in ok.out)
    assert_equal(ok.err, "")

    var failed = run_update_hook(_cmd(UPDATE_HOOK_VERB, String("verify --params ", file)), recorder)
    assert_equal(failed.code, 1)
    assert_equal(failed.out, _line_of(Done.fail(Reason.WRONG_BUILD, "old")))
    assert_true("\"reason\":\"wrong_build\"" in failed.out)
    assert_equal(failed.err, "tierstore update-hook verify: exit 1 wrong_build: old\n")

    var deferred = run_update_hook(
        _cmd(UPDATE_HOOK_VERB, String("prepare /releases/new --params ", file)), recorder
    )
    assert_equal(deferred.code, 75)
    assert_equal(deferred.out, _line_of(Done.deferred(Reason.HOST_NOT_READY, "later", 7)))
    assert_true("\"reason\":\"host_not_ready\"" in deferred.out)
    assert_true("\"retry_after_secs\":7" in deferred.out)
    assert_true(deferred.out.endswith("}\n"))
    assert_equal(_lines(deferred.out), 1)
    assert_equal(deferred.err, "tierstore update-hook prepare: exit 75 host_not_ready: later\n")

    var restore = run_update_hook(_cmd(UPDATE_HOOK_VERB, String("restore --params ", file)), recorder)
    assert_equal(restore.code, 75)

    assert_equal(len(recorder.steps), 4)
    var expected = List[Step]()
    expected.append(Step.CUTOVER)
    expected.append(Step.VERIFY)
    expected.append(Step.PREPARE)
    expected.append(Step.RESTORE)
    for i in range(4):
        assert_equal(recorder.steps[i], expected[i])
        assert_equal(recorder.params_files[i], file)
        assert_equal(recorder.versions[i], "0.5.0")
        assert_false(Bool(recorder.configs[i]), "the update hook fills in no config file")
        assert_equal(recorder.managers[i], ServiceManager.SYSTEMD_KIND)
    for i in range(4):
        if i == 2:
            assert_equal(recorder.artifacts[i].value(), "/releases/new")
        else:
            assert_false(Bool(recorder.artifacts[i]))


def test_a_bad_command_line_runs_no_step() raises:
    """A command line that is refused runs no step, writes the words to the
    error stream and gives a `bad_args` failure of the class `environment` as
    the last line. Catches: a bad command line that still runs a step."""
    var file = _params_file("args", PARAMS)
    var recorder = _never()
    var lines = List[String]()
    var words = List[String]()
    lines.append("bounce")
    words.append("unknown step \"bounce\"")
    lines.append("")
    words.append("no step given")
    lines.append("verify")
    words.append("--params <file> is required")
    lines.append(String("prepare --params ", file))
    words.append("prepare needs the staged release directory")
    lines.append(String("cutover --params ", file, " extra"))
    words.append("unexpected argument \"extra\"")
    for i in range(len(lines)):
        var got = run_update_hook(_cmd(UPDATE_HOOK_VERB, lines[i]), recorder)
        assert_equal(got.code, 1, lines[i])
        var expected = Done.fail(Reason.BAD_ARGS, words[i])
        assert_equal(got.out, _line_of(expected), lines[i])
        assert_true("\"class\":\"environment\"" in got.out)
        assert_equal(got.err, String("tierstore update-hook: ", words[i], "\n"))
    assert_equal(len(recorder.steps), 0)


def test_a_bad_params_file_runs_no_step() raises:
    """A params file that cannot be read, or is not a table of scalars with
    the required keys, runs no step and is a `bad_params` failure with the
    reason in the words. Catches: a step that runs on params it could not
    read."""
    var recorder = _never()
    var missing = run_update_hook(
        _cmd(UPDATE_HOOK_VERB, "verify --params /nonexistent/params.toml"), recorder
    )
    assert_equal(missing.code, 1)
    assert_true("\"reason\":\"bad_params\"" in missing.out)
    assert_true("\"class\":\"environment\"" in missing.out)
    assert_true("cannot read the params file" in missing.err)

    var texts = List[String]()
    var whys = List[String]()
    texts.append("not = = toml")
    whys.append("not a TOML table")
    texts.append("\"updater.target_version\" = \"0.5.0\"\n")
    whys.append("\"updater.staged_release\" is required")
    texts.append("\"updater.staged_release\" = \"relative\"\n\"updater.target_version\" = \"1\"\n")
    whys.append("plain components")
    for i in range(len(texts)):
        var file = _params_file(String("params", i), texts[i])
        var got = run_update_hook(_cmd(UPDATE_HOOK_VERB, String("cutover --params ", file)), recorder)
        assert_equal(got.code, 1)
        assert_true("\"reason\":\"bad_params\"" in got.out)
        assert_true(whys[i] in got.err, got.err)
        assert_true(got.err.startswith("tierstore update-hook: "), got.err)
    assert_equal(len(recorder.steps), 0)


def test_the_artifact_must_be_the_staged_release_of_the_params() raises:
    """The staged release `prepare` is given on the command line must be the
    one the params name: another directory runs no step and is a `bad_args`
    failure naming both, and the same directory runs the step. Catches: a
    prepare of one tree under the params of another."""
    var file = _params_file("artifact", PARAMS)
    var refused = _never()
    var other = run_update_hook(
        _cmd(UPDATE_HOOK_VERB, String("prepare /releases/other --params ", file)), refused
    )
    assert_equal(other.code, 1)
    assert_true("\"reason\":\"bad_args\"" in other.out)
    assert_equal(
        other.err,
        "tierstore update-hook: the artifact \"/releases/other\" is not the staged release"
        " updater.staged_release names (\"/releases/new\")\n",
    )
    assert_equal(len(refused.steps), 0)

    var same = Recorder(Done.ok("same tree"))
    var done = run_update_hook(
        _cmd(UPDATE_HOOK_VERB, String("prepare /releases/new --params ", file)), same
    )
    assert_equal(done.code, 0)
    assert_equal(done.out, _line_of(Done.ok("same tree")))
    assert_equal(len(same.steps), 1)


def test_a_refusal_names_its_reason_and_class() raises:
    """What each refusal is told as: a command line or an artifact is
    `bad_args`, the params are `bad_params`, both of the class `environment`,
    and the detail is the error's words. Catches: a refusal told under the
    reason of another."""
    var file = _params_file("reason", PARAMS)
    var recorder = _never()
    var args_refusal = run_update_hook(_cmd(UPDATE_HOOK_VERB, "bounce"), recorder)
    assert_equal(args_refusal.out, _line_of(Done.fail(Reason.BAD_ARGS, "unknown step \"bounce\"")))

    var no_key = _params_file("reason_key", "\"updater.target_version\" = \"0.5.0\"\n")
    var params_refusal = run_update_hook(_cmd(UPDATE_HOOK_VERB, String("verify --params ", no_key)), recorder)
    assert_equal(
        params_refusal.out,
        _line_of(Done.fail(Reason.BAD_PARAMS, "params key \"updater.staged_release\" is required")),
    )

    var artifact = run_update_hook(
        _cmd(UPDATE_HOOK_VERB, String("prepare /a --params ", file)), recorder
    )
    assert_equal(
        artifact.out,
        _line_of(
            Done.fail(
                Reason.BAD_ARGS,
                "the artifact \"/a\" is not the staged release updater.staged_release names"
                " (\"/releases/new\")",
            )
        ),
    )
    assert_equal(len(recorder.steps), 0)


def test_the_config_hook_reads_its_params_with_the_defaults_filled_in() raises:
    """The config hook runs the same verb but reads the params file with the
    defaults of a config package: the node's file and systemd, where the
    update hook leaves the file unset; its words on standard error name
    `config-hook`. Catches: a config hook that reads its params as the
    update hook does, or an update hook that fills in a config file."""
    var file = _params_file("config", PARAMS)
    var config_runner = Recorder(Done.deferred(Reason.DRAINING, "later", 10))
    var got = run_config_hook(_cmd(CONFIG_HOOK_VERB, String("cutover --params ", file)), config_runner)
    assert_equal(got.code, 75)
    assert_equal(got.out, _line_of(Done.deferred(Reason.DRAINING, "later", 10)))
    assert_equal(got.err, "tierstore config-hook cutover: exit 75 draining: later\n")
    assert_equal(len(config_runner.configs), 1)
    assert_equal(config_runner.configs[0].value(), LINUX_CONFIG_FILE)
    assert_equal(config_runner.managers[0], ServiceManager.SYSTEMD_KIND)

    var update_runner = Recorder(Done.ok("x"))
    _ = run_update_hook(_cmd(UPDATE_HOOK_VERB, String("cutover --params ", file)), update_runner)
    assert_false(Bool(update_runner.configs[0]))


def test_the_config_hook_refuses_as_the_update_hook_does() raises:
    """The config hook's command line, artifact and params refusals are the
    update hook's, told under its own verb. Catches: a config hook with a
    contract of its own."""
    var file = _params_file("config_refused", PARAMS)
    var recorder = _never()
    var bad = run_config_hook(_cmd(CONFIG_HOOK_VERB, "bounce"), recorder)
    assert_equal(bad.code, 1)
    assert_equal(bad.err, "tierstore config-hook: unknown step \"bounce\"\n")
    var other = run_config_hook(
        _cmd(CONFIG_HOOK_VERB, String("prepare /releases/other --params ", file)), recorder
    )
    assert_true("\"reason\":\"bad_args\"" in other.out)
    assert_true(other.err.startswith("tierstore config-hook: the artifact"))
    var missing = run_config_hook(_cmd(CONFIG_HOOK_VERB, "verify --params /nonexistent/params.toml"), recorder)
    assert_true("\"reason\":\"bad_params\"" in missing.out)
    assert_true("cannot read the params file" in missing.err)
    assert_equal(len(recorder.steps), 0)


def _ran_on_systemd(mut arm: SystemdArm[FakeSystemd], name: String, step_line: String, optional: String) raises -> VerbRun:
    """Runs the update hook over `arm` with a params file made from the
    staged release `NEW`, the optional lines `optional`, and the command
    `step_line` (its `--params` is added)."""
    var file = _params_file(name, params_text(NEW, None, optional))
    return run_update_hook(_cmd(UPDATE_HOOK_VERB, String(step_line, " --params ", file)), arm)


def test_the_systemd_arm_refuses_an_unknown_service_manager_for_every_step() raises:
    """A `service_manager` that is neither systemd nor launchd is refused for
    every step, `prepare` included, before anything is touched, with its
    value in the words. Catches: a step run over the systemd ports on a
    service manager the hook does not drive."""
    var arm = SystemdArm(FakeSystemd.empty())
    var steps = Step.all()
    for i in range(len(steps)):
        var line = String(steps[i].name())
        if steps[i] == Step.PREPARE:
            line = String(line, " ", NEW)
        var got = _ran_on_systemd(arm, String("unknown", i), line, "service_manager = \"foo\"\n")
        assert_equal(got.code, 1, steps[i].name())
        var expected = Done.fail(
            Reason.SERVICE_MANAGER_UNKNOWN, "service_manager \"foo\" is neither \"systemd\" nor \"launchd\""
        )
        assert_equal(got.out, _line_of(expected), steps[i].name())
    assert_equal(len(arm.ports.log()), 0)
    assert_equal(arm.ports.calls(), 0)


def test_the_systemd_arm_names_a_value_that_is_not_text() raises:
    """A `service_manager` that is not a string is refused as unknown, with
    the value as TOML writes it. Catches: a number or a boolean taken for
    systemd."""
    var arm = SystemdArm(FakeSystemd.empty())
    var got = _ran_on_systemd(arm, "unknown_number", String("prepare ", NEW), "service_manager = 3\n")
    assert_equal(
        got.out,
        _line_of(
            Done.fail(Reason.SERVICE_MANAGER_UNKNOWN, "service_manager \"3\" is neither \"systemd\" nor \"launchd\"")
        ),
    )


def test_the_systemd_arm_does_not_drive_launchd() raises:
    """A launchd service manager is refused with a `bad_args` failure that
    says the arm is not in this release, and nothing is touched. Catches: a
    launchd node run over the systemd ports."""
    var arm = SystemdArm(FakeSystemd.empty())
    var got = _ran_on_systemd(
        arm,
        "launchd",
        String("prepare ", NEW),
        "service_manager = \"launchd\"\nlaunchd_label = \"tierstore\"\n",
    )
    assert_equal(got.code, 1)
    assert_equal(
        got.out,
        _line_of(Done.fail(Reason.BAD_ARGS, "update-hook of the launchd arm is not in this release of the Mojo tierstore")),
    )
    assert_equal(got.err, String(
        "tierstore update-hook prepare: exit 1 bad_args: update-hook of the launchd arm is not in this release of the Mojo tierstore\n"
    ))
    assert_equal(len(arm.ports.log()), 0)


def test_the_systemd_arm_runs_the_prepare_of_a_first_install() raises:
    """A `prepare` of a first install on an empty host, whose staged release
    has the hand-over capabilities, succeeds through the whole verb: exit 0,
    one success line, nothing on standard error, and the record names the
    update. Catches: a verb that does not reach the systemd steps, or loses
    the ports' state."""
    var arm = SystemdArm(FakeSystemd.empty())
    var words = List[String]()
    words.append(HANDOFF_CAPABILITY)
    words.append(HANDOFF_STATE_DIR_CAPABILITY)
    arm.ports.set_capabilities(NEW, words)
    var got = _ran_on_systemd(arm, "first_install", String("prepare ", NEW), "config_file = \"/etc/tierstore/config.toml\"\n")
    assert_equal(got.code, 0, got.out)
    assert_equal(got.err, "")
    assert_equal(_lines(got.out), 1)
    assert_true("\"class\":\"release\"" in got.out)
    assert_true(arm.ports.record().updating)


def test_the_systemd_arm_refuses_a_step_that_is_not_in_this_release_untouched() raises:
    """A `cutover` of the systemd arm is refused with `bad_args` before the
    lock is taken or the record read: the fake saw no call. Catches: a step
    that is not in this release touching the host."""
    var arm = SystemdArm(FakeSystemd.installed())
    var got = _ran_on_systemd(arm, "not_in_release", "cutover", "")
    assert_equal(got.code, 1)
    assert_true("\"reason\":\"bad_args\"" in got.out)
    assert_true("not in this release of the Mojo tierstore" in got.err)
    assert_equal(arm.ports.calls(), 0)
    assert_equal(len(arm.ports.log()), 0)


def test_the_config_arm_refuses_restore_as_not_a_step() raises:
    """`restore` is not a step of the config hook: `bad_args`, with the words
    of the Rust release. Catches: a config package that has a boot step."""
    var file = _params_file("config_restore", PARAMS)
    var arm = ConfigArm()
    var got = run_config_hook(_cmd(CONFIG_HOOK_VERB, String("restore --params ", file)), arm)
    assert_equal(got.code, 1)
    assert_equal(
        got.out,
        _line_of(
            Done.fail(
                Reason.BAD_ARGS, "restore is not a step of config-hook: a config package has no boot step"
            )
        ),
    )
    assert_equal(
        got.err,
        "tierstore config-hook restore: exit 1 bad_args: restore is not a step of config-hook: a config package has no boot step\n",
    )


def test_the_config_arm_says_the_other_steps_are_not_in_this_release() raises:
    """Every step of the config hook but `restore` is refused with `bad_args`
    naming the step, until it is ported. Catches: a config hook step that
    answers success without doing anything."""
    var file = _params_file("config_steps", PARAMS)
    var arm = ConfigArm()
    var steps = Step.all()
    for i in range(len(steps)):
        if steps[i] == Step.RESTORE:
            continue
        var line = String(steps[i].name())
        if steps[i] == Step.PREPARE:
            line = String(line, " /releases/new")
        var got = run_config_hook(_cmd(CONFIG_HOOK_VERB, String(line, " --params ", file)), arm)
        assert_equal(got.code, 1, steps[i].name())
        assert_equal(
            got.out,
            _line_of(
                Done.fail(
                    Reason.BAD_ARGS,
                    String("config-hook ", steps[i].name(), " is not in this release of the Mojo tierstore"),
                )
            ),
            steps[i].name(),
        )


def test_the_config_arm_refuses_an_unknown_service_manager_first() raises:
    """A service manager that is neither systemd nor launchd is refused for
    every step of the config hook, `restore` included, as the Rust release
    does before it looks at the step. Catches: a restore or a step answered
    on a service manager the hook does not drive."""
    var file = _params_file(
        "config_unknown", String(PARAMS, "service_manager = \"foo\"\n")
    )
    var arm = ConfigArm()
    var got = run_config_hook(_cmd(CONFIG_HOOK_VERB, String("restore --params ", file)), arm)
    assert_equal(
        got.out,
        _line_of(
            Done.fail(
                Reason.SERVICE_MANAGER_UNKNOWN, "service_manager \"foo\" is neither \"systemd\" nor \"launchd\""
            )
        ),
    )


def main() raises:
    test_the_step_is_run_with_the_params_and_its_report_is_the_line()
    test_a_bad_command_line_runs_no_step()
    test_a_bad_params_file_runs_no_step()
    test_the_artifact_must_be_the_staged_release_of_the_params()
    test_a_refusal_names_its_reason_and_class()
    test_the_config_hook_reads_its_params_with_the_defaults_filled_in()
    test_the_config_hook_refuses_as_the_update_hook_does()
    test_the_systemd_arm_refuses_an_unknown_service_manager_for_every_step()
    test_the_systemd_arm_names_a_value_that_is_not_text()
    test_the_systemd_arm_does_not_drive_launchd()
    test_the_systemd_arm_runs_the_prepare_of_a_first_install()
    test_the_systemd_arm_refuses_a_step_that_is_not_in_this_release_untouched()
    test_the_config_arm_refuses_restore_as_not_a_step()
    test_the_config_arm_says_the_other_steps_are_not_in_this_release()
    test_the_config_arm_refuses_an_unknown_service_manager_first()
