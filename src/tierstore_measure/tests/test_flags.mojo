# =============================================================================
# test_flags.mojo: the command line of the shared-host measurement
# (tierstore_measure/flags.mojo): its defaults, every flag, and each kind of
# bad command line refused by name.
# =============================================================================

from std.testing import assert_equal

from tierstore_measure import MeasureFlags, parse_flags


def _args(*words: String) -> List[String]:
    var out = List[String]()
    for word in words:
        out.append(String(word))
    return out^


def _refusal(args: List[String]) -> String:
    try:
        _ = parse_flags(args)
        return String("taken")
    except e:
        return String(e)


def test_only_the_folders_are_required_and_the_rest_default() raises:
    """`--out` and `--scratch` alone give the defaults of the module header.
    Catches: a default that differs from the documented one, so a run by
    the plan is not the run the plan describes."""
    var flags = parse_flags(_args("--out", "o", "--scratch", "s"))
    assert_equal(flags.out, "o")
    assert_equal(flags.scratch, "s")
    assert_equal(flags.reads, 2000)
    assert_equal(flags.warmup, 200)
    assert_equal(flags.clients, 4)
    assert_equal(flags.tree_readers, 4)
    assert_equal(flags.reserve, 2)
    assert_equal(flags.spinners_per_cpu, 1)
    assert_equal(flags.nice, 10)


def test_every_flag_is_read() raises:
    """Each flag sets its own field, in any order.
    Catches: a flag read into another one's field."""
    var flags = parse_flags(
        _args(
            "--nice", "19", "--spinners-per-cpu", "3", "--reserve", "4", "--tree-readers", "6", "--clients", "7",
            "--warmup", "0", "--reads", "9", "--scratch", "s", "--out", "o",
        )
    )
    assert_equal(flags.nice, 19)
    assert_equal(flags.spinners_per_cpu, 3)
    assert_equal(flags.reserve, 4)
    assert_equal(flags.tree_readers, 6)
    assert_equal(flags.clients, 7)
    assert_equal(flags.warmup, 0)
    assert_equal(flags.reads, 9)
    assert_equal(flags.scratch, "s")
    assert_equal(flags.out, "o")


def test_a_bad_command_line_is_refused_by_name() raises:
    """An unknown flag, a flag with no value, a value that is not a whole
    number or is out of range, and a missing `--out` or `--scratch` are each
    refused, naming the flag.
    Catches: a typo in a flag run with its default in place, which measures
    something its caller did not ask for, or a window of READs larger than
    the fake kernel's socket pair queues, which would wait on itself."""
    assert_equal(_refusal(_args("--out", "o", "--scratch", "s", "--read", "5")), "shared-host: unknown flag `--read`")
    assert_equal(_refusal(_args("--out", "o", "--scratch")), "shared-host: `--scratch` needs a value")
    assert_equal(
        _refusal(_args("--out", "o", "--scratch", "s", "--reads", "many")),
        "shared-host: `--reads` takes a whole number, not `many`",
    )
    assert_equal(
        _refusal(_args("--out", "o", "--scratch", "s", "--nice", "20")),
        "shared-host: `--nice` is 20; it must be 1 to 19",
    )
    assert_equal(
        _refusal(_args("--out", "o", "--scratch", "s", "--nice", "0")),
        "shared-host: `--nice` is 0; it must be 1 to 19",
    )
    assert_equal(
        _refusal(_args("--out", "o", "--scratch", "s", "--reads", "0")),
        "shared-host: `--reads` is 0; it must be 1 to 1073741824",
    )
    assert_equal(
        _refusal(_args("--out", "o", "--scratch", "s", "--clients", "9")),
        "shared-host: `--clients` is 9; it must be 1 to 8",
    )
    assert_equal(_refusal(_args("--scratch", "s")), "shared-host: `--out` is required")
    assert_equal(_refusal(_args("--out", "o")), "shared-host: `--scratch` is required")
    assert_equal(_refusal(List[String]()), "shared-host: `--out` is required")


def main() raises:
    test_only_the_folders_are_required_and_the_rest_default()
    test_every_flag_is_read()
    test_a_bad_command_line_is_refused_by_name()
