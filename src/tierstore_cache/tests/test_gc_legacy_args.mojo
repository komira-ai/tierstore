# =============================================================================
# test_gc_legacy_args.mojo: the arguments of `tierstore gc` and `tierstore gc
# legacy`, as clap parses them in the Rust release (port of
# the_arguments_of_the_verb_are_parsed, crates/tierstore/src/server/verbs/
# gc_legacy_tests.rs), with the texts of clap's usage errors.
#
# The Rust test's last step, that the verb is answered by name before the flags
# of a start, belongs to the dispatcher of the `tierstore` program, which this
# package does not have.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.gc_legacy import GcLines, LoweredNicer, gc_main_with
from tierstore_cache.gc_legacy_args import (
    SHOW_GC_HELP,
    SHOW_LEGACY_HELP,
    SHOW_RUN,
    help_gc,
    help_legacy,
    parse_gc,
)


def _argv(words: String) -> List[String]:
    """`tierstore` and the words of `words`, split at spaces."""
    var argv = List[String]()
    argv.append("tierstore")
    for word in words.split(" "):
        if word.byte_length() > 0:
            argv.append(String(word))
    return argv^


struct Said(Movable):
    var code: Int
    var out: List[String]
    var err: List[String]

    def __init__(out self, code: Int, var out_lines: List[String], var err_lines: List[String]):
        self.code = code
        self.out = out_lines^
        self.err = err_lines^


def _say(words: String) -> Said:
    var lines = GcLines()
    var code = gc_main_with(_argv(words), lines.copy(), LoweredNicer())
    return Said(code, lines.out_lines(), lines.err_lines())


def _joined(lines: List[String]) -> String:
    var text = String()
    for i in range(len(lines)):
        text += String(lines[i], "\n")
    return text^


def _usage_error(message: String, usage: String) -> String:
    return String(message, "\n\n", usage, "\n\nFor more information, try '--help'.\n")


def test_help_is_a_success_and_names_the_subcommand_and_its_flags() raises:
    """`gc --help` and `gc legacy --help` are status 0 on stdout, nothing on
    stderr; the first names `legacy`, the second `--config` and `--apply`;
    `-h` and the `help` subcommand say the same. Catches a help that goes to
    stderr or fails."""
    var gc = _say("gc --help")
    assert_equal(gc.code, 0)
    assert_true("legacy" in _joined(gc.out), _joined(gc.out))
    assert_equal(len(gc.err), 0)
    var legacy = _say("gc legacy --help")
    assert_equal(legacy.code, 0)
    assert_true("--config" in _joined(legacy.out), _joined(legacy.out))
    assert_true("--apply" in _joined(legacy.out), _joined(legacy.out))
    assert_equal(len(legacy.err), 0)
    assert_equal(_joined(_say("gc -h").out), _joined(gc.out))
    assert_equal(_joined(_say("gc help").out), _joined(gc.out))
    assert_equal(_joined(_say("gc help legacy").out), _joined(legacy.out))
    assert_equal(_joined(_say("gc legacy -h").out), _joined(legacy.out))
    assert_equal(_joined(_say("gc legacy --config x --help").out), _joined(legacy.out))


def test_a_missing_subcommand_is_status_2_with_the_help_on_stderr() raises:
    """`gc` alone is status 2, stdout empty, and the page of `gc` on stderr,
    as clap does for a required subcommand. Catches a bare `gc` that does
    nothing and succeeds."""
    var got = _say("gc")
    assert_equal(got.code, 2)
    assert_equal(len(got.out), 0)
    assert_equal(_joined(got.err), _joined(help_gc()))


def test_a_missing_config_is_status_2_naming_the_flag() raises:
    """`gc legacy` and `gc legacy --apply` are status 2 and say, in clap's
    words, that `--config <CONFIG>` was not given, with the usage of the
    required arguments. Catches a run without a node file."""
    for words in ["gc legacy", "gc legacy --apply"]:
        var got = _say(String(words))
        assert_equal(got.code, 2)
        assert_equal(len(got.out), 0)
        assert_equal(
            _joined(got.err),
            _usage_error(
                "error: the following required arguments were not provided:\n  --config <CONFIG>",
                "Usage: tierstore gc legacy --config <CONFIG>",
            ),
        )


def test_the_usage_errors_of_clap_are_given_in_its_words() raises:
    """An unknown subcommand, an unexpected flag or word, a missing or
    repeated value, and a value for `--apply` are status 2 on stderr in clap's
    words, under the usage of the command that failed. Catches a usage error
    worded another way, or a status other than 2."""
    var gc_usage = "Usage: tierstore gc <COMMAND>"
    var legacy_usage = "Usage: tierstore gc legacy [OPTIONS] --config <CONFIG>"
    var got = _say("gc nope")
    assert_equal(got.code, 2)
    assert_equal(_joined(got.err), _usage_error("error: unrecognized subcommand 'nope'", gc_usage))
    assert_equal(_joined(_say("gc help nope").err), _usage_error("error: unrecognized subcommand 'nope'", gc_usage))
    assert_equal(
        _joined(_say("gc --apply").err),
        _usage_error("error: unexpected argument '--apply' found\n\n  tip: to pass '--apply' as a value, use '-- --apply'", gc_usage),
    )
    assert_equal(
        _joined(_say("gc legacy --config x extra").err),
        _usage_error("error: unexpected argument 'extra' found", legacy_usage),
    )
    assert_equal(
        _joined(_say("gc legacy --config x --bogus").err),
        _usage_error(
            "error: unexpected argument '--bogus' found\n\n  tip: to pass '--bogus' as a value, use '-- --bogus'",
            legacy_usage,
        ),
    )
    assert_equal(
        _joined(_say("gc legacy --config").err),
        _usage_error("error: a value is required for '--config <CONFIG>' but none was supplied", legacy_usage),
    )
    assert_equal(
        _joined(_say("gc legacy --config --apply").err),
        _usage_error("error: a value is required for '--config <CONFIG>' but none was supplied", legacy_usage),
    )
    assert_equal(
        _joined(_say("gc legacy --config a --config b").err),
        _usage_error("error: the argument '--config <CONFIG>' cannot be used multiple times", legacy_usage),
    )
    assert_equal(
        _joined(_say("gc legacy --config a --apply --apply").err),
        _usage_error("error: the argument '--apply' cannot be used multiple times", legacy_usage),
    )
    assert_equal(
        _joined(_say("gc legacy --config a --apply=yes").err),
        _usage_error("error: unexpected value 'yes' for '--apply' found; no more were expected", legacy_usage),
    )
    assert_equal(_say("gc legacy --config a --apply=yes").code, 2)


def test_the_flags_of_legacy_are_read_in_either_order_and_form() raises:
    """`--config <file>`, `--config=<file>` and `--apply` come in any order
    and mean the same; `--apply` is off when it is not given. Catches a flag
    that is read only in one position."""
    var usage = String()
    var a = parse_gc(_argv("gc legacy --config x --apply"), usage)
    assert_equal(a.show, SHOW_RUN)
    assert_equal(a.config, "x")
    assert_true(a.apply)
    var b = parse_gc(_argv("gc legacy --apply --config=y"), usage)
    assert_equal(b.config, "y")
    assert_true(b.apply)
    var c = parse_gc(_argv("gc legacy --config z"), usage)
    assert_equal(c.config, "z")
    assert_true(not c.apply)
    assert_equal(parse_gc(_argv("gc --help"), usage).show, SHOW_GC_HELP)
    assert_equal(parse_gc(_argv("gc legacy --help"), usage).show, SHOW_LEGACY_HELP)
    assert_true(len(help_legacy()) > 0)


def main() raises:
    test_help_is_a_success_and_names_the_subcommand_and_its_flags()
    test_a_missing_subcommand_is_status_2_with_the_help_on_stderr()
    test_a_missing_config_is_status_2_naming_the_flag()
    test_the_usage_errors_of_clap_are_given_in_its_words()
    test_the_flags_of_legacy_are_read_in_either_order_and_form()
    print("test_gc_legacy_args: PASS")
