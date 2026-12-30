# =============================================================================
# test_install_binary.mojo: the command line of `tierstore update-hook
# install-binary` (the Rust release's
# crates/tierstore/src/server/update_hook/args_tests.rs, its three tests of
# `InstallBinary`), how the verb selects it, and what the verb answers in this
# release of the Mojo tierstore, which parses the command line of the units
# that run it and puts no binary in place yet.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import ArgsError, InstallBinary
from tierstore_hook.install_binary import (
    INSTALL_BINARY_USAGE,
    INSTALL_BINARY_WORD,
    run_install_binary,
    selects_install_binary,
)


def _list(*words: String) -> List[String]:
    var out = List[String]()
    for word in words:
        out.append(word)
    return out^


def _install(args: List[String]) raises -> InstallBinary:
    """The form `args` (the words after `install-binary`) is read as; a test
    failure when it is refused."""
    try:
        return InstallBinary.parse(args)
    except e:
        raise Error(String("refused: ", e))


def _refusal(args: List[String]) -> String:
    """The words `args` is refused with, or `accepted`."""
    try:
        _ = InstallBinary.parse(args)
    except e:
        return String(e)
    return "accepted"


def _refusal_kind(args: List[String]) -> Int:
    """The kind of the refusal of `args`, or -1 when it is accepted."""
    try:
        _ = InstallBinary.parse(args)
    except e:
        return e.kind
    return -1


def test_install_binary_takes_the_release_directory() raises:
    """`install-binary` with only `--release` names the release directory and
    asks for no program; with no argument it names no release (the verb's
    own is used) and no program. Catches: a `--release` dropped, which would
    put in place the binary of the release that runs the verb and not the
    one the unit names."""
    var parsed = _install(_list("--release", "/packages/tierstore/current"))
    assert_true(parsed.release)
    assert_equal(parsed.release.value(), "/packages/tierstore/current")
    assert_false(parsed.run_as)
    var own = _install(List[String]())
    assert_false(own.release)
    assert_false(own.run_as)


def test_install_binary_run_as_takes_the_program_and_all_it_is_given() raises:
    """`--run-as <account> -- <program> <args>...` names the account, the
    program and every word after the `--` as the program's arguments, flags of
    the program (even `--release` and a second `--`) included, in either order
    of the two flags. Catches: a program's own `--release` or `--` read as the
    verb's, which would run the service with a command line the plist never
    gave it."""
    var release_first = _install(
        _list(
            "--release",
            "/cur",
            "--run-as",
            "_tierstore",
            "--",
            "/usr/local/libexec/tierstore/tierstore",
            "--config",
            "/etc/t.toml",
            "--release",
            "--",
        )
    )
    var release_last = _install(
        _list(
            "--run-as",
            "_tierstore",
            "--release",
            "/cur",
            "--",
            "/usr/local/libexec/tierstore/tierstore",
            "--config",
            "/etc/t.toml",
            "--release",
            "--",
        )
    )
    var both = List[InstallBinary]()
    both.append(release_first^)
    both.append(release_last^)
    for parsed in both:
        assert_equal(parsed.release.value(), "/cur")
        assert_true(parsed.run_as)
        var run_as = parsed.run_as.value().copy()
        assert_equal(run_as.account, "_tierstore")
        assert_equal(run_as.program, "/usr/local/libexec/tierstore/tierstore")
        assert_equal(len(run_as.args), 4)
        assert_equal(run_as.args[0], "--config")
        assert_equal(run_as.args[1], "/etc/t.toml")
        assert_equal(run_as.args[2], "--release")
        assert_equal(run_as.args[3], "--")


def test_install_binary_refuses_a_command_line_that_is_not_its_form() raises:
    """The refusals of the command line and their exact words: a `--release`
    with no directory or given twice, a `--run-as` with no account, given
    twice, or with no `--` and program after it, a `--` that follows no
    `--run-as`, and any other argument. Catches: a command line read
    leniently, which would put a binary in place from a directory or for an
    account the unit did not name."""
    assert_equal(_refusal(_list("--release")), "--release needs a directory")
    assert_equal(_refusal_kind(_list("--release")), ArgsError.MISSING_RELEASE_DIR)
    assert_equal(_refusal(_list("--release", "/a", "--release", "/b")), "--release given twice")
    assert_equal(_refusal_kind(_list("--release", "/a", "--release", "/b")), ArgsError.DUPLICATE_RELEASE)
    assert_equal(_refusal(_list("--release", "/a", "--run-as")), "--run-as needs an account")
    assert_equal(_refusal_kind(_list("--release", "/a", "--run-as")), ArgsError.MISSING_ACCOUNT)
    assert_equal(_refusal(_list("--release", "/a", "--run-as", "x", "--run-as", "y")), "--run-as given twice")
    assert_equal(
        _refusal_kind(_list("--release", "/a", "--run-as", "x", "--run-as", "y")), ArgsError.DUPLICATE_RUN_AS
    )
    comptime NO_PROGRAM = "--run-as <account> needs `-- <program> [<args>...]` after it"
    assert_equal(_refusal(_list("--release", "/a", "--run-as", "x")), NO_PROGRAM)
    assert_equal(_refusal_kind(_list("--release", "/a", "--run-as", "x")), ArgsError.MISSING_PROGRAM)
    assert_equal(_refusal(_list("--release", "/a", "--run-as", "x", "--")), NO_PROGRAM)
    assert_equal(_refusal(_list("--release", "/a", "--")), 'unexpected argument "--"')
    assert_equal(_refusal_kind(_list("--release", "/a", "--bogus")), ArgsError.UNEXPECTED)
    assert_equal(_refusal(_list("--release", "/a", "--bogus")), 'unexpected argument "--bogus"')
    assert_equal(_refusal(_list("--release", "/a", "/b")), 'unexpected argument "/b"')


def test_install_binary_is_selected_by_the_word_after_the_verb() raises:
    """The form is chosen by the word right after `update-hook` alone: not by
    a step's argument, a later word or a command line too short to have it.
    Catches: a step whose params file is named `install-binary` taken for the
    install, or the install read as an unknown step."""
    assert_equal(INSTALL_BINARY_WORD, "install-binary")
    assert_true(selects_install_binary(_list("tierstore", "update-hook", "install-binary")))
    assert_true(selects_install_binary(_list("tierstore", "update-hook", "install-binary", "--release", "/r")))
    assert_false(selects_install_binary(_list("tierstore", "update-hook")))
    assert_false(selects_install_binary(_list("tierstore", "update-hook", "verify", "install-binary")))
    assert_false(selects_install_binary(_list("tierstore", "update-hook", "install-binary-v2")))


def test_a_refused_install_binary_line_exits_2_with_the_usage() raises:
    """A command line `install-binary` refuses exits 2 with nothing on standard
    output and, on standard error, the refusal after the verb's words and then
    the usage, as the Rust release writes them. Catches: a refused line that a
    unit's start takes for a binary in place (exit 0), or for a failure to put
    one (exit 1)."""
    assert_equal(
        INSTALL_BINARY_USAGE,
        "usage: tierstore update-hook install-binary [--release <dir>] [--run-as <account> -- <program> [<args>...]]",
    )
    var got = run_install_binary(_list("tierstore", "update-hook", "install-binary", "--release"))
    assert_equal(got.code, 2)
    assert_equal(got.out, "")
    assert_equal(
        got.err,
        String("tierstore update-hook install-binary: --release needs a directory\n", INSTALL_BINARY_USAGE, "\n"),
    )
    var bogus = run_install_binary(_list("tierstore", "update-hook", "install-binary", "--bogus"))
    assert_equal(bogus.code, 2)
    assert_equal(
        bogus.err,
        String('tierstore update-hook install-binary: unexpected argument "--bogus"\n', INSTALL_BINARY_USAGE, "\n"),
    )


def test_an_install_binary_this_release_cannot_do_exits_1_naming_why() raises:
    """Every command line the verb takes (no flag, `--release`, and
    `--run-as` with a program) exits 1 with one line on standard error that
    says this release puts no binary in place, and runs no program. Catches:
    a release that answers 0 for a binary it never put in place, after which
    the unit starts an old copy as if it were the new one."""
    comptime LINE = "tierstore update-hook install-binary: install-binary is not in this release of the Mojo tierstore: it has no ports of a real machine yet\n"
    var lines = List[List[String]]()
    lines.append(_list("tierstore", "update-hook", "install-binary"))
    lines.append(_list("tierstore", "update-hook", "install-binary", "--release", "/cur"))
    lines.append(
        _list(
            "tierstore",
            "update-hook",
            "install-binary",
            "--release",
            "/cur",
            "--run-as",
            "_tierstore",
            "--",
            "/usr/local/libexec/tierstore/tierstore",
            "--config",
            "/etc/t.toml",
        )
    )
    for line in lines:
        var got = run_install_binary(line)
        assert_equal(got.code, 1)
        assert_equal(got.out, "")
        assert_equal(got.err, LINE)


def main() raises:
    test_install_binary_takes_the_release_directory()
    test_install_binary_run_as_takes_the_program_and_all_it_is_given()
    test_install_binary_refuses_a_command_line_that_is_not_its_form()
    test_install_binary_is_selected_by_the_word_after_the_verb()
    test_a_refused_install_binary_line_exits_2_with_the_usage()
    test_an_install_binary_this_release_cannot_do_exits_1_naming_why()
