# =============================================================================
# test_capabilities.mojo: `tierstore --capabilities` (the Rust release's
# crates/tierstore/src/server/build_info_tests.rs and the capabilities tests
# of crates/tierstore/tests/s3_front/binary.rs).
#
# This release lists no hand-over word (docs/design/mojo-tierstore.md,
# section 5.4, item 3): it neither offers nor takes `take 1`, so an update
# hook, the Rust one or the Mojo one, switches to or from it only by a
# restart, and refuses the update of a node with a mount unless the operator
# declared `mode = "restart"`.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_config import HostFacts
from tierstore_hook.ports import (
    CACHE_HANDOFF_CAPABILITY,
    HANDOFF_CAPABILITY,
    HANDOFF_EXEC_CAPABILITY,
    HANDOFF_SERVICE_CAPABILITY,
    HANDOFF_STATE_DIR_CAPABILITY,
)
from tierstore_cli import Release, Run, capabilities, capabilities_text, run_with


def _no_host() -> HostFacts:
    """A host no run of this file reads."""
    return HostFacts(euid=0, memory_bytes=0)


def _run(*words: String) -> Run:
    var argv = List[String]()
    argv.append("tierstore")
    for word in words:
        argv.append(word)
    return run_with(argv, Release("1.2.3", "0123456789ab"), _no_host)


def _assert_run(run: Run, code: Int, stdout: String, stderr: String) raises:
    assert_equal(run.err, stderr)
    assert_equal(run.out, stdout)
    assert_equal(run.code, code)


def test_capabilities_lists_no_hand_over_word() raises:
    """`--capabilities` exits 0 and prints nothing: none of the words an
    update hook reads to hand a node over (`handoff-socket-v1`,
    `handoff-cache-v1`, `handoff-state-dir-v1`, `handoff-service-v1`,
    `handoff-exec-v1`), and not `handover-v1`, whose behaviours this release
    does not have either. Catches: a release that promises a hand-over it
    cannot do, which a hook would then try between the Rust and the Mojo
    binary and leave the node with no instance serving."""
    _assert_run(_run("--capabilities"), 0, "", "")
    var listed = capabilities()
    assert_equal(len(listed), 0)
    var words = List[String]()
    words.append(HANDOFF_CAPABILITY)
    words.append(CACHE_HANDOFF_CAPABILITY)
    words.append(HANDOFF_STATE_DIR_CAPABILITY)
    words.append(HANDOFF_SERVICE_CAPABILITY)
    words.append(HANDOFF_EXEC_CAPABILITY)
    words.append("handover-v1")
    for word in words:
        assert_false(word in capabilities_text(listed), word)


def test_capabilities_are_printed_one_to_a_line() raises:
    """The text of a list is each name and a newline, and nothing for none.
    Catches: a list printed on one line, which a hook would read as one word
    and so never as `handoff-socket-v1`."""
    assert_equal(capabilities_text(List[String]()), "")
    var one = List[String]()
    one.append("one")
    assert_equal(capabilities_text(one), "one\n")
    one.append("two")
    assert_equal(capabilities_text(one), "one\ntwo\n")


def test_capabilities_with_another_flag_is_refused_naming_it() raises:
    """`--capabilities` beside any other argument, wherever it stands, exits 2
    with nothing on standard output and the first other argument named, as
    the Rust release writes it; given twice it is still the flag. Catches: a
    `--capabilities --config <file>` that answers the list and drops the
    file, or a check of the file that ignores the flag."""
    comptime TAKES = "tierstore: --capabilities takes no other flag, got "
    _assert_run(_run("--capabilities", "--version"), 2, "", String(TAKES, "--version\n"))
    _assert_run(_run("--config", "/n.toml", "--capabilities"), 2, "", String(TAKES, "--config\n"))
    _assert_run(_run("--capabilities", "--check-config"), 2, "", String(TAKES, "--check-config\n"))
    _assert_run(_run("--capabilities", "--capabilities"), 0, "", "")


def test_capabilities_with_a_value_is_not_the_flag() raises:
    """`--capabilities=x` is not the flag: it is refused as the run refuses an
    argument it does not take. Catches: a list answered for a command line
    that asked for something else."""
    _assert_run(_run("--capabilities=x"), 2, "", 'tierstore: unexpected argument "--capabilities=x"\n')


def test_a_verb_answers_before_capabilities() raises:
    """A verb in first place is answered before `--capabilities` is looked
    for, as in the Rust release: `update-hook --capabilities` is the hook's
    command line, refused as an unknown step. Catches: a hook command line
    whose words are taken for the binary's flags."""
    var run = _run("update-hook", "--capabilities")
    assert_equal(run.code, 1)
    assert_equal(run.err, 'tierstore update-hook: unknown step "--capabilities"\n')
    assert_true(run.out.startswith("{"))


def main() raises:
    test_capabilities_lists_no_hand_over_word()
    test_capabilities_are_printed_one_to_a_line()
    test_capabilities_with_another_flag_is_refused_naming_it()
    test_capabilities_with_a_value_is_not_the_flag()
    test_a_verb_answers_before_capabilities()
