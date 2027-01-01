# =============================================================================
# test_install_binary.mojo: the command line of `tierstore update-hook
# install-binary` (the Rust release's
# crates/tierstore/src/server/update_hook/args_tests.rs, its three tests of
# `InstallBinary`), how the verb selects it, and what the verb does: it puts the
# binary of a release at the service binary path (over a scratch root and a fake
# runner, and on this machine for the refusals that touch nothing) and executes
# the program of `--run-as` as the account (a fake `Execer`).
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from libc.at_calls import at_cwd, fchmodat, symlinkat
from libc.path_calls import lstat
from libc.process_calls import geteuid
from tierstore_hook.args import ArgsError, InstallBinary
from tierstore_hook.install_binary import (
    INSTALL_BINARY_USAGE,
    INSTALL_BINARY_WORD,
    Execer,
    SystemExec,
    release_of_binary,
    run_install_binary,
    run_install_binary_over,
    selects_install_binary,
)
from tierstore_hook.machine import Machine, MachineConfig
from tierstore_hook.runner import Ids
from tierstore_hook.testing_runner import FakeRunner, make_release, put_file, scratch_machine, scratch_root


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


def test_an_install_binary_on_this_machine_whose_release_cannot_be_read_exits_1() raises:
    """On this machine (the real files, nothing of the test's) a release that is
    not there is refused with the Rust words and exit 1, before anything is put
    in place; with `--run-as` a process that is not root is refused first, with
    the user it runs as. Catches: a release that answers 0 for a binary it never
    put in place, after which the unit starts an old copy as if it were the new
    one."""
    comptime GONE = "tierstore update-hook install-binary: host: the release /nonexistent-tierstore-release cannot be read: no such file or directory\n"
    var plain = run_install_binary(
        _list("tierstore", "update-hook", "install-binary", "--release", "/nonexistent-tierstore-release")
    )
    assert_equal(plain.code, 1)
    assert_equal(plain.out, "")
    assert_equal(plain.err, GONE)
    var as_account = run_install_binary(
        _list(
            "tierstore",
            "update-hook",
            "install-binary",
            "--release",
            "/nonexistent-tierstore-release",
            "--run-as",
            "_tierstore",
            "--",
            "/usr/local/libexec/tierstore/tierstore",
        )
    )
    assert_equal(as_account.code, 1)
    assert_equal(as_account.out, "")
    if geteuid() == UInt32(0):
        assert_equal(as_account.err, GONE)
    else:
        assert_equal(
            as_account.err,
            String(
                "tierstore update-hook install-binary: --run-as needs a process that runs as root, and this one runs as user ",
                Int(geteuid()),
                "\n",
            ),
        )


struct _Exec(Execer):
    """What executes the program: nothing; it keeps the call."""

    var calls: List[String]
    var why: String

    def __init__(out self, why: String = "no such file or directory"):
        self.calls = List[String]()
        self.why = why

    def exec(mut self, ids: Ids, program: String, args: List[String]) -> String:
        var line = String(Int(ids.uid), ":", Int(ids.gid), " ", program)
        for arg in args:
            line += String(" ", arg)
        self.calls.append(line)
        return self.why


def _line(*words: String) -> List[String]:
    var out = _list("tierstore", "update-hook", "install-binary")
    for word in words:
        out.append(word)
    return out^


def _root_machine(root: String) -> Machine[FakeRunner]:
    """A machine over `root` whose hook runs as root, for `--run-as`; the files
    are the test user's own."""
    var uid = geteuid()
    return Machine(MachineConfig(root, uid, uid, UInt32(0)), FakeRunner())


def _read(path: String) raises -> String:
    with open(path, "r") as file:
        return file.read()


def test_install_binary_puts_the_binary_of_the_release_it_names_and_exits_0() raises:
    """`--release <dir>` copies that release's `bin/tierstore` to the service
    binary path under the root, exit 0, nothing on either stream and no program
    executed. Catches: a unit's start that runs the old copy."""
    var root = scratch_root("install_form")
    _ = make_release(root, "/pkg/0.4.0", "new bytes")
    var machine = scratch_machine(root)
    var execer = _Exec()
    var got = run_install_binary_over(_line("--release", "/pkg/0.4.0"), machine, Optional[String](), execer)
    assert_equal(got.code, 0)
    assert_equal(got.out, "")
    assert_equal(got.err, "")
    assert_equal(_read(String(root, "/usr/local/libexec/tierstore/tierstore")), "new bytes")
    assert_equal(len(execer.calls), 0)


def test_install_binary_resolves_the_link_current_to_the_release_it_names() raises:
    """A `--release` that is a link (hostkeeper's `current`, with a relative
    target) installs the binary of the version directory it names. Catches: the
    binary of another release put in place, or a link read as a release."""
    var root = scratch_root("install_link_current")
    _ = make_release(root, "/pkg/0.3.0", "old")
    _ = make_release(root, "/pkg/0.4.0", "new")
    symlinkat("0.4.0", at_cwd(), String(root, "/pkg/current"))
    var machine = scratch_machine(root)
    var execer = _Exec()
    var got = run_install_binary_over(_line("--release", "/pkg/current"), machine, Optional[String](), execer)
    assert_equal(got.code, 0)
    assert_equal(_read(String(root, "/usr/local/libexec/tierstore/tierstore")), "new")


def test_install_binary_without_a_release_takes_the_one_that_runs_the_form() raises:
    """With no `--release` the release is the one given as the directory of the
    binary that runs the form. Catches: a form that needs a flag the unit does
    not give."""
    var root = scratch_root("install_own")
    _ = make_release(root, "/pkg/0.5.0", "own")
    var machine = scratch_machine(root)
    var execer = _Exec()
    var got = run_install_binary_over(_line(), machine, Optional[String](String("/pkg/0.5.0")), execer)
    assert_equal(got.code, 0)
    assert_equal(_read(String(root, "/usr/local/libexec/tierstore/tierstore")), "own")


def test_install_binary_of_a_release_of_a_native_package_puts_nothing() raises:
    """A release with nothing at `bin/tierstore` has no binary to put: exit 0
    and no copy. Catches: a package release failing the unit's start."""
    var root = scratch_root("install_native")
    _ = make_release(root, "/pkg/0.4.0", "x", True)
    var machine = scratch_machine(root)
    var execer = _Exec()
    var got = run_install_binary_over(_line("--release", "/pkg/0.4.0"), machine, Optional[String](), execer)
    assert_equal(got.code, 0)
    assert_false(Bool(lstat(String(root, "/usr"))))


def test_install_binary_refuses_a_release_whose_binary_is_not_trusted() raises:
    """A `bin/tierstore` a group can write is refused: exit 1 with the port's
    words on standard error, and no copy. Catches: a binary that a service
    could have changed put where a root unit runs it."""
    var root = scratch_root("install_untrusted")
    var binary = make_release(root, "/pkg/0.4.0", "x")
    fchmodat(at_cwd(), binary, 0o775)
    var machine = scratch_machine(root)
    var execer = _Exec()
    var got = run_install_binary_over(_line("--release", "/pkg/0.4.0"), machine, Optional[String](), execer)
    assert_equal(got.code, 1)
    assert_equal(got.out, "")
    assert_equal(
        got.err,
        String(
            "tierstore update-hook install-binary: host: the binary of /pkg/0.4.0 cannot be put at ",
            "/usr/local/libexec/tierstore/tierstore: ",
            binary,
            " can be written by a group or others\n",
        ),
    )
    assert_false(Bool(lstat(String(root, "/usr/local/libexec/tierstore/tierstore"))))


def test_install_binary_run_as_executes_the_program_as_the_account() raises:
    """With `--run-as`, once the binary is in place the account is looked up in
    `etc/passwd` under the root and the program is executed with its user and
    primary group and every argument it was given; a program with no `/` is
    looked for on the fixed path. Catches: a job that runs as root, or with the
    arguments dropped."""
    var root = scratch_root("install_run_as")
    _ = make_release(root, "/pkg/0.4.0", "x")
    put_file(String(root, "/etc/passwd"), "_tierstore:x:991:992::/var/empty:/usr/bin/false\n")
    put_file(String(root, "/usr/bin/tierstore-serve"), "", 0o755)
    var machine = _root_machine(root)
    var execer = _Exec()
    var got = run_install_binary_over(
        _line("--release", "/pkg/0.4.0", "--run-as", "_tierstore", "--", "/opt/serve", "--config", "/etc/t.toml"),
        machine,
        Optional[String](),
        execer,
    )
    assert_equal(got.code, 1)
    assert_equal(got.err, "tierstore update-hook install-binary: /opt/serve cannot be executed: no such file or directory\n")
    assert_equal(execer.calls[0], "991:992 /opt/serve --config /etc/t.toml")
    assert_true(Bool(lstat(String(root, "/usr/local/libexec/tierstore/tierstore"))))
    var named = run_install_binary_over(
        _line("--release", "/pkg/0.4.0", "--run-as", "_tierstore", "--", "tierstore-serve"),
        machine,
        Optional[String](),
        execer,
    )
    assert_equal(named.code, 1)
    assert_equal(execer.calls[1], "991:992 /usr/bin/tierstore-serve")


def test_install_binary_run_as_needs_root_and_an_account_that_exists() raises:
    """`--run-as` from a process that is not root is refused before anything is
    put in place, saying which user it runs as; an account that is not in
    `etc/passwd` is refused after the binary is in place and no program runs.
    Catches: a program executed as the wrong user."""
    var root = scratch_root("install_run_as_refused")
    _ = make_release(root, "/pkg/0.4.0", "x")
    var plain = scratch_machine(root)
    var execer = _Exec()
    var line = _line("--release", "/pkg/0.4.0", "--run-as", "_tierstore", "--", "/opt/serve")
    var not_root = run_install_binary_over(line, plain, Optional[String](), execer)
    assert_equal(not_root.code, 1)
    assert_equal(
        not_root.err,
        "tierstore update-hook install-binary: --run-as needs a process that runs as root, and this one runs as user 1000\n",
    )
    assert_false(Bool(lstat(String(root, "/usr"))))
    put_file(String(root, "/etc/passwd"), "root:x:0:0::/root:/bin/sh\n")
    var machine = _root_machine(root)
    var missing = run_install_binary_over(line, machine, Optional[String](), execer)
    assert_equal(missing.code, 1)
    assert_equal(
        missing.err,
        String("tierstore update-hook install-binary: host: ", root, "/etc/passwd has no account _tierstore\n"),
    )
    assert_equal(len(execer.calls), 0)


def test_the_release_of_a_binary_is_the_directory_above_its_bin() raises:
    """`<release>/bin/tierstore` is of the release `<release>`; a path with no
    directory above its `bin` is refused with the Rust words. Catches: a copy
    made of the wrong release when the unit gives no `--release`."""
    assert_equal(release_of_binary("/pkg/0.4.0/bin/tierstore"), "/pkg/0.4.0")
    assert_equal(release_of_binary("/bin/tierstore"), "/")
    var raised = False
    try:
        _ = release_of_binary("tierstore")
    except e:
        raised = True
        assert_equal(
            String(e),
            "the release of this binary cannot be told (tierstore): it is not in the bin directory of a release",
        )
    assert_true(raised)


def test_install_binary_with_no_release_names_the_release_of_the_running_binary() raises:
    """With no `--release` and no release given, the release is the one above
    the `bin` of the running program (read from `/proc/self/exe`); over a
    scratch root that release is not there, so the form is refused with the
    Rust words and nothing is put in place or executed. Catches: a form that
    puts a binary in place with no release asked for."""
    var root = scratch_root("install_own_release")
    var machine = scratch_machine(root)
    var execer = _Exec()
    var got = run_install_binary_over(_line(), machine, Optional[String](), execer)
    assert_equal(got.code, 1)
    assert_equal(got.out, "")
    assert_true(got.err.startswith("tierstore update-hook install-binary: host: the release "))
    assert_true(got.err.endswith(" cannot be read: no such file or directory\n"))
    assert_false(Bool(lstat(String(root, "/usr"))))
    assert_equal(len(execer.calls), 0)


def test_the_system_exec_returns_the_words_of_why_it_did_not_execute() raises:
    """`SystemExec` given a program that is not there returns the words of the
    failure and never the `the program returned` that only an executed program
    that came back would give: for a process that is not root the drop of the
    groups is refused, for root the program is not found. The ids given are the
    process's own, so a root test process keeps its identity. Catches: a failed
    execution taken for a success, which would end the unit's start with the
    service not running."""
    var execer = SystemExec()
    var args = List[String]()
    args.append("--config")
    var why = execer.exec(Ids(geteuid(), geteuid()), "/nonexistent-tierstore-program", args)
    assert_true(why.byte_length() > 0)
    assert_false(why == "the program returned")


def main() raises:
    test_install_binary_takes_the_release_directory()
    test_install_binary_run_as_takes_the_program_and_all_it_is_given()
    test_install_binary_refuses_a_command_line_that_is_not_its_form()
    test_install_binary_is_selected_by_the_word_after_the_verb()
    test_a_refused_install_binary_line_exits_2_with_the_usage()
    test_an_install_binary_on_this_machine_whose_release_cannot_be_read_exits_1()
    test_install_binary_puts_the_binary_of_the_release_it_names_and_exits_0()
    test_install_binary_resolves_the_link_current_to_the_release_it_names()
    test_install_binary_without_a_release_takes_the_one_that_runs_the_form()
    test_install_binary_of_a_release_of_a_native_package_puts_nothing()
    test_install_binary_refuses_a_release_whose_binary_is_not_trusted()
    test_install_binary_run_as_executes_the_program_as_the_account()
    test_install_binary_run_as_needs_root_and_an_account_that_exists()
    test_the_release_of_a_binary_is_the_directory_above_its_bin()
    test_install_binary_with_no_release_names_the_release_of_the_running_binary()
    test_the_system_exec_returns_the_words_of_why_it_did_not_execute()
