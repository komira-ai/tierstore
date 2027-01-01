# =============================================================================
# test_here.mojo: the verbs on the machine the program runs on (here.mojo), held
# to the refusals that touch nothing of the host: a command line the verb
# refuses is answered before any file is opened or any program run, so these
# tests never install or start anything.
# =============================================================================

from std.testing import assert_equal

from tierstore_hook.here import run_install_binary_here, run_update_hook_here


def _list(*words: String) -> List[String]:
    var out = List[String]()
    for word in words:
        out.append(word)
    return out^


def test_the_update_hook_on_this_machine_refuses_an_unknown_step_before_touching_it() raises:
    """The update hook run on this machine with a step it does not have exits 1
    with the refusal on standard error and its last line on standard output,
    before a params file is read or a unit is looked at. Catches: a hook that
    reads the host before it reads its command line."""
    var got = run_update_hook_here(_list("tierstore", "update-hook", "bounce"))
    assert_equal(got.code, 1)
    assert_equal(got.err, "tierstore update-hook: unknown step \"bounce\"\n")
    assert_equal(len(got.out.split("\n")), 2)


def test_install_binary_on_this_machine_refuses_a_command_line_that_is_not_its_form() raises:
    """`install-binary` run on this machine with an argument it does not know
    exits 2 with the refusal and the usage, and puts nothing in place. Catches:
    a refused line that goes on to install a binary on the host."""
    var got = run_install_binary_here(_list("tierstore", "update-hook", "install-binary", "--bogus"))
    assert_equal(got.code, 2)
    assert_equal(got.out, "")
    assert_equal(
        got.err,
        String(
            "tierstore update-hook install-binary: unexpected argument \"--bogus\"\n",
            "usage: tierstore update-hook install-binary [--release <dir>] [--run-as <account> -- <program> [<args>...]]\n",
        ),
    )


def main() raises:
    test_the_update_hook_on_this_machine_refuses_an_unknown_step_before_touching_it()
    test_install_binary_on_this_machine_refuses_a_command_line_that_is_not_its_form()
