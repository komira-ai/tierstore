# =============================================================================
# test_dispatch.mojo: which part of the program a command line reaches (the
# Rust release's crates/tierstore/src/server/cli.rs `main` and
# server/verbs/mod.rs `answer`): a verb in first place is answered first
# (`update-hook`, its `install-binary`, `config-hook`, `tree`, and the Rust
# release's other verbs, which this release refuses by name), then
# `--capabilities` and `--version`, then the run of a node file: a check with
# `--check-config`, and a start without it, which the serving node runs.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_config import HostFacts
from tierstore_hook.install_binary import INSTALL_BINARY_USAGE
from tierstore_node.testing import scratch
from tierstore_cli import Command, Release, Run, run_with, tierstore_main, verbs_not_here


def _no_host() -> HostFacts:
    return HostFacts(euid=0, memory_bytes=0)


def _argv(*words: String) -> List[String]:
    var argv = List[String]()
    argv.append("tierstore")
    for word in words:
        argv.append(word)
    return argv^


def _run(argv: List[String]) -> Run:
    return run_with(argv, Release("1.2.3", "0123456789ab"), _no_host)


def _assert_run(run: Run, code: Int, stdout: String, stderr: String) raises:
    assert_equal(run.err, stderr)
    assert_equal(run.out, stdout)
    assert_equal(run.code, code)


def _refusal(argv: List[String]) -> String:
    """What the program writes to standard error for `argv`, or `accepted`."""
    try:
        _ = Command.parse(argv)
    except e:
        return String(e)
    return "accepted"


def _kind(argv: List[String]) raises -> Int:
    return Command.parse(argv).kind


def test_a_run_without_a_file_is_refused_as_the_rust_release_refuses_it() raises:
    """No argument, `--check-config` alone, a flag with no value and an
    argument no run takes exit 2 with nothing on standard output and the Rust
    release's words. Catches: a binary that starts with no file, or reads a
    typo as a default."""
    _assert_run(
        _run(_argv()),
        2,
        "",
        "tierstore: --config is needed: the settings are in a file (docs/configuration.md), and tierstore takes no flag for them\n",
    )
    _assert_run(
        _run(_argv("--check-config")),
        2,
        "",
        "tierstore: --check-config checks the file that --config names; give --config\n",
    )
    _assert_run(_run(_argv("--config")), 2, "", "tierstore: --config needs a value\n")
    _assert_run(_run(_argv("--no-such-flag")), 2, "", 'tierstore: unexpected argument "--no-such-flag"\n')
    _assert_run(
        _run(_argv("--drain-lb-wait", "soon", "--config", "/n.toml")),
        2,
        "",
        'tierstore: --drain-lb-wait: "soon" is not a duration; use a number and ms, s, m or h, as in 15m\n',
    )


def test_a_start_reads_its_node_file_and_refuses_one_that_is_not_there() raises:
    """`--config <file>` without `--check-config`, the start of a unit, is
    read as a start and reaches the serving node, which reads the file first
    and refuses one that is not there with exit 2 (its words go to the
    process's own standard error, as a start writes as it runs). Catches: a
    start refused before it reads its file, as the release before this one
    refused every start, or one that exits 0 with nothing served, which a
    service manager takes for a clean stop."""
    var argv = _argv("--config", "/no/such/node.toml")
    assert_equal(_kind(argv), Command.SERVE)
    _assert_run(_run(argv), 2, "", "")


def test_a_check_reads_the_file_on_the_host_it_is_given() raises:
    """`--config <file> --check-config` is a check: it reads the file with
    the host the program is given, and refuses a file that is not there with
    its path. Catches: a check that reads no file, or reads it as some other
    host."""
    var argv = _argv("--config", "/no/such/node.toml", "--check-config")
    assert_equal(_kind(argv), Command.CHECK)
    var run = _run(argv)
    assert_equal(run.code, 2)
    assert_equal(run.out, "")
    assert_true(run.err.startswith("tierstore: "), run.err)
    assert_true("/no/such/node.toml" in run.err, run.err)


def test_the_hooks_are_answered_by_the_hook_package() raises:
    """`update-hook` and `config-hook` reach the hook: a command line it
    refuses exits 1 with its JSON last line and its words on standard error;
    `update-hook install-binary` is the install form, refused by its own
    usage (its run on this machine's files is tierstore_hook's to test, in a
    scratch root). Catches: a hook verb read as the binary's flags, which
    hostkeeper would see as exit 2 with no last line."""
    var update = _run(_argv("update-hook"))
    assert_equal(update.code, 1)
    assert_equal(update.err, "tierstore update-hook: no step given\n")
    assert_true(update.out.startswith("{") and update.out.endswith("}\n"), update.out)
    var config = _run(_argv("config-hook", "verify"))
    assert_equal(config.code, 1)
    assert_equal(config.err, "tierstore config-hook: --params <file> is required\n")
    assert_equal(_kind(_argv("update-hook", "install-binary")), Command.INSTALL_BINARY)
    assert_equal(_kind(_argv("update-hook", "verify")), Command.UPDATE_HOOK)
    assert_equal(_kind(_argv("config-hook")), Command.CONFIG_HOOK)
    _assert_run(
        _run(_argv("update-hook", "install-binary", "--bogus")),
        2,
        "",
        String('tierstore update-hook install-binary: unexpected argument "--bogus"\n', INSTALL_BINARY_USAGE, "\n"),
    )


def test_install_binary_runs_on_this_machine_and_names_a_release_that_is_not_there() raises:
    """`update-hook install-binary --release <dir>` with a well-formed line
    is run on this machine's ports: a release directory that is not there is
    refused, exit 1, naming it, before anything is put in place. Catches: an
    install form that is parsed but never run, or one that exits 0 for a
    release it cannot read."""
    var release = String(scratch("dispatch-release"), "/no-such-release")
    var run = _run(_argv("update-hook", "install-binary", "--release", release))
    assert_equal(run.out, "")
    assert_equal(
        run.err,
        String(
            "tierstore update-hook install-binary: host: the release ", release,
            " cannot be read: no such file or directory\n",
        ),
    )
    assert_equal(run.code, 1)


def test_the_tree_verb_is_answered_by_the_tree_package() raises:
    """`tree` reaches `tierstore tree`, which refuses a `put` with no folder
    with exit 2 (its words go to the process's own standard error). Catches:
    `tree put` read as the binary's flags."""
    assert_equal(_kind(_argv("tree", "put")), Command.TREE)
    var run = _run(_argv("tree", "put"))
    assert_equal(run.code, 2)
    assert_equal(run.out, "")


def test_the_rust_releases_other_verbs_are_refused_by_name() raises:
    """Every verb of the Rust release this release does not have exits 2 with
    nothing on standard output and the verb named, whatever follows it.
    Catches: `cache-volume --config <file>` read as a check of the file, which
    exits 0 and leaves the cache volume unmade."""
    var verbs = verbs_not_here()
    for verb in verbs:
        var argv = _argv(verb, "--config", "/etc/tierstore/config.toml")
        assert_equal(_kind(argv), Command.NOT_HERE, verb)
        _assert_run(_run(argv), 2, "", String("tierstore: ", verb, " is not in this release of the Mojo tierstore\n"))
    var names = String()
    for verb in verbs:
        names += String(verb, " ")
    assert_equal(
        names,
        "attachments cache-volume command-helper entries format-epoch fs gc mount outbox stub-backfill unmount ",
    )


def test_a_command_line_the_program_refuses_is_named_by_the_parse() raises:
    """`Command.parse` raises the whole of what the program writes to standard
    error for a line it refuses, and the run writes exactly that. Catches: a
    parse and a run that disagree on the words of a refusal."""
    assert_equal(_refusal(_argv("--capabilities", "--version")), "tierstore: --capabilities takes no other flag, got --version\n")


def test_the_program_writes_the_run_and_returns_its_status() raises:
    """`tierstore_main` runs the command line on this process and returns the
    status: 0 for `--capabilities`, 2 for no argument, 2 for a `tree put`
    with no folder. Catches: a program whose exit status is not the run's."""
    assert_equal(tierstore_main(_argv("--capabilities"), Release("1.2.3", "0123456789ab"), _no_host), 0)
    assert_equal(tierstore_main(_argv("--version"), Release("1.2.3", "0123456789ab"), _no_host), 0)
    assert_equal(tierstore_main(_argv(), Release("1.2.3", "0123456789ab"), _no_host), 2)
    assert_equal(tierstore_main(_argv("tree", "put"), Release("1.2.3", "0123456789ab"), _no_host), 2)


def main() raises:
    test_a_run_without_a_file_is_refused_as_the_rust_release_refuses_it()
    test_a_start_reads_its_node_file_and_refuses_one_that_is_not_there()
    test_a_check_reads_the_file_on_the_host_it_is_given()
    test_the_hooks_are_answered_by_the_hook_package()
    test_install_binary_runs_on_this_machine_and_names_a_release_that_is_not_there()
    test_the_tree_verb_is_answered_by_the_tree_package()
    test_the_rust_releases_other_verbs_are_refused_by_name()
    test_a_command_line_the_program_refuses_is_named_by_the_parse()
    test_the_program_writes_the_run_and_returns_its_status()
