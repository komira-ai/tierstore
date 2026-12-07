# =============================================================================
# test_sidecar_write.mojo: the bytes `Sidecar.to_json` writes, which are the
# bytes the Rust release writes (serde_json's compact form of its `Sidecar`).
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache import Origin, Sidecar, parse_sidecar


def test_an_object_is_written_without_its_origin() raises:
    """The Rust writer leaves `origin` out when it is `object`, so the release
    before the field existed reads the sidecar unchanged."""
    var s = Sidecar(String("k"), UInt64(1), String("aa"), String("t"), UInt64(2), Origin.OBJECT)
    assert_equal(s.to_json(), '{"key":"k","size":1,"sha256":"aa","tag":"t","modified":2}')


def test_a_span_is_written_with_its_origin_last() raises:
    """A span's `origin` is written, lowercase, after `modified`."""
    var s = Sidecar(String("k"), UInt64(0), String(""), String(""), UInt64(0), Origin.SPAN)
    assert_equal(
        s.to_json(),
        '{"key":"k","size":0,"sha256":"","tag":"","modified":0,"origin":"span"}',
    )


def test_strings_are_escaped_as_the_rust_writer_escapes_them() raises:
    """A quoted S3 ETag, a backslash, a control byte and non-ASCII text: `"`
    and `\\` get a backslash, a newline its short escape, any other byte below
    0x20 `\\u00XX` in lowercase hex, and UTF-8 passes through."""
    var s = Sidecar(
        String('dir\\a "b"\n') + chr(0x1F) + String("é"),
        UInt64(3),
        String("ab"),
        String('"a1"'),
        UInt64(4),
        Origin.OBJECT,
    )
    var want = String('{"key":"dir\\\\a \\"b\\"\\n\\u001fé","size":3,"sha256":"ab","tag":"\\"a1\\"","modified":4}')
    assert_equal(s.to_json(), want)
    # And it reads back to the same strings.
    var back = parse_sidecar(want)
    assert_equal(back.key, s.key)
    assert_equal(back.tag, s.tag)


def test_the_largest_size_and_time_are_written_and_read_exactly() raises:
    """`size` and `modified` are u64 in the Rust release: UInt64.MAX passes
    through the text unchanged in both directions."""
    var top = UInt64(18446744073709551615)
    var s = Sidecar(String("k"), top, String("h"), String("t"), top, Origin.SPAN)
    var text = s.to_json()
    assert_equal(
        text,
        '{"key":"k","size":18446744073709551615,"sha256":"h","tag":"t","modified":18446744073709551615,"origin":"span"}',
    )
    var back = parse_sidecar(text)
    assert_equal(back.size, top)
    assert_equal(back.modified, top)
    assert_true(back.origin == Origin.SPAN)


def test_the_origins_are_told_apart() raises:
    """`==` and `!=` of the two origins, and their names."""
    assert_true(Origin.OBJECT == Origin.OBJECT)
    assert_true(Origin.SPAN != Origin.OBJECT)
    assert_equal(String(Origin.OBJECT), "object")
    assert_equal(String(Origin.SPAN), "span")


def main() raises:
    test_an_object_is_written_without_its_origin()
    test_a_span_is_written_with_its_origin_last()
    test_strings_are_escaped_as_the_rust_writer_escapes_them()
    test_the_largest_size_and_time_are_written_and_read_exactly()
    test_the_origins_are_told_apart()
    print("test_sidecar_write: PASS")
