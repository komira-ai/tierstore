# =============================================================================
# test_runner.mojo: the real runner of programs (`SystemRunner`) and the fake of
# the tests (`FakeRunner`), held to the Rust release's runner
# (machine/runner.rs): what a program that ends leaves, the closed environment,
# the output cap, a program that never ends, one that cannot be started, and the
# user it runs as.
#
# No test measures time: a limit is either far beyond what the program needs
# (the programs here end at once), or one the program can never meet (it sleeps
# 30 seconds).
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from libc.process_calls import geteuid
from tierstore_hook.runner import (
    Call,
    Ids,
    MAX_OUTPUT,
    Output,
    RunFailed,
    SystemRunner,
    duration_text,
)
from tierstore_hook.testing_runner import FakeRunner

comptime _AMPLE_MS = 60000


def _sh(script: String, limit_ms: Int = _AMPLE_MS) -> Call:
    var words: List[String] = ["-c", script]
    return Call("/bin/sh", words, limit_ms)


def test_a_program_that_ends_leaves_its_status_and_both_streams() raises:
    """A program that writes both streams and exits 3 gives its status and
    each stream whole and apart. Catches: streams mixed, or a status lost."""
    var runner = SystemRunner()
    var out = runner.run(_sh("echo out; echo err >&2; exit 3"))
    assert_true(Bool(out.code))
    assert_equal(out.code.value(), 3)
    assert_equal(out.stdout, "out\n")
    assert_equal(out.stderr, "err\n")


def test_a_program_ended_by_a_signal_has_no_status() raises:
    """A program killed by SIGKILL has no exit status. Catches: a signal read
    as a status, which would pass for a refusal."""
    var runner = SystemRunner()
    var out = runner.run(_sh("kill -9 $$"))
    assert_false(Bool(out.code))


def test_the_child_has_a_closed_environment() raises:
    """The child is given a `PATH` of its own and `LC_ALL=C`, and nothing of
    the hook's environment. Catches: the locale or the search path of the
    hook handed on."""
    var runner = SystemRunner()
    var out = runner.run(_sh("echo \"$PATH|$LC_ALL|${HOME-unset}|${LANG-unset}\""))
    assert_equal(out.stdout, "/usr/sbin:/usr/bin:/sbin:/bin|C|unset|unset\n")


def test_the_child_reads_an_empty_input() raises:
    """`cat` reads end of file at once and ends. Catches: a child that waits on
    the hook's own standard input."""
    var runner = SystemRunner()
    var words = List[String]()
    var out = runner.run(Call("/bin/cat", words, _AMPLE_MS))
    assert_equal(out.code.value(), 0)
    assert_equal(out.stdout, "")


def test_output_past_the_cap_is_cut_and_the_program_is_not_stuck() raises:
    """A program that writes twice the cap on standard output still ends, and
    the first `MAX_OUTPUT` bytes are kept. Catches: a reader that stops at the
    cap (the program would block on a full pipe), or one that keeps it all."""
    var runner = SystemRunner()
    var out = runner.run(_sh("head -c 2097152 /dev/zero | tr '\\0' 'x'"))
    assert_equal(out.code.value(), 0)
    assert_equal(out.stdout.byte_length(), MAX_OUTPUT)


def test_a_program_that_never_ends_is_killed_at_its_limit() raises:
    """A program that never ends (a loop with no exit) with a limit of 100 ms
    is killed and reported as timed out, with the Rust words; no outcome
    depends on how long anything takes. Catches: a runner that waits for a
    program past its limit."""
    var runner = SystemRunner()
    var raised = False
    try:
        _ = runner.run(_sh("while :; do sleep 1; done", 100))
    except why:
        raised = True
        assert_true(why.timed_out)
        assert_equal(String(why), "no end after 100ms, killed")
    assert_true(raised)


def test_a_program_that_cannot_be_started_is_a_spawn_failure() raises:
    """A path with no program raises a failure that names the path and is not a
    timeout. Catches: a missing program reported as an exit status."""
    var runner = SystemRunner()
    var raised = False
    var words = List[String]()
    try:
        _ = runner.run(Call("/nonexistent/program", words, _AMPLE_MS))
    except why:
        raised = True
        assert_false(why.timed_out)
        assert_true(String(why).startswith("cannot run: /nonexistent/program: errno "))
    assert_true(raised)


def test_a_program_runs_as_the_ids_asked() raises:
    """As root the program runs with the user and group ids of the call; as
    another user, asking for root is refused and nothing runs. Catches: a drop
    of ids that is skipped, or a refusal that runs the program as the caller."""
    var runner = SystemRunner()
    if geteuid() == UInt32(0):
        var out = runner.run(_sh("echo $(id -u):$(id -g)").running_as(Ids(UInt32(65534), UInt32(65533))))
        assert_equal(out.stdout, "65534:65533\n")
        return
    var raised = False
    try:
        _ = runner.run(_sh("echo ran").running_as(Ids(UInt32(0), UInt32(0))))
    except why:
        raised = True
        assert_true(String(why).startswith("cannot run: /bin/sh: errno "))
    assert_true(raised)


def test_stderr_text_is_trimmed_and_cut_at_300_characters() raises:
    """The words of a message take the trimmed start of standard error, at most
    300 characters (not bytes). Catches: a message that carries a whole page of
    error, or cuts a character in two."""
    assert_equal(Output(Optional(1), "", "  boom \n").stderr_text(), "boom")
    var long = String()
    for _ in range(400):
        long += "é"
    var cut = Output(Optional(1), "", long).stderr_text()
    assert_equal(cut.byte_length(), 600)
    var short = String()
    for _ in range(300):
        short += "y"
    assert_equal(Output(Optional(1), "", short).stderr_text(), short)


def test_durations_are_written_as_rust_debug_writes_them() raises:
    """`120s`, `2.5s`, `500ms`, `1.005s`. Catches: a message that disagrees
    with the Rust release's in its time."""
    assert_equal(duration_text(120000), "120s")
    assert_equal(duration_text(1000000), "1000s")
    assert_equal(duration_text(2500), "2.5s")
    assert_equal(duration_text(1005), "1.005s")
    assert_equal(duration_text(500), "500ms")
    assert_equal(duration_text(0), "0s")


def test_a_call_is_described_by_its_words() raises:
    """The program and each argument, space separated. Catches: a message that
    hides what was run."""
    var words: List[String] = ["show", "--", "x"]
    assert_equal(Call("/usr/bin/systemctl", words, 1).describe(), "/usr/bin/systemctl show -- x")


def test_the_fake_answers_in_script_order_and_keeps_the_calls() raises:
    """A script made with `times` is used up, then the next that matches
    answers; a call no script matches cannot be started; every call is kept.
    Catches: a fake that answers what it was not told to."""
    var fake = FakeRunner()
    fake.ends("/bin/a", 0, "one", "", 1)
    fake.ends("/bin/a", 7, "two")
    var words = List[String]()
    assert_equal(fake.run(Call("/bin/a", words, 5)).stdout, "one")
    var second = fake.run(Call("/bin/a", words, 5))
    assert_equal(second.stdout, "two")
    assert_equal(second.code.value(), 7)
    var raised = False
    try:
        _ = fake.run(Call("/bin/b", words, 5))
    except why:
        raised = True
        assert_true(String(why).startswith("cannot run:"))
    assert_true(raised)
    assert_equal(len(fake.calls), 3)
    assert_equal(fake.lines()[2], "/bin/b")


def main() raises:
    test_a_program_that_ends_leaves_its_status_and_both_streams()
    test_a_program_ended_by_a_signal_has_no_status()
    test_the_child_has_a_closed_environment()
    test_the_child_reads_an_empty_input()
    test_output_past_the_cap_is_cut_and_the_program_is_not_stuck()
    test_a_program_that_never_ends_is_killed_at_its_limit()
    test_a_program_that_cannot_be_started_is_a_spawn_failure()
    test_a_program_runs_as_the_ids_asked()
    test_stderr_text_is_trimmed_and_cut_at_300_characters()
    test_durations_are_written_as_rust_debug_writes_them()
    test_a_call_is_described_by_its_words()
    test_the_fake_answers_in_script_order_and_keeps_the_calls()
