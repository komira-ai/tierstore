# =============================================================================
# test_binary_arm.mojo: the arm the tierstore binary runs the update hook's
# steps on when it has no ports of a real machine (`BinaryArm`: no systemctl, no
# markers, no state directory; the program of this release runs `SystemdArm`
# over `Machine`, tested in test_machine_steps.mojo), so it refuses
# every step by name after the command line and the params file were read,
# as the config hook's arm does: a service manager the hook does not know is
# refused first, as the Rust release refuses it before it looks at the step.
# =============================================================================

from std.os import makedirs
from std.testing import assert_equal, assert_true

from runtime_paths import test_tmpdir

from tierstore_hook.args import Step
from tierstore_hook.report import Done, Reason
from tierstore_hook.verb import BinaryArm, UPDATE_HOOK_VERB, run_update_hook

comptime PARAMS = "\"updater.staged_release\" = \"/releases/new\"\n\"updater.target_version\" = \"0.5.0\"\n"


def _params_file(name: String, text: String) raises -> String:
    """A params file of `text` in a scratch directory of this test run."""
    var dir = String(test_tmpdir(), "/hook_binary_arm_", name)
    makedirs(dir, exist_ok=True)
    var path = String(dir, "/params.toml")
    with open(path, "w") as file:
        file.write(text)
    return path^


def _cmd(step_line: String, file: String) -> List[String]:
    var out = List[String]()
    out.append("tierstore")
    out.append(UPDATE_HOOK_VERB)
    for word in step_line.split(" "):
        out.append(String(word))
    out.append("--params")
    out.append(file)
    return out^


def _line_of(done: Done) -> String:
    return String(done.report.to_line(), "\n")


def test_the_binary_arm_refuses_every_step_naming_it() raises:
    """Each step, the boot step included, is refused with
    `bad_args` naming the step and why, exit 1, with the line on standard
    error a step that did not succeed writes. Catches: a binary that answers
    success for a step it never ran, after which hostkeeper records an update
    that did not happen."""
    var file = _params_file("steps", PARAMS)
    for step in Step.all():
        var line = String(step.name())
        if step == Step.PREPARE:
            line = String(line, " /releases/new")
        var arm = BinaryArm()
        var got = run_update_hook(_cmd(line, file), arm)
        var why = String(
            "update-hook ", step.name(), " is not in this release of the Mojo tierstore: it has no ports of a real machine yet"
        )
        assert_equal(got.code, 1, step.name())
        assert_equal(got.out, _line_of(Done.fail(Reason.BAD_ARGS, why)), step.name())
        assert_equal(got.err, String("tierstore update-hook ", step.name(), ": exit 1 bad_args: ", why, "\n"))


def test_the_binary_arm_refuses_an_unknown_service_manager_first() raises:
    """A service manager that is neither systemd nor launchd is refused for
    every step before the step is looked at, with the Rust release's reason
    and words. Catches: an update on a host whose params name a manager the
    hook does not drive, reported as a missing step instead."""
    var file = _params_file("unknown", String(PARAMS, "service_manager = \"foo\"\n"))
    var arm = BinaryArm()
    var got = run_update_hook(_cmd("verify", file), arm)
    assert_equal(got.code, 1)
    assert_equal(
        got.out,
        _line_of(
            Done.fail(Reason.SERVICE_MANAGER_UNKNOWN, "service_manager \"foo\" is neither \"systemd\" nor \"launchd\"")
        ),
    )
    assert_true("service_manager_unknown" in got.err)


def main() raises:
    test_the_binary_arm_refuses_every_step_naming_it()
    test_the_binary_arm_refuses_an_unknown_service_manager_first()
