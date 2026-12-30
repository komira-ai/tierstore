# =============================================================================
# test_version.mojo: `tierstore --version` (the Rust release's
# crates/tierstore/tests/s3_front/binary.rs, `--version` of
# the_flags_are_parsed_and_refused_as_the_usage_says). The answer is the
# program's name, a space, the version, `+` and the commit, the form the
# release checks of this repository read (`tierstore <version>+<commit>`).
# =============================================================================

from std.testing import assert_equal

from tierstore_config import HostFacts
from tierstore_cli import Release, Run, run_with, version_text


def _no_host() -> HostFacts:
    return HostFacts(euid=0, memory_bytes=0)


def _run(*words: String) -> Run:
    var argv = List[String]()
    argv.append("tierstore")
    for word in words:
        argv.append(word)
    return run_with(argv, Release("1.2.3", "0123456789ab"), _no_host)


def test_version_names_the_version_and_the_commit() raises:
    """`--version` exits 0 with `tierstore <version>+<commit>` and a newline
    on standard output and nothing on standard error, the build's version
    and commit as the program was given them. Catches: a version without the
    commit, which the release checks refuse, or one written to standard
    error, which they do not read."""
    assert_equal(version_text("1.2.3", "0123456789ab"), "tierstore 1.2.3+0123456789ab\n")
    assert_equal(version_text("0.0.0", "unknown"), "tierstore 0.0.0+unknown\n")
    var run = _run("--version")
    assert_equal(run.out, "tierstore 1.2.3+0123456789ab\n")
    assert_equal(run.err, "")
    assert_equal(run.code, 0)


def test_version_beside_the_run_flags_is_answered() raises:
    """`--version` with flags the run takes is answered, wherever it stands,
    and nothing is read or checked. Catches: a unit's command line with
    `--version` added that starts a check instead of answering."""
    var after = _run("--config", "/n.toml", "--version")
    assert_equal(after.out, "tierstore 1.2.3+0123456789ab\n")
    assert_equal(after.code, 0)
    var before = _run("--version", "--check-config", "--config=/n.toml")
    assert_equal(before.out, "tierstore 1.2.3+0123456789ab\n")
    assert_equal(before.code, 0)


def test_version_is_answered_in_the_order_the_rust_release_reads() raises:
    """An argument no run takes before `--version` exits 2 naming it, with no
    version printed; after `--version` it is not read, and the version is
    answered, as the Rust release's parser answers them. Catches: a release
    check that runs `--version` with an extra word and gets another answer
    from each release."""
    var run = _run("--bogus", "--version")
    assert_equal(run.out, "")
    assert_equal(run.err, 'tierstore: unexpected argument "--bogus"\n')
    assert_equal(run.code, 2)
    var after = _run("--version", "--bogus")
    assert_equal(after.out, "tierstore 1.2.3+0123456789ab\n")
    assert_equal(after.err, "")
    assert_equal(after.code, 0)


def main() raises:
    test_version_names_the_version_and_the_commit()
    test_version_beside_the_run_flags_is_answered()
    test_version_is_answered_in_the_order_the_rust_release_reads()
