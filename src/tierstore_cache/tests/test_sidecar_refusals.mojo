# =============================================================================
# test_sidecar_refusals.mojo: the sidecars `parse_sidecar` refuses, each by
# its exact message.
#
# The Rust release reads a sidecar with serde: a field it needs that is
# missing, of another type, or given twice makes the sidecar unreadable, and
# the cache drops the entry rather than read a default. This reader refuses
# the same sidecars, so neither release serves an entry the other would not.
# =============================================================================

from std.testing import assert_equal

from tierstore_cache import parse_sidecar

comptime GOOD = '{"key":"k","size":5,"sha256":"h","tag":"t","modified":7}'


def _refusal(text: String) -> String:
    try:
        _ = parse_sidecar(text)
    except e:
        return String(e)
    return String("read without a refusal")


def _with(field: String, value: String) -> String:
    """GOOD with the value of `field` replaced by the JSON text `value`."""
    var fields = List[String]()
    fields.append("key")
    fields.append("size")
    fields.append("sha256")
    fields.append("tag")
    fields.append("modified")
    var values = List[String]()
    values.append('"k"')
    values.append("5")
    values.append('"h"')
    values.append('"t"')
    values.append("7")
    var out = String("{")
    for i in range(len(fields)):
        if i > 0:
            out += ","
        out += '"' + fields[i] + '":'
        out += value if fields[i] == field else values[i]
    return out + "}"


def test_the_good_sidecar_reads() raises:
    """The base of every case below reads, so each refusal is the change's."""
    assert_equal(parse_sidecar(GOOD).to_json(), GOOD)
    assert_equal(_with("size", "5"), GOOD)


def test_text_that_is_not_json_is_refused() raises:
    assert_equal(
        _refusal('{"key":"k",'),
        "SidecarError: not JSON: JsonError: expected a string object key at line 1, byte column 12",
    )
    assert_equal(
        _refusal(""),
        "SidecarError: not JSON: JsonError: unexpected end of input at line 1, byte column 1",
    )


def test_a_document_that_is_not_an_object_is_refused() raises:
    assert_equal(_refusal("[]"), "SidecarError: not a JSON object")
    assert_equal(_refusal('"k"'), "SidecarError: not a JSON object")
    # serde would read the members as a positional array too; no release
    # writes that form, and this reader refuses it.
    assert_equal(_refusal('["k",5,"h","t",7]'), "SidecarError: not a JSON object")


def test_each_missing_field_is_refused_by_name() raises:
    assert_equal(
        _refusal('{"size":5,"sha256":"h","tag":"t","modified":7}'),
        "SidecarError: missing field `key`",
    )
    assert_equal(
        _refusal('{"key":"k","sha256":"h","tag":"t","modified":7}'),
        "SidecarError: missing field `size`",
    )
    assert_equal(
        _refusal('{"key":"k","size":5,"tag":"t","modified":7}'),
        "SidecarError: missing field `sha256`",
    )
    assert_equal(
        _refusal('{"key":"k","size":5,"sha256":"h","modified":7}'),
        "SidecarError: missing field `tag`",
    )
    assert_equal(
        _refusal('{"key":"k","size":5,"sha256":"h","tag":"t"}'),
        "SidecarError: missing field `modified`",
    )


def test_a_renamed_field_is_missing_not_defaulted() raises:
    """The case of the Rust release's own test: `size` spelled `bytes`."""
    assert_equal(
        _refusal('{"key":"k","bytes":5,"sha256":"h","tag":"t","modified":7}'),
        "SidecarError: missing field `size`",
    )


def test_a_string_field_of_another_type_is_refused() raises:
    assert_equal(_refusal(_with("key", "1")), "SidecarError: field `key` is not a string")
    assert_equal(_refusal(_with("sha256", "null")), "SidecarError: field `sha256` is not a string")
    assert_equal(_refusal(_with("tag", "[]")), "SidecarError: field `tag` is not a string")


def test_a_number_field_that_is_not_a_u64_is_refused() raises:
    """A string, a fraction, an exponent, a negative number, a number past
    UInt64.MAX, and a boolean: none of them is a serde u64."""
    var want = String("SidecarError: field `size` is not an unsigned 64-bit integer")
    assert_equal(_refusal(_with("size", '"5"')), want)
    assert_equal(_refusal(_with("size", "5.0")), want)
    assert_equal(_refusal(_with("size", "5e0")), want)
    assert_equal(_refusal(_with("size", "-1")), want)
    assert_equal(_refusal(_with("size", "18446744073709551616")), want)
    assert_equal(_refusal(_with("size", "true")), want)
    assert_equal(
        _refusal(_with("modified", "-7")),
        "SidecarError: field `modified` is not an unsigned 64-bit integer",
    )


def test_a_field_given_twice_is_refused() raises:
    """Serde refuses a duplicate field of the struct; a reader that took the
    first or the last would read a sidecar the other release does not."""
    assert_equal(
        _refusal('{"key":"k","size":5,"sha256":"h","tag":"t","modified":7,"size":6}'),
        "SidecarError: duplicate field `size`",
    )
    assert_equal(
        _refusal('{"key":"k","size":5,"sha256":"h","tag":"t","modified":7,"origin":"span","origin":"span"}'),
        "SidecarError: duplicate field `origin`",
    )


def test_an_unknown_field_given_twice_is_ignored() raises:
    """Serde skips members it does not know without looking at them, so a
    later release's member, even twice, is no reason to drop the entry."""
    var text = String('{"key":"k","size":5,"sha256":"h","tag":"t","modified":7,"x":1,"x":2}')
    assert_equal(parse_sidecar(text).to_json(), GOOD)


def test_an_origin_this_reader_does_not_know_is_refused() raises:
    """Only `object` and `span` are origins; a later origin must not be read
    as a whole object."""
    var base = String('{"key":"k","size":5,"sha256":"h","tag":"t","modified":7,"origin":')
    assert_equal(
        _refusal(base + '"pack"}'),
        "SidecarError: field `origin` is not one of `object`, `span`",
    )
    assert_equal(
        _refusal(base + '"Span"}'),
        "SidecarError: field `origin` is not one of `object`, `span`",
    )
    assert_equal(
        _refusal(base + "null}"),
        "SidecarError: field `origin` is not one of `object`, `span`",
    )


def test_an_explicit_object_origin_reads_and_is_left_out_again() raises:
    var text = String('{"key":"k","size":5,"sha256":"h","tag":"t","modified":7,"origin":"object"}')
    assert_equal(parse_sidecar(text).to_json(), GOOD)


def main() raises:
    test_the_good_sidecar_reads()
    test_text_that_is_not_json_is_refused()
    test_a_document_that_is_not_an_object_is_refused()
    test_each_missing_field_is_refused_by_name()
    test_a_renamed_field_is_missing_not_defaulted()
    test_a_string_field_of_another_type_is_refused()
    test_a_number_field_that_is_not_a_u64_is_refused()
    test_a_field_given_twice_is_refused()
    test_an_unknown_field_given_twice_is_ignored()
    test_an_origin_this_reader_does_not_know_is_refused()
    test_an_explicit_object_origin_reads_and_is_left_out_again()
    print("test_sidecar_refusals: PASS")
