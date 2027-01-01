# =============================================================================
# test_help.mojo: `tierstore --help` and `-h` (the Rust release's clap help
# of `crates/tierstore/src/server/cli.rs`, `Args`), held to the build's
# command reference of the Rust binary: the section `## tierstore` of the
# page `//crates/tierstore:docs_cli` writes from the `--help` the Rust
# `tierstore` built from this commit prints (docs.toml's `[api] cli`).
# =============================================================================

from std.pathlib import Path
from std.testing import assert_equal, assert_true

from tierstore_config import HostFacts
from tierstore_cli import Release, Run, help_text, run_with, tierstore_main

comptime REFERENCE = "reference/cli.md"
"""The command reference of the Rust binary, as the build wrote it."""


def _no_host() -> HostFacts:
    return HostFacts(euid=0, memory_bytes=0)


def _run(*words: String) -> Run:
    var argv = List[String]()
    argv.append("tierstore")
    for word in words:
        argv.append(word)
    return run_with(argv, Release("1.2.3", "0123456789ab"), _no_host)


def _section(text: String, title: String) raises -> String:
    """The text block of the section `## <title>` of the command reference."""
    var heading = String("\n## ", title, "\n\n```text\n")
    var at = text.find(heading).or_else(-1)
    assert_true(at >= 0, String("the command reference has no section ", title))
    var start = at + heading.byte_length()
    var end = text.find("```\n", start).or_else(-1)
    assert_true(end > start, String("the section ", title, " is not closed"))
    return String(text[byte=start:end])


def test_the_help_is_the_rust_binarys_page_of_the_command_reference() raises:
    """`help_text` is the section `## tierstore` of the Rust binary's command
    reference byte for byte, and `--help` and `-h` print it on standard
    output, nothing on standard error, exit 0. Catches: a help that drifts
    from the Rust release's, or one on standard error or with status 2."""
    var page = _section(Path(REFERENCE).read_text(), "tierstore")
    assert_equal(help_text(), page)
    for flag in [String("--help"), String("-h")]:
        var got = _run(flag)
        assert_equal(got.code, 0)
        assert_equal(got.out, page)
        assert_equal(got.err, "")


def test_the_help_answers_after_arguments_a_run_takes_and_reads_none_after_it() raises:
    """As the Rust release's parser reads a line: the help answers once the
    arguments before it are ones a run takes (`--config <file>`,
    `--check-config`), reads none after it (an unknown one there is not
    refused), and whichever of the help and the version (`--version`, `-V`)
    comes first answers. Catches: a help refused for a file it does not
    read, or one that reads the arguments after it."""
    var help = help_text()
    var lines = List[List[String]]()
    lines.append([String("--config"), String("none.toml"), String("--help")])
    lines.append([String("--config"), String("none.toml"), String("--check-config"), String("-h")])
    lines.append([String("--help"), String("--bogus")])
    lines.append([String("-h"), String("--version")])
    for line in lines:
        var argv = List[String]()
        argv.append("tierstore")
        for word in line:
            argv.append(word)
        var got = run_with(argv, Release("1.2.3", "0123456789ab"), _no_host)
        assert_equal(got.code, 0)
        assert_equal(got.out, help)
        assert_equal(got.err, "")
    for line in [[String("--version"), String("--help")], [String("-V"), String("--bogus")]]:
        var argv = List[String]()
        argv.append("tierstore")
        for word in line:
            argv.append(word)
        var version = run_with(argv, Release("1.2.3", "0123456789ab"), _no_host)
        assert_equal(version.code, 0)
        assert_equal(version.out, "tierstore 1.2.3+0123456789ab\n")
        assert_equal(version.err, "")


def test_an_argument_a_run_does_not_take_before_the_help_is_refused() raises:
    """`--bogus --help`, and `--config --help` and `--config -h` (a file flag
    with no file, as the help flag is no value of it), are refused, exit 2, with nothing on
    standard output, as the Rust release's parser refuses them. Catches: a
    help that hides a wrong line before it."""
    var got = _run("--bogus", "--help")
    assert_equal(got.code, 2)
    assert_equal(got.out, "")
    assert_true(got.err.startswith("tierstore: "), got.err)
    assert_true("--bogus" in got.err, got.err)
    for flag in [String("--help"), String("-h")]:
        var no_file = _run("--config", flag)
        assert_equal(no_file.code, 2)
        assert_equal(no_file.out, "")
        assert_true("--config" in no_file.err, no_file.err)


def test_the_program_answers_the_help_with_status_0() raises:
    """`tierstore_main`, which writes the streams of this process, answers
    `--help` with status 0. Catches: a help the program's own run exits 2
    for."""
    var argv = List[String]()
    argv.append("tierstore")
    argv.append("--help")
    assert_equal(tierstore_main(argv, Release("1.2.3", "0123456789ab"), _no_host), 0)


def main() raises:
    test_the_help_is_the_rust_binarys_page_of_the_command_reference()
    test_the_help_answers_after_arguments_a_run_takes_and_reads_none_after_it()
    test_an_argument_a_run_does_not_take_before_the_help_is_refused()
    test_the_program_answers_the_help_with_status_0()
