# =============================================================================
# test_gc_legacy_reference.mojo: the reference page of `tierstore gc` and of
# `tierstore gc legacy`.
#
# The command reference of the site is written by the build from `tierstore
# <words> --help`. Its sections of the commands the Mojo packages answer are
# checked in at crates/tierstore/tests/command_reference.md, which BUCK's
# `test_data` stages at that path; the fenced `text` block of a section is
# exactly what `--help` prints to stdout, with one trailing newline. The Rust
# release holds its help to the same file (verbs/reference_tests.rs).
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache.gc_legacy import GcLines, LoweredNicer, gc_main_with

comptime REFERENCE = "crates/tierstore/tests/command_reference.md"


def _section(title: String) raises -> List[String]:
    """The lines of the `text` block of the section `## <title>` of the
    reference."""
    var text = String()
    with open(REFERENCE, "r") as file:
        text = file.read()
    var lines = List[String]()
    var state = 0  # 0 looking for the title, 1 for the fence, 2 inside
    for line in text.split("\n"):
        if state == 0:
            if line == String("## ", title):
                state = 1
        elif state == 1:
            if line == "```text":
                state = 2
        else:
            if line == "```":
                return lines^
            lines.append(String(line))
    raise Error(String("no section `", title, "` with a text block in ", REFERENCE))


def _help(words: String) raises -> List[String]:
    var argv = List[String]()
    argv.append("tierstore")
    for word in words.split(" "):
        argv.append(String(word))
    var lines = GcLines()
    assert_equal(gc_main_with(argv, lines.copy(), LoweredNicer()), 0)
    assert_equal(len(lines.err_lines()), 0)
    return lines.out_lines()


def _joined(lines: List[String]) -> String:
    var text = String()
    for i in range(len(lines)):
        text += String(lines[i], "\n")
    return text^


def test_the_help_of_gc_is_its_section_of_the_reference() raises:
    """`tierstore gc --help` prints, byte for byte, the block of `## tierstore
    gc` of the command reference. Catches a help that drifts from the page the
    site publishes."""
    var section = _section("tierstore gc")
    assert_true(len(section) > 0)
    assert_equal(_joined(_help("gc --help")), _joined(section))


def test_the_help_of_gc_legacy_is_its_section_of_the_reference() raises:
    """`tierstore gc legacy --help` prints, byte for byte, the block of `##
    tierstore gc legacy` of the command reference. Catches a help that drifts
    from the page the site publishes."""
    var section = _section("tierstore gc legacy")
    assert_true(len(section) > 0)
    assert_equal(_joined(_help("gc legacy --help")), _joined(section))


def test_the_sections_are_found_by_their_whole_title() raises:
    """The section of `tierstore gc` is not the one of `tierstore gc legacy`,
    whose title it begins. Catches a reading of the reference that takes the
    first title with the same start."""
    assert_true(_joined(_section("tierstore gc")) != _joined(_section("tierstore gc legacy")))


def main() raises:
    test_the_help_of_gc_is_its_section_of_the_reference()
    test_the_help_of_gc_legacy_is_its_section_of_the_reference()
    test_the_sections_are_found_by_their_whole_title()
    print("test_gc_legacy_reference: PASS")
