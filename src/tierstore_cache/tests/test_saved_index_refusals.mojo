# =============================================================================
# test_saved_index_refusals.mojo: the files `decode_saved_index` does not
# load, each by its exact message, and the lines it reads as serde reads them.
#
# The Rust release reads the file with serde (crates/tierstore/src/server/
# local_cache/saved_index.rs, `file_in` and `saved_of`). The cases port
# a_torn_or_changed_file_is_not_loaded,
# a_file_of_another_version_or_with_a_bad_line_is_not_loaded,
# a_later_release_may_add_lines_and_fields and the unreadable file of
# a_read_says_whether_there_is_a_file (saved_index_tests.rs), and add the
# reasons and boundaries those decide: each typing a serde struct refuses (a
# negative, fractional or string number, a missing required member, a member
# given twice), each check of an entry by extents (`ExtentMap::from_pairs`),
# the name of an object, the count of lines, and which line wins.
# =============================================================================

from std.os import getenv, makedirs
from std.testing import assert_equal, assert_true

from crypto import hex_lower_array_32, sha256
from tierstore_cache.saved_index import SavedIndex, decode_saved_index, read_saved_index
from tierstore_cache.sidecar import Origin

comptime HEADER = '{"format":"tierstore-cache-index","version":1}'
comptime P = "SavedIndexError: "


def _hex(first: String) -> String:
    """A 64-digit name that starts with `first`."""
    var out = first
    for _ in range(64 - first.byte_length()):
        out += "0"
    return out^


def _whole(hex: String, size: String = "1") -> String:
    return String('{"whole":{"hex":"', hex, '","size":', size, ',"tag":"t","modified":0}}')


def _ext_line(hex: String, size: String, pairs: String) -> String:
    return String(
        '{"extents":{"hex":"', hex, '","key":"k","size":', size, ',"tag":"t","modified":0,"extents":', pairs, "}}"
    )


def _sealed_count(lines: List[String], entries: Int) -> String:
    """`lines` each ended by a newline, and an end line that says `entries`
    entry lines and the SHA-256 of them."""
    var body = String()
    for i in range(len(lines)):
        body += lines[i]
        body += "\n"
    var sha = hex_lower_array_32(sha256(body.as_bytes()))
    return body + String('{"end":{"entries":', entries, ',"sha256":"', sha, '"}}\n')


def _file(lines: List[String]) -> String:
    """A file of `lines` (the header first) with a right end line."""
    return _sealed_count(lines, len(lines) - 1)


def _file_of(header: String, entry: String) -> String:
    var lines = List[String]()
    lines.append(header)
    lines.append(entry)
    return _file(lines)


def _refusal(text: String) -> String:
    try:
        _ = decode_saved_index(text.as_bytes())
    except e:
        return String(e)
    return String("read without a refusal")


def _read(text: String) raises -> SavedIndex:
    return decode_saved_index(text.as_bytes())


def _write(path: String, text: String) raises:
    with open(path, "w") as f:
        f.write(text)


def _scratch(name: String) raises -> String:
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    makedirs(dir, exist_ok=True)
    return dir^


def test_the_base_files_read() raises:
    """The files the cases below change read: one with no entries, and one
    with an object, so each refusal is the change's."""
    var empty = List[String]()
    empty.append(HEADER)
    var none = _read(_file(empty))
    assert_equal(len(none.wholes), 0)
    assert_equal(none.extents, 0)
    assert_true(not none.stage)
    var one = _read(_file_of(HEADER, _whole(_hex("aa"))))
    assert_equal(len(one.wholes), 1)
    assert_equal(one.wholes[0].hex, _hex("aa"))
    assert_equal(one.wholes[0].size, UInt64(1))
    assert_equal(one.wholes[0].tag, "t")
    assert_equal(one.wholes[0].modified, UInt64(0))
    assert_true(one.wholes[0].origin == Origin.OBJECT)
    assert_equal(one.wholes[0].seed, UInt64(0))


def test_a_file_cut_short_does_not_end_with_a_whole_line() raises:
    """A file with no final newline, an empty file, and a file cut in half are
    each refused for the missing newline: the text is not read further."""
    var text = _file_of(HEADER, _whole(_hex("aa")))
    var bytes = text.as_bytes()
    var cut = List[UInt8]()
    for i in range(len(bytes) - 1):
        cut.append(bytes[i])
    assert_equal(
        _refusal(String(unsafe_from_utf8=Span(cut))),
        String(P, "it does not end with a whole line"),
    )
    assert_equal(_refusal(""), String(P, "it does not end with a whole line"))
    var half = List[UInt8]()
    for i in range(len(bytes) // 2):
        half.append(bytes[i])
    var refusal = _refusal(String(unsafe_from_utf8=Span(half)))
    assert_true(refusal.startswith(P))


def test_a_last_line_that_does_not_read_is_refused() raises:
    """A last line that is not JSON, not an object, or has an end line of the
    wrong types, or an end line missing a member or giving one twice, does
    not read."""
    var reason = String(P, "its last line does not read")
    assert_equal(_refusal("\n"), reason)
    assert_equal(_refusal(HEADER + "\nnot json\n"), reason)
    assert_equal(_refusal("[]\n"), reason)
    assert_equal(_refusal('{"end":{"entries":"1","sha256":"x"}}\n'), reason)
    assert_equal(_refusal('{"end":{"entries":-1,"sha256":"x"}}\n'), reason)
    assert_equal(_refusal('{"end":{"entries":1.0,"sha256":"x"}}\n'), reason)
    assert_equal(_refusal('{"end":{"entries":1}}\n'), reason)
    assert_equal(_refusal('{"end":{"sha256":"x"}}\n'), reason)
    assert_equal(_refusal('{"end":{"entries":1,"entries":1,"sha256":"x"}}\n'), reason)
    assert_equal(_refusal('{"end":{"entries":1,"sha256":5}}\n'), reason)
    assert_equal(_refusal('{"end":[1,"x"]}\n'), reason)
    assert_equal(_refusal('{"end":{"entries":1,"sha256":"x"},"end":{"entries":1,"sha256":"x"}}\n'), reason)


def test_a_last_line_that_is_not_an_end_line_is_refused() raises:
    """A last line that reads and is no end line (an entry, an empty object, a
    `null` end, an unknown kind) is refused as not an end line."""
    var reason = String(P, "its last line is not an end line")
    assert_equal(_refusal(HEADER + "\n" + _whole(_hex("aa")) + "\n"), reason)
    assert_equal(_refusal("{}\n"), reason)
    assert_equal(_refusal('{"end":null}\n'), reason)
    assert_equal(_refusal('{"tombstone":{"hex":"x"}}\n'), reason)


def test_an_end_line_with_another_sha_is_refused() raises:
    """An end line whose SHA-256 is not that of the bytes before it, by a
    changed byte, or by upper-case digits of the right hash, is refused; the
    right hash reads."""
    var text = _file_of(HEADER, _whole(_hex("aa"), "3"))
    var changed = text.replace('"size":3', '"size":5')
    assert_equal(
        _refusal(changed),
        String(P, "its end line does not say the SHA-256 of what is before it"),
    )
    var lines = List[String]()
    lines.append(HEADER)
    var good = _file(lines)
    var body = HEADER + "\n"
    var sha = hex_lower_array_32(sha256(body.as_bytes()))
    assert_true(sha.upper() != sha)
    var upper = String(body, '{"end":{"entries":0,"sha256":"', sha.upper(), '"}}\n')
    assert_equal(
        _refusal(upper),
        String(P, "its end line does not say the SHA-256 of what is before it"),
    )
    assert_equal(len(_read(good).wholes), 0)


def test_a_first_line_that_does_not_read_is_refused() raises:
    """A first line that is not JSON, not an object, or whose `format`,
    `version` or `stage` has the wrong type, is missing a required member, or
    gives a member twice, is refused as not reading."""
    var reason = String(P, "its first line does not read")
    var cases = List[String]()
    cases.append("not json")
    cases.append("")
    cases.append("[]")
    cases.append('{"format":"tierstore-cache-index"}')
    cases.append('{"version":1}')
    cases.append('{"format":1,"version":1}')
    cases.append('{"format":"tierstore-cache-index","version":"1"}')
    cases.append('{"format":"tierstore-cache-index","version":1.0}')
    cases.append('{"format":"tierstore-cache-index","version":-1}')
    cases.append('{"format":"tierstore-cache-index","version":4294967296}')
    cases.append('{"format":"tierstore-cache-index","version":null}')
    cases.append('{"format":"tierstore-cache-index","format":"tierstore-cache-index","version":1}')
    cases.append('{"format":"tierstore-cache-index","version":1,"version":1}')
    cases.append('{"format":"tierstore-cache-index","version":1,"stage":[1,1,1]}')
    cases.append('{"format":"tierstore-cache-index","version":1,"stage":[1,1,1,1,1]}')
    cases.append('{"format":"tierstore-cache-index","version":1,"stage":[1,1,1.5,1]}')
    cases.append('{"format":"tierstore-cache-index","version":1,"stage":[-1,1,1,1]}')
    cases.append('{"format":"tierstore-cache-index","version":1,"stage":[1,1,1,"1"]}')
    cases.append('{"format":"tierstore-cache-index","version":1,"stage":{}}')
    cases.append('{"format":"tierstore-cache-index","version":1,"stage":[1,1,1,1],"stage":null}')
    for i in range(len(cases)):
        var lines = List[String]()
        lines.append(cases[i])
        assert_equal(_refusal(_file(lines)), reason)


def test_a_header_with_a_stage_reads_each_form() raises:
    """The stage is `null` or left out for none, four numbers for a stamp
    with negative seconds and nanoseconds allowed (an i64); an unknown header
    member, even twice, is ignored."""
    var none_a = _read(_file_of('{"format":"tierstore-cache-index","version":1,"stage":null}', _whole(_hex("aa"))))
    assert_true(not none_a.stage)
    var none_b = _read(_file_of(HEADER, _whole(_hex("aa"))))
    assert_true(not none_b.stage)
    var stamped = _read(
        _file_of(
            '{"format":"tierstore-cache-index","version":1,"stage":[18446744073709551615,2,-3,4]}',
            _whole(_hex("aa")),
        )
    )
    var stage = stamped.stage.value()
    assert_equal(stage.device, UInt64.MAX)
    assert_equal(stage.inode, UInt64(2))
    assert_equal(stage.seconds, Int64(-3))
    assert_equal(stage.nanos, Int64(4))
    var later = _read(_file_of('{"format":"tierstore-cache-index","version":1,"x":1,"x":2}', _whole(_hex("aa"))))
    assert_equal(len(later.wholes), 1)


def test_a_file_of_another_format_or_version_is_refused() raises:
    """A header of another version or format says what it is and what this
    release reads, word for word; the version is checked after the format
    reads, and a header with both wrong says the format and version it has."""
    var reads = "and this release reads tierstore-cache-index version 1"
    var v2 = List[String]()
    v2.append('{"format":"tierstore-cache-index","version":2}')
    assert_equal(_refusal(_file(v2)), String(P, "it is tierstore-cache-index version 2, ", reads))
    var v0 = List[String]()
    v0.append('{"format":"tierstore-cache-index","version":0}')
    assert_equal(_refusal(_file(v0)), String(P, "it is tierstore-cache-index version 0, ", reads))
    var max_version = List[String]()
    max_version.append('{"format":"tierstore-cache-index","version":4294967295}')
    assert_equal(_refusal(_file(max_version)), String(P, "it is tierstore-cache-index version 4294967295, ", reads))
    var other = List[String]()
    other.append('{"format":"other","version":1}')
    assert_equal(_refusal(_file(other)), String(P, "it is other version 1, ", reads))
    var both = List[String]()
    both.append('{"format":"","version":7}')
    assert_equal(_refusal(_file(both)), String(P, "it is  version 7, ", reads))


def test_a_line_that_does_not_read_is_refused() raises:
    """A line that is not JSON, is not an object, or whose `whole` or `extents`
    is of the wrong type, lacks a required member, gives a member twice, or
    has a number of the wrong form is refused as not reading, each by the
    same words."""
    var reason = String(P, "a line does not read")
    var hex = _hex("aa")
    var w = String('"hex":"', hex, '","size":1,"tag":"t","modified":0')
    var cases = List[String]()
    cases.append("{")
    cases.append("not json")
    cases.append("[]")
    cases.append('"whole"')
    cases.append('{"whole":[]}')
    cases.append('{"whole":5}')
    cases.append('{"whole":"x"}')
    cases.append(String('{"whole":{', w, '},"whole":{', w, "}}"))
    cases.append(String('{"whole":{"hex":"', hex, '","size":-1,"tag":"t","modified":0}}'))
    cases.append(String('{"whole":{"hex":"', hex, '","size":1.5,"tag":"t","modified":0}}'))
    cases.append(String('{"whole":{"hex":"', hex, '","size":1e2,"tag":"t","modified":0}}'))
    cases.append(String('{"whole":{"hex":"', hex, '","size":"1","tag":"t","modified":0}}'))
    cases.append(String('{"whole":{"hex":"', hex, '","size":18446744073709551616,"tag":"t","modified":0}}'))
    cases.append(String('{"whole":{"hex":"', hex, '","size":null,"tag":"t","modified":0}}'))
    cases.append(String('{"whole":{"size":1,"tag":"t","modified":0}}'))
    cases.append(String('{"whole":{"hex":"', hex, '","tag":"t","modified":0}}'))
    cases.append(String('{"whole":{"hex":"', hex, '","size":1,"modified":0}}'))
    cases.append(String('{"whole":{"hex":"', hex, '","size":1,"tag":"t"}}'))
    cases.append(String('{"whole":{"hex":5,"size":1,"tag":"t","modified":0}}'))
    cases.append(String('{"whole":{"hex":"', hex, '","size":1,"tag":5,"modified":0}}'))
    cases.append(String('{"whole":{"hex":"', hex, '","size":1,"tag":"t","modified":-1}}'))
    cases.append(String('{"whole":{', w, ',"size":2}}'))
    cases.append(String('{"whole":{', w, ',"seed":1,"seed":2}}'))
    cases.append(String('{"whole":{', w, ',"origin":"span","origin":"span"}}'))
    cases.append(String('{"whole":{', w, ',"origin":"Span"}}'))
    cases.append(String('{"whole":{', w, ',"origin":"weird"}}'))
    cases.append(String('{"whole":{', w, ',"origin":null}}'))
    cases.append(String('{"whole":{', w, ',"origin":1}}'))
    cases.append(String('{"whole":{', w, ',"seed":null}}'))
    cases.append(String('{"whole":{', w, ',"seed":-1}}'))
    cases.append(String('{"whole":{', w, ',"seed":"1"}}'))
    cases.append(String('{"whole":{', w, '},"end":{"entries":"x","sha256":"y"}}'))
    for i in range(len(cases)):
        assert_equal(_refusal(_file_of(HEADER, cases[i])), reason)


def test_a_line_with_an_extents_member_that_does_not_read_is_refused() raises:
    """The typing of an entry by extents is checked as serde checks it: a
    missing `key`, `size`, `tag`, `modified` or `extents`, an `extents` that
    is `null` or not an array, a pair that is not two unsigned numbers, a
    number of another form, and a member given twice, do not read."""
    var reason = String(P, "a line does not read")
    var hex = _hex("aa")
    var cases = List[String]()
    var f = String('"hex":"', hex, '"')
    cases.append(String('{"extents":{', f, ',"size":10,"tag":"t","modified":0,"extents":[]}}'))
    cases.append(String('{"extents":{', f, ',"key":"k","tag":"t","modified":0,"extents":[]}}'))
    cases.append(String('{"extents":{', f, ',"key":"k","size":10,"modified":0,"extents":[]}}'))
    cases.append(String('{"extents":{', f, ',"key":"k","size":10,"tag":"t","extents":[]}}'))
    cases.append(String('{"extents":{', f, ',"key":"k","size":10,"tag":"t","modified":0}}'))
    cases.append(_ext_line(hex, "10", "null"))
    cases.append(_ext_line(hex, "10", "{}"))
    cases.append(_ext_line(hex, "10", "[[0,1,2]]"))
    cases.append(_ext_line(hex, "10", "[[0]]"))
    cases.append(_ext_line(hex, "10", "[0,1]"))
    cases.append(_ext_line(hex, "10", "[[0,-1]]"))
    cases.append(_ext_line(hex, "10", "[[0,1.5]]"))
    cases.append(_ext_line(hex, "10", '[["0",1]]'))
    cases.append(_ext_line(hex, "-10", "[]"))
    cases.append(_ext_line(hex, "10", "[[0,1]],\"extents\":[[0,1]]"))
    cases.append(String('{"extents":{', f, ',"hex":"', hex, '","key":"k","size":10,"tag":"t","modified":0,"extents":[]}}'))
    cases.append('{"extents":[]}')
    cases.append('{"extents":5}')
    for i in range(len(cases)):
        assert_equal(_refusal(_file_of(HEADER, cases[i])), reason)


def test_the_name_of_an_object_must_be_64_lowercase_hex() raises:
    """A `whole` whose `hex` is not 64 digits of `0-9a-f` is refused naming
    what it was, quoted as Rust quotes a string: too short, too long,
    upper case, a non-hex letter, empty, and a name with a quote, a
    backslash, a newline, a return, a tab, a NUL, DEL or another control
    character (one hex digit and two)."""
    var bad = List[String]()
    var shown = List[String]()
    bad.append("abc")
    shown.append('"abc"')
    bad.append("")
    shown.append('""')
    bad.append(_hex("aa") + "0")
    shown.append(String('"', _hex("aa") + "0", '"'))
    var short = String("aa")
    for _ in range(61):
        short += "0"
    bad.append(short)
    shown.append(String('"', short, '"'))
    bad.append(_hex("AA"))
    shown.append(String('"', _hex("AA"), '"'))
    bad.append(_hex("ag"))
    shown.append(String('"', _hex("ag"), '"'))
    bad.append('a"b')
    shown.append('"a\\"b"')
    bad.append("a\\\\b")
    shown.append('"a\\\\b"')
    bad.append("a\\nb")
    shown.append('"a\\nb"')
    bad.append("a\\tb")
    shown.append('"a\\tb"')
    bad.append("a\\u0001b")
    shown.append('"a\\u{1}b"')
    bad.append("a\\rb")
    shown.append('"a\\rb"')
    bad.append("a\\u0000b")
    shown.append('"a\\0b"')
    bad.append("a\\u001fb")
    shown.append('"a\\u{1f}b"')
    bad.append("a\\u007fb")
    shown.append('"a\\u{7f}b"')
    for i in range(len(bad)):
        var raw = bad[i].replace('"', '\\"')
        var line = String('{"whole":{"hex":"', raw, '","size":1,"tag":"t","modified":0}}')
        assert_equal(
            _refusal(_file_of(HEADER, line)),
            String(P, shown[i], " is not the name of an object"),
        )
    # The names at the edge read: all digits, all `f`.
    var edge = List[String]()
    edge.append(_hex("0"))
    var f64 = String()
    for _ in range(64):
        f64 += "f"
    edge.append(f64)
    for i in range(len(edge)):
        var file = _read(_file_of(HEADER, _whole(edge[i])))
        assert_equal(file.wholes[0].hex, edge[i])


def test_an_extents_entry_that_does_not_read_is_refused() raises:
    """Each way an entry by extents does not read makes the file refused,
    naming the entry's `hex`: no ranges, a range of zero length, a range past
    the size, a range that overlaps the one before, one that touches it
    (adjacent), one that starts before it, a range whose end overflows, and a
    name that is not a digest."""
    var hex = _hex("aa")
    var reason = String(P, "the entry by extents \"", hex, "\" does not read")
    var cases = List[String]()
    cases.append(_ext_line(hex, "10", "[]"))
    cases.append(_ext_line(hex, "10", "[[0,0]]"))
    cases.append(_ext_line(hex, "10", "[[0,2],[5,0]]"))
    cases.append(_ext_line(hex, "10", "[[5,9]]"))
    cases.append(_ext_line(hex, "10", "[[0,11]]"))
    cases.append(_ext_line(hex, "10", "[[11,1]]"))
    cases.append(_ext_line(hex, "0", "[[0,1]]"))
    cases.append(_ext_line(hex, "10", "[[0,5],[4,2]]"))
    cases.append(_ext_line(hex, "10", "[[0,5],[5,2]]"))
    cases.append(_ext_line(hex, "10", "[[5,2],[0,1]]"))
    cases.append(_ext_line(hex, "10", "[[0,2],[0,2]]"))
    cases.append(_ext_line(hex, "18446744073709551615", "[[18446744073709551615,2]]"))
    cases.append(_ext_line(hex, "18446744073709551615", "[[2,18446744073709551615]]"))
    for i in range(len(cases)):
        assert_equal(_refusal(_file_of(HEADER, cases[i])), reason)
    assert_equal(
        _refusal(_file_of(HEADER, _ext_line("abc", "10", "[[0,1]]"))),
        String(P, 'the entry by extents "abc" does not read'),
    )
    var upper = _hex("AA")
    assert_equal(
        _refusal(_file_of(HEADER, _ext_line(upper, "10", "[[0,1]]"))),
        String(P, 'the entry by extents "', upper, '" does not read'),
    )


def test_an_extents_entry_that_reads_is_counted_and_not_kept() raises:
    """Entries by extents that read are counted: the boundary ones (a range
    that ends at the size, ranges with a gap of one byte, a size of the u64
    maximum with a range at its end) read, and none is among the objects."""
    var hex = _hex("aa")
    var lines = List[String]()
    lines.append(HEADER)
    lines.append(_ext_line(hex, "10", "[[0,10]]"))
    lines.append(_ext_line(_hex("bb"), "10", "[[0,5],[6,4]]"))
    lines.append(_ext_line(_hex("cc"), "18446744073709551615", "[[18446744073709551614,1]]"))
    lines.append(_whole(_hex("dd")))
    var file = _read(_file(lines))
    assert_equal(file.extents, 3)
    assert_equal(len(file.wholes), 1)
    assert_equal(file.wholes[0].hex, _hex("dd"))


def test_the_count_of_lines_is_checked() raises:
    """The end line's count must be the entry lines of the file, counting
    lines of an unknown kind and entries by extents: a count too high or too
    low is refused saying both, and a count of zero for a file with a line is
    too."""
    var one = _file_of(HEADER, _whole(_hex("aa")))
    assert_equal(
        _refusal(one.replace('"entries":1', '"entries":2')),
        String(P, "it has 1 entry lines and says 2"),
    )
    assert_equal(
        _refusal(one.replace('"entries":1', '"entries":0')),
        String(P, "it has 1 entry lines and says 0"),
    )
    var lines = List[String]()
    lines.append(HEADER)
    lines.append(_whole(_hex("aa")))
    lines.append('{"tombstone":{"hex":"x"}}')
    lines.append(_ext_line(_hex("bb"), "10", "[[0,1]]"))
    assert_equal(_sealed_count(lines, 3), _file(lines))
    assert_equal(
        _refusal(_sealed_count(lines, 2)),
        String(P, "it has 3 entry lines and says 2"),
    )
    assert_equal(
        _refusal(_sealed_count(lines, 4)),
        String(P, "it has 3 entry lines and says 4"),
    )
    var file = _read(_file(lines))
    assert_equal(len(file.wholes), 1)
    assert_equal(file.extents, 1)


def test_a_line_that_does_not_read_is_found_before_the_count() raises:
    """The lines are read in order and the count is checked after them: a bad
    line is the refusal when the count is also wrong, and the first bad line
    of two is the one named."""
    var lines = List[String]()
    lines.append(HEADER)
    lines.append(_whole("short"))
    lines.append("{")
    assert_equal(
        _refusal(_sealed_count(lines, 9)),
        String(P, '"short" is not the name of an object'),
    )
    var swapped = List[String]()
    swapped.append(HEADER)
    swapped.append("{")
    swapped.append(_whole("short"))
    assert_equal(_refusal(_sealed_count(swapped, 9)), String(P, "a line does not read"))


def test_a_blank_line_is_passed_over_and_not_counted() raises:
    """An empty line between entries is skipped without being read or
    counted, so the end line says the entry lines only."""
    var lines = List[String]()
    lines.append(HEADER)
    lines.append(_whole(_hex("aa")))
    lines.append("")
    lines.append(_whole(_hex("bb")))
    var file = _read(_sealed_count(lines, 2))
    assert_equal(len(file.wholes), 2)
    assert_equal(file.wholes[0].hex, _hex("aa"))
    assert_equal(file.wholes[1].hex, _hex("bb"))
    assert_equal(
        _refusal(_sealed_count(lines, 3)),
        String(P, "it has 2 entry lines and says 3"),
    )
    var spaced = List[String]()
    spaced.append(HEADER)
    spaced.append(" ")
    assert_equal(_refusal(_sealed_count(spaced, 1)), String(P, "a line does not read"))


def test_lines_and_fields_of_a_later_release_are_passed_over() raises:
    """A line of an unknown kind, an empty object, a `null` entry, a field the
    struct does not know (even twice) and a stray `end` in the middle are
    passed over, counted, and the objects around them read."""
    var hex = _hex("aa")
    var known = String('"hex":"', hex, '","size":3,"tag":"t","modified":2,"seed":4')
    var lines = List[String]()
    lines.append('{"format":"tierstore-cache-index","version":1,"written_by":"later","written_by":1}')
    lines.append('{"tombstone":{"hex":"x"}}')
    lines.append("{}")
    lines.append('{"whole":null}')
    lines.append('{"end":{"entries":0,"sha256":""}}')
    lines.append(String('{"whole":{', known, ',"more":true,"more":[1,2]}}'))
    lines.append(String('{"whole":{', known, '},"unknown":{"a":1},"unknown":2}'))
    var file = _read(_file(lines))
    assert_equal(len(file.wholes), 2)
    assert_equal(file.wholes[0].hex, hex)
    assert_equal(file.wholes[0].size, UInt64(3))
    assert_equal(file.wholes[0].tag, "t")
    assert_equal(file.wholes[0].modified, UInt64(2))
    assert_equal(file.wholes[0].seed, UInt64(4))
    assert_true(file.wholes[0].origin == Origin.OBJECT)
    assert_true(not file.stage)
    assert_equal(file.extents, 0)


def test_origin_span_and_a_missing_seed_read() raises:
    """`origin` `span` is the span origin, `object` the object origin, and a
    line without `origin` or `seed` is an object of seed 0."""
    var hex = _hex("aa")
    var base = String('"hex":"', hex, '","size":1,"tag":"t","modified":0')
    var lines = List[String]()
    lines.append(HEADER)
    lines.append(String('{"whole":{', base, ',"origin":"span","seed":9}}'))
    lines.append(String('{"whole":{', base, ',"origin":"object"}}'))
    lines.append(String('{"whole":{', base, "}}"))
    var file = _read(_file(lines))
    assert_equal(len(file.wholes), 3)
    assert_true(file.wholes[0].origin == Origin.SPAN)
    assert_equal(file.wholes[0].seed, UInt64(9))
    assert_true(file.wholes[1].origin == Origin.OBJECT)
    assert_true(file.wholes[2].origin == Origin.OBJECT)
    assert_equal(file.wholes[2].seed, UInt64(0))


def test_an_unsigned_number_reads_to_its_boundaries() raises:
    """A size, a modified time and a seed of the u64 maximum read."""
    var hex = _hex("aa")
    var max = "18446744073709551615"
    var line = String('{"whole":{"hex":"', hex, '","size":', max, ',"tag":"t","modified":', max, ',"seed":', max, "}}")
    var file = _read(_file_of(HEADER, line))
    assert_equal(file.wholes[0].size, UInt64.MAX)
    assert_equal(file.wholes[0].modified, UInt64.MAX)
    assert_equal(file.wholes[0].seed, UInt64.MAX)


def test_a_line_with_whole_and_extents_is_the_whole_one() raises:
    """The Rust reader looks at `whole` first: a line with both is the object,
    and the entry by extents beside it is typed but not checked or counted; a
    bad name in the whole is its refusal; an extents member that does not
    type is a line that does not read; a `null` whole leaves the extents."""
    var hex = _hex("aa")
    var whole = String('"whole":{"hex":"', hex, '","size":1,"tag":"t","modified":0}')
    var both = String("{", whole, ',"extents":{"hex":"not a digest","key":"k","size":10,"tag":"t","modified":0,"extents":[]}}')
    var file = _read(_file_of(HEADER, both))
    assert_equal(len(file.wholes), 1)
    assert_equal(file.wholes[0].hex, hex)
    assert_equal(file.extents, 0)

    var bad_whole = String('{"whole":{"hex":"nope","size":1,"tag":"t","modified":0},"extents":{"hex":"', hex)
    bad_whole += '","key":"k","size":10,"tag":"t","modified":0,"extents":[[0,1]]}}'
    assert_equal(
        _refusal(_file_of(HEADER, bad_whole)),
        String(P, '"nope" is not the name of an object'),
    )

    var untyped = String("{", whole, ',"extents":{"hex":"', hex, '"}}')
    assert_equal(_refusal(_file_of(HEADER, untyped)), String(P, "a line does not read"))

    var null_whole = String('{"whole":null,"extents":{"hex":"', hex)
    null_whole += '","key":"k","size":10,"tag":"t","modified":0,"extents":[[0,1]]}}'
    var after_null = _read(_file_of(HEADER, null_whole))
    assert_equal(len(after_null.wholes), 0)
    assert_equal(after_null.extents, 1)

    var null_extents = String("{", whole, ',"extents":null}')
    var only_whole = _read(_file_of(HEADER, null_extents))
    assert_equal(len(only_whole.wholes), 1)
    assert_equal(only_whole.extents, 0)


def test_a_file_that_cannot_be_read_is_refused_and_no_file_is_none() raises:
    """`read_saved_index` is none for a directory with no file, reads a file
    that is whole, says `it cannot be read: <cause>` for a directory at the
    name of the file, and says the reason of a file that does not read."""
    var root = _scratch("saved-index-read")
    assert_true(not read_saved_index(root))
    _write(String(root, "/index"), _file_of(HEADER, _whole(_hex("aa"))))
    var found = read_saved_index(root)
    assert_equal(len(found.take().wholes), 1)

    var dir_root = _scratch("saved-index-read-dir")
    makedirs(String(dir_root, "/index"), exist_ok=True)
    var refusal = String()
    try:
        _ = read_saved_index(dir_root)
    except e:
        refusal = String(e)
    assert_true(refusal.startswith(String(P, "it cannot be read: ")))

    var bad_root = _scratch("saved-index-read-bad")
    _write(String(bad_root, "/index"), "x\n")
    refusal = String()
    try:
        _ = read_saved_index(bad_root)
    except e:
        refusal = String(e)
    assert_equal(refusal, String(P, "its last line does not read"))


def main() raises:
    test_the_base_files_read()
    test_a_file_cut_short_does_not_end_with_a_whole_line()
    test_a_last_line_that_does_not_read_is_refused()
    test_a_last_line_that_is_not_an_end_line_is_refused()
    test_an_end_line_with_another_sha_is_refused()
    test_a_first_line_that_does_not_read_is_refused()
    test_a_header_with_a_stage_reads_each_form()
    test_a_file_of_another_format_or_version_is_refused()
    test_a_line_that_does_not_read_is_refused()
    test_a_line_with_an_extents_member_that_does_not_read_is_refused()
    test_the_name_of_an_object_must_be_64_lowercase_hex()
    test_an_extents_entry_that_does_not_read_is_refused()
    test_an_extents_entry_that_reads_is_counted_and_not_kept()
    test_the_count_of_lines_is_checked()
    test_a_line_that_does_not_read_is_found_before_the_count()
    test_a_blank_line_is_passed_over_and_not_counted()
    test_lines_and_fields_of_a_later_release_are_passed_over()
    test_origin_span_and_a_missing_seed_read()
    test_an_unsigned_number_reads_to_its_boundaries()
    test_a_line_with_whole_and_extents_is_the_whole_one()
    test_a_file_that_cannot_be_read_is_refused_and_no_file_is_none()
    print("test_saved_index_refusals: PASS")
