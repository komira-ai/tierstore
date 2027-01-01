# =============================================================================
# test_generation.mojo: the generation of an object from its entity tag, and
# the settings of the fill.
# =============================================================================

from std.testing import assert_equal, assert_true

from crypto import sha256
from tierstore_fetch import DEFAULT_CEILING_BYTES, EngineConfig, buffer_bytes_for, dirty_cap_for
from tierstore_fill import DEFAULT_FETCH_TIMEOUT_MS, FillConfig, etag_root, generation_of
from tierstore_fill.shared import _Failure
from tierstore_fill.worker import error_of, failure_of
from tierstore_fetch import UPSTREAM_NOT_FOUND, UPSTREAM_PRECONDITION_FAILED, UPSTREAM_TRANSPORT, UPSTREAM_UNAVAILABLE
from objectstore import StoreError
from tierstore_fetch import DeviceRef, Id16


def _first_16_of_sha256(text: String) -> List[UInt8]:
    var digest = sha256(text.as_bytes())
    var out = List[UInt8]()
    for i in range(16):
        out.append(digest[i])
    return out^


def test_a_tag_of_32_hex_digits_is_the_16_bytes_it_spells() raises:
    """With its quotes or without, in either case. Catches: a generation of
    the text of the tag, which the S3 front's clients would not see as the
    store's own tag."""
    var want = List[UInt8]()
    for i in range(16):
        want.append(UInt8(i * 17))
    assert_equal(generation_of('"00112233445566778899aabbccddeeff"').bytes(), want)
    assert_equal(generation_of("00112233445566778899aabbccddeeff").bytes(), want)
    assert_equal(generation_of('"00112233445566778899AABBCCDDEEFF"').bytes(), want)


def test_any_other_tag_is_named_by_the_hash_of_its_text() raises:
    """A multipart tag, a short tag, and 32 characters that are not all hex
    digits are the first 16 bytes of the SHA-256 of the text without its
    quotes. Catches: a tag that is read as hex where it is not."""
    var multipart = "d41d8cd98f00b204e9800998ecf8427e-3"
    assert_equal(generation_of(String('"', multipart, '"')).bytes(), _first_16_of_sha256(multipart))
    assert_equal(generation_of('"3"').bytes(), _first_16_of_sha256("3"))
    var not_hex = "zz112233445566778899aabbccddeeff"
    assert_equal(generation_of(not_hex).bytes(), _first_16_of_sha256(not_hex))
    var odd = "00112233445566778899aabbccddeef!"
    assert_equal(generation_of(odd).bytes(), _first_16_of_sha256(odd))
    assert_equal(generation_of("").bytes(), _first_16_of_sha256(""))


def test_the_root_of_an_entry_is_the_generation_as_an_etag_root() raises:
    """The entry's root is of the ETag kind and holds the generation's 16
    bytes. Catches: a digest root for an object with no digests."""
    var generation = generation_of('"7"')
    var root = etag_root(generation)
    assert_true(root.is_etag())
    assert_equal(root.bytes(), generation.bytes())


def test_the_settings_default_to_the_rust_release_s() raises:
    """8 fills, a 60 s wait, a 5 ms tick and the engine's ceiling; the
    engine's settings follow the ceiling. Catches: a default that is not the
    Rust release's."""
    var config = FillConfig()
    assert_equal(config.max_concurrent_fills, 8)
    assert_equal(config.fetch_timeout_ms, DEFAULT_FETCH_TIMEOUT_MS)
    assert_equal(config.fetch_timeout_ms, UInt64(60_000))
    assert_equal(config.tick_ms, UInt64(5))
    assert_equal(config.ceiling_bytes, DEFAULT_CEILING_BYTES)
    assert_true(config.engine_config() == EngineConfig())
    config.ceiling_bytes = UInt64(8) << 20
    var engine = config.engine_config()
    assert_equal(engine.buffer_bytes, buffer_bytes_for(UInt64(8) << 20))
    assert_equal(engine.dirty_cap_bytes, dirty_cap_for(UInt64(8) << 20))


def test_a_store_error_is_the_engine_s_error_of_its_kind() raises:
    """A 404 is not found, a lost condition precondition failed, a throttle
    unavailable, anything else a transport failure with the store's words.
    Catches: a throttle that is not retried, and a 404 that is."""
    var missing = String(StoreError.not_found("no such key").to_error())
    assert_equal(failure_of(missing).kind, UPSTREAM_NOT_FOUND)
    assert_equal(failure_of(String(StoreError.precondition("if-match").to_error())).kind, UPSTREAM_PRECONDITION_FAILED)
    assert_equal(failure_of(String(StoreError.throttled("slow down", 503).to_error())).kind, UPSTREAM_UNAVAILABLE)
    var cut = failure_of(String(StoreError.transport("reset").to_error()))
    assert_equal(cut.kind, UPSTREAM_TRANSPORT)
    assert_equal(cut.reason, "StoreError[TRANSPORT] reset")
    assert_equal(failure_of("plain words").kind, UPSTREAM_TRANSPORT)


def test_the_engine_s_error_of_a_failed_get_names_the_key_and_what_the_store_said() raises:
    """Each kind of failure becomes the engine's error of that kind, with the
    key, the device and the words or the generation the worker saw; a
    throttle is retried after 1 s. Catches: an error of another kind, and a
    generation that is lost on the way to the engine."""
    var device = DeviceRef.hot(0)
    var actual = Id16.of(4)
    var gone = error_of("k", failure_of(String(StoreError.not_found("x").to_error())), device)
    assert_equal(gone.kind, UPSTREAM_NOT_FOUND)
    assert_equal(String(gone), '"k": not found at hot(0)')
    var other = error_of("k", _Failure(UPSTREAM_PRECONDITION_FAILED, "other", Optional[Id16](actual)), device)
    assert_equal(other.kind, UPSTREAM_PRECONDITION_FAILED)
    assert_true(other.actual.value() == actual)
    var busy = error_of("k", failure_of(String(StoreError.throttled("slow", 503).to_error())), device)
    assert_equal(busy.kind, UPSTREAM_UNAVAILABLE)
    assert_equal(busy.retry_after_ms, UInt64(1000))
    var cut = error_of("k", failure_of("reset"), device)
    assert_equal(cut.kind, UPSTREAM_TRANSPORT)
    assert_equal(cut.reason, "reset")


def main() raises:
    test_a_tag_of_32_hex_digits_is_the_16_bytes_it_spells()
    test_any_other_tag_is_named_by_the_hash_of_its_text()
    test_the_root_of_an_entry_is_the_generation_as_an_etag_root()
    test_the_settings_default_to_the_rust_release_s()
    test_a_store_error_is_the_engine_s_error_of_its_kind()
    test_the_engine_s_error_of_a_failed_get_names_the_key_and_what_the_store_said()
