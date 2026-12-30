# =============================================================================
# test_generation.mojo: the pinned generation of a fill (design 4.1, 4.6,
# section 9, 10.6): every GET of a fill carries `If-Match` of one generation,
# and a copy of another generation is dropped for the fill.
#
# A port of crates/tierstore-fetch/tests/generation.rs, one test for one, on
# the Rig of tierstore_fetch.testing (the engine and its doubles on a manual
# clock). No Rust test is left out. A Rust `until` of a counter is `rig.read`,
# which runs the rig until nothing more can happen.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_fetch import ClientId, DeviceRef, Generation, WaitOutcome
from tierstore_fetch.testing import MIB, Pack, Rig, generation, hot, location, pattern

comptime CLIENT = ClientId(1)


def _generations(rig: Rig, pack: Pack) raises -> List[Generation]:
    var out = List[Generation]()
    var gets = rig.upstream.gets()
    for i in range(len(gets)):
        if gets[i].key == pack.key():
            out.append(gets[i].generation)
    return out^


def _devices(rig: Rig, pack: Pack) raises -> List[DeviceRef]:
    var out = List[DeviceRef]()
    var gets = rig.upstream.gets()
    for i in range(len(gets)):
        if gets[i].key == pack.key():
            out.append(gets[i].source.device)
    return out^


def _all_are(got: List[Generation], g: Generation, count: Int) raises -> Bool:
    if len(got) != count:
        return False
    for i in range(len(got)):
        if got[i] != g:
            return False
    return True


def _zeros(n: UInt64) raises -> List[UInt8]:
    return List[UInt8](length=Int(n), fill=0)


def test_every_get_of_a_stored_pack_carries_the_generation_of_locate() raises:
    """Every GET of a stored pack carries the generation LOCATE gave, in every
    part of the plan, and the entry holds the pack's bytes.
    Catches: a GET without the generation of LOCATE, or one part of the plan
    that carries another."""
    var rig = Rig.default_rig()
    var pack = Pack.new("stored", 6 * MIB, 3)
    rig.upstream.add(pack, location(generation(5), pack.size(), [hot(1, pack.size())]))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.ready())
    assert_true(_all_are(_generations(rig, pack), generation(5), 2), "both parts of the plan carry the generation")
    assert_true(rig.entry_bytes(pack, 0, pack.size()) == pack.bytes())


def test_a_digest_none_object_pins_the_etag_of_its_id_on_every_get() raises:
    """A digest=none object pins the ETag of its id: every GET carries it.
    Catches: a digest=none object whose GETs do not carry the ETag of its
    id."""
    var rig = Rig.default_rig()
    var pack = Pack.etag("etag-object", 6 * MIB, 4, generation(7))
    rig.upstream.add(pack, location(generation(7), pack.size(), [hot(1, pack.size())]))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.ready())
    assert_true(_all_are(_generations(rig, pack), generation(7), 2))
    assert_true(rig.entry_bytes(pack, 0, pack.size()) == pack.bytes())


def test_a_copy_of_another_generation_is_excluded_and_the_part_goes_to_the_other_replica() raises:
    """A copy holding another generation answers 412: it is excluded and
    counted, the part goes to the other replica, and the entry holds the bytes
    of the pinned generation.
    Catches: a 412 that fails the fill while another copy holds the pinned
    generation, one that is not counted, or bytes of the other generation
    written to the entry."""
    var rig = Rig.default_rig()
    var pack = Pack.new("two-copies", 2 * MIB, 5)
    var size = pack.size()
    rig.upstream.add(pack, location(generation(1), size, [hot(1, size), hot(2, size)]))
    rig.upstream.hold(pack.key(), DeviceRef.hot(1), generation(2), pattern(size, 99))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.ready())
    var stats = rig.stats()
    assert_equal(stats.copy_generation_mismatch, 1)
    assert_equal(stats.fills_failed, 0)
    var devices = _devices(rig, pack)
    assert_equal(len(devices), 2, "the refused copy is asked once, then the other replica")
    assert_true(devices[0] == DeviceRef.hot(1), "the refused copy is asked once, then the other replica")
    assert_true(devices[1] == DeviceRef.hot(2), "the refused copy is asked once, then the other replica")
    assert_true(_all_are(_generations(rig, pack), generation(1), 2))
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())
    assert_equal(stats.bytes_published, size)


def test_two_copies_of_a_digest_none_object_on_different_generations_yield_only_the_pinned_bytes() raises:
    """Two copies of a digest=none object hold different generations: the fill
    pins the ETag of its id, every GET carries it, the other copy is excluded
    and counted, and none of its bytes land.
    Catches: a digest=none fill that does not pin the ETag of its id, or that
    writes the bytes of the copy of another generation."""
    var rig = Rig.default_rig()
    var pack = Pack.etag("etag-two-copies", 2 * MIB, 6, generation(7))
    var size = pack.size()
    rig.upstream.add(pack, location(generation(7), size, [hot(1, size), hot(2, size)]))
    rig.upstream.hold(pack.key(), DeviceRef.hot(1), generation(8), pattern(size, 77))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.ready())
    assert_equal(rig.stats().copy_generation_mismatch, 1)
    assert_true(_all_are(_generations(rig, pack), generation(7), 2))
    var devices = _devices(rig, pack)
    assert_equal(len(devices), 2)
    assert_true(devices[0] == DeviceRef.hot(1))
    assert_true(devices[1] == DeviceRef.hot(2))
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_with_every_copy_on_another_generation_the_fill_fails_and_a_later_wait_starts_a_new_life() raises:
    """With every copy on another generation the wait gets EIO and the fill
    counts as failed, nothing of the other bytes is written, and a later wait
    after the upstream is fixed starts a new fill life and is Ready.
    Catches: a fill that survives with no copy of the pinned generation, bytes
    of the other generation written, or a fill that stays failed for a later
    request."""
    var rig = Rig.default_rig()
    var pack = Pack.new("all-wrong", 2 * MIB, 8)
    var size = pack.size()
    rig.upstream.add(pack, location(generation(1), size, [hot(1, size), hot(2, size)]))
    for node in range(1, 3):
        rig.upstream.hold(pack.key(), DeviceRef.hot(UInt8(node)), generation(2), pattern(size, 55))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.eio(0))
    var stats = rig.stats()
    assert_equal(stats.fills_failed, 1)
    assert_equal(stats.copy_generation_mismatch, 2)
    assert_equal(stats.bytes_published, 0)
    assert_true(rig.entry_bytes(pack, 0, size) == _zeros(size))

    for node in range(1, 3):
        rig.upstream.hold(pack.key(), DeviceRef.hot(UInt8(node)), generation(1), pack.bytes())
    var again = rig.read(pack, pack.all(), CLIENT)
    assert_true(again == WaitOutcome.ready())
    stats = rig.stats()
    assert_equal(stats.fills, 2, "the second wait is a new fill life")
    assert_equal(stats.locates, 2)
    assert_equal(stats.fills_failed, 1)
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_a_location_of_a_generation_other_than_the_pinned_etag_fails_the_fill() raises:
    """A location whose generation is neither the pinned ETag nor among its
    conflicts fails the fill before any GET.
    Catches: a fill served from a location without the pinned generation, or
    a GET sent to it."""
    var rig = Rig.default_rig()
    var pack = Pack.etag("etag-wrong-location", 2 * MIB, 9, generation(7))
    var size = pack.size()
    rig.upstream.add(pack, location(generation(8), size, [hot(1, size)]))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.eio(0))
    assert_equal(rig.stats().fills_failed, 1)
    assert_equal(len(rig.upstream.gets()), 0, "no GET goes to a location without the pinned generation")


def test_a_location_listing_the_pinned_etag_among_its_conflicts_is_served_at_that_etag() raises:
    """A location whose generation differs from the pinned ETag but lists it
    among its conflicts is served: the pinned generation is still held by the
    copies.
    Catches: a location that lists the pinned ETag among its conflicts and is
    refused, or served at its own generation."""
    var rig = Rig.default_rig()
    var pack = Pack.etag("etag-conflict", 2 * MIB, 10, generation(7))
    var size = pack.size()
    var found = location(generation(8), size, [hot(1, size), hot(2, size)])
    found.conflicts = [generation(7)]
    rig.upstream.add(pack, found^)
    for node in range(1, 3):
        rig.upstream.hold(pack.key(), DeviceRef.hot(UInt8(node)), generation(7), pack.bytes())
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.ready())
    assert_true(_all_are(_generations(rig, pack), generation(7), 1))
    assert_true(rig.entry_bytes(pack, 0, size) == pack.bytes())


def test_a_location_of_another_size_fails_the_fill() raises:
    """A location whose size differs from the pack's spec fails the fill with
    EIO before any GET.
    Catches: a fill that fetches from a location of another size."""
    var rig = Rig.default_rig()
    var pack = Pack.new("wrong-size", 2 * MIB, 11)
    rig.upstream.add(pack, location(generation(1), 3 * MIB, [hot(1, 3 * MIB)]))
    var out = rig.read(pack, pack.all(), CLIENT)
    assert_true(out == WaitOutcome.eio(0))
    assert_equal(rig.stats().fills_failed, 1)
    assert_equal(len(rig.upstream.gets()), 0)


def main() raises:
    test_every_get_of_a_stored_pack_carries_the_generation_of_locate()
    print("every_get_of_a_stored_pack_carries_the_generation_of_locate: PASS")
    test_a_digest_none_object_pins_the_etag_of_its_id_on_every_get()
    print("a_digest_none_object_pins_the_etag_of_its_id_on_every_get: PASS")
    test_a_copy_of_another_generation_is_excluded_and_the_part_goes_to_the_other_replica()
    print("a_copy_of_another_generation_is_excluded_and_the_part_goes_to_the_other_replica: PASS")
    test_two_copies_of_a_digest_none_object_on_different_generations_yield_only_the_pinned_bytes()
    print("two_copies_of_a_digest_none_object_on_different_generations_yield_only_the_pinned_bytes: PASS")
    test_with_every_copy_on_another_generation_the_fill_fails_and_a_later_wait_starts_a_new_life()
    print("with_every_copy_on_another_generation_the_fill_fails_and_a_later_wait_starts_a_new_life: PASS")
    test_a_location_of_a_generation_other_than_the_pinned_etag_fails_the_fill()
    print("a_location_of_a_generation_other_than_the_pinned_etag_fails_the_fill: PASS")
    test_a_location_listing_the_pinned_etag_among_its_conflicts_is_served_at_that_etag()
    print("a_location_listing_the_pinned_etag_among_its_conflicts_is_served_at_that_etag: PASS")
    test_a_location_of_another_size_fails_the_fill()
    print("a_location_of_another_size_fails_the_fill: PASS")
