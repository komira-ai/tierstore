# =============================================================================
# test_sidecar_fixture.mojo: the sidecar of the Rust release's fixtures, read
# and written byte for byte.
#
# The fixtures are the ones crates/tierstore/tests/stored_formats/
# local_cache_sidecar.rs holds the Rust release to (staged at their path in
# the repository by BUCK's `test_data`), so a cache directory either release
# wrote reads the same in the other.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache import Origin, Sidecar, parse_sidecar

comptime FIXTURES = "crates/tierstore/tests/stored_formats/fixtures/"
comptime SHA256_OF_HELLO = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"


def _read(name: String) raises -> String:
    var text = String()
    with open(String(FIXTURES) + name, "r") as f:
        text = f.read()
    # An empty read would make every comparison below vacuous.
    assert_true(text.byte_length() > 0, String("fixture is empty: ") + name)
    return text


def _assert_is_the_fixture(sidecar: Sidecar) raises:
    assert_equal(sidecar.key, "models/a.bin")
    assert_equal(sidecar.size, UInt64(5))
    assert_equal(sidecar.sha256, SHA256_OF_HELLO)
    assert_equal(sidecar.tag, SHA256_OF_HELLO)
    assert_equal(sidecar.modified, UInt64(1790000000000))
    assert_true(sidecar.origin == Origin.OBJECT)


def test_the_fixture_reads_to_its_fields() raises:
    """Each field of `cache_sidecar.json` is read as the Rust release reads
    it; the fixture has no `origin`, so the bytes are a whole object."""
    _assert_is_the_fixture(parse_sidecar(_read("cache_sidecar.json")))


def test_the_fixture_is_written_back_byte_for_byte() raises:
    """What the fixture reads to is written as the fixture's bytes: the field
    order, the compact form and the omitted `origin` of the Rust writer."""
    var text = _read("cache_sidecar.json")
    assert_equal(parse_sidecar(text).to_json(), text)


def test_a_field_a_later_release_adds_is_ignored() raises:
    """`cache_sidecar_newer.json` has a member this reader does not know: it
    reads to the fixture's fields, and is written without that member."""
    var newer = parse_sidecar(_read("cache_sidecar_newer.json"))
    _assert_is_the_fixture(newer)
    assert_equal(newer.to_json(), _read("cache_sidecar.json"))


def main() raises:
    test_the_fixture_reads_to_its_fields()
    test_the_fixture_is_written_back_byte_for_byte()
    test_a_field_a_later_release_adds_is_ignored()
    print("test_sidecar_fixture: PASS")
