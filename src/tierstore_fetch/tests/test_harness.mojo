# =============================================================================
# test_harness.mojo: the fakes the engine's tests run on refuse what the
# Rust fakes refuse, and say no where those say no: the entry store and its
# entries (testing_entry.mojo), the upstream (testing_upstream.mojo), the
# budget's comparisons (testing_budget.mojo) and the rig (testing_rig.mojo).
#
# The engine's tests lean on these answers (a publish of the wrong length
# refused, a range outside the object a transport error, a wait that does not
# end an error): a fake that let them through would let an engine defect
# through with it.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_raises, assert_true

from tierstore_cache import CELL_BYTES, CellState, HolderId, Transition
from tierstore_fetch import (
    ByteRange,
    Charge,
    Class,
    ClientId,
    DeviceRef,
    EngineConfig,
    GetRequest,
    NodeId,
    OUTCOME_SERVED,
    OUTCOME_TRANSPORT,
    Rank,
    UPSTREAM_TRANSPORT,
)
from tierstore_fetch.testing import (
    MIB,
    MemEntryStore,
    Pack,
    Response,
    Rig,
    Script,
    SendStep,
    TestUpstream,
    disjoint,
    drive,
    generation,
    hot,
    hot_dev,
    location,
    same_charge,
)


def test_the_entry_store_refuses_an_entry_of_another_size_and_a_pack_past_the_cell_limit() raises:
    """Opening a pack's entry again with another size is refused, as is a
    pack of more than UInt32.MAX cells; a pack never opened has no entry.
    Catches: a store that hands out an entry of the wrong size, or one that
    makes an entry it cannot index."""
    var store = MemEntryStore()
    var pack = Pack.new("sized", 2 * MIB, 1)
    _ = store.open(pack.id(), 2 * MIB)
    with assert_raises(contains="size 3145728 asked, 2097152 held"):
        _ = store.open(pack.id(), 3 * MIB)
    var huge = Pack.etag("huge", MIB, 2, generation(1))
    with assert_raises(contains="too large to open"):
        _ = store.open(huge.id(), (UInt64(UInt32.MAX) + 1) * CELL_BYTES)
    assert_false(Bool(store.get(huge.id())))


def test_an_entry_refuses_a_publish_of_the_wrong_length_and_a_read_of_a_cell_not_present() raises:
    """A claimed cell published with one byte too few is refused and goes
    back to absent; an absent cell cannot be read; a claim of a cell past the
    pack, or of a cell already claimed, fails; a range past the pack reads as
    nothing.
    Catches: an entry that takes a short cell as present, serves a cell it
    does not hold, or claims a cell twice."""
    var store = MemEntryStore()
    var pack = Pack.new("lengths", 2 * MIB, 4)
    var entry = store.open(pack.id(), pack.size())
    assert_true(entry.claim(0))
    assert_false(entry.claim(0))
    assert_false(entry.claim(2))
    assert_false(Bool(entry.cell_state(2)))
    var short = pack.slice(0, MIB - 1)
    with assert_raises(contains="cell 0 needs 1048576 bytes, 1048575 given"):
        entry.publish(0, Span(short))
    assert_equal(entry.cell_state(0).value(), CellState.ABSENT)
    with assert_raises(contains="cell 1 is not readable"):
        _ = entry.read_cell(1)
    assert_equal(len(entry.bytes(MIB, 3 * MIB)), 0)


def test_an_entry_restores_only_cells_of_its_pack_at_their_length() raises:
    """A cell restored as `recheck` must be in the pack and of the cell's
    length; an evictor's transition that does not apply is refused.
    Catches: a journal restore that writes past the pack or a short cell, or
    an eviction of a cell that is not present."""
    var store = MemEntryStore()
    var pack = Pack.new("restore", 2 * MIB, 5)
    var entry = store.open(pack.id(), pack.size())
    with assert_raises(contains="cell 2 is out of range"):
        entry.restore_as_recheck(2, pack.slice(0, MIB))
    with assert_raises(contains="cell 1 needs 1048576 bytes, 7 given"):
        entry.restore_as_recheck(1, pack.slice(0, 7))
    assert_false(entry.evict(0, Transition.FINISH_EVICT))
    entry.restore_as_recheck(1, pack.slice(MIB, MIB))
    assert_equal(entry.cell_state(1).value(), CellState.RECHECK)
    assert_true(entry.read_cell(1) == pack.slice(MIB, MIB))


def test_an_entry_counts_each_holders_holds_and_refuses_a_release_it_does_not_hold() raises:
    """A holder that holds twice keeps its hold after one release and loses
    it after the second; a release by a holder that holds nothing is refused.
    Catches: a hold dropped while its holder still holds it, or a release
    that takes another holder's hold."""
    var store = MemEntryStore()
    var pack = Pack.new("holds", MIB, 6)
    var entry = store.open(pack.id(), pack.size())
    assert_false(entry.release_as(HolderId(1)))
    entry.hold_as(HolderId(1))
    entry.hold_as(HolderId(1))
    assert_true(entry.release_as(HolderId(1)))
    assert_equal(entry.holders(), 1)
    assert_true(entry.release_as(HolderId(1)))
    assert_equal(entry.holders(), 0)
    assert_false(entry.release_as(HolderId(1)))


def test_the_upstream_answers_a_range_outside_the_object_with_a_transport_error() raises:
    """A part whose range ends past the object is a transport error; an
    object added again under its key replaces the first; a device of an
    object never added cannot be given a generation.
    Catches: an upstream that serves bytes past the object, keeps a stale
    object, or holds a generation of nothing."""
    var up = TestUpstream()
    var first = Pack.new("replaced", MIB, 7)
    up.add(first, location(generation(1), MIB, [hot(1, MIB)]))
    var pack = Pack.new("replaced", 2 * MIB, 8)
    up.add(pack, location(generation(1), 2 * MIB, [hot(1, 2 * MIB)]))
    var inside = GetRequest(
        pack.key(), hot(1, 2 * MIB), ByteRange(MIB, MIB), generation(1), Class.DEMAND, ClientId(1), Rank(0)
    )
    var served = up.answer(inside)
    assert_false(Bool(served.failure))
    assert_true(served.chunks[0] == pack.slice(MIB, MIB))
    var outside = GetRequest(
        pack.key(), hot(1, 2 * MIB), ByteRange(MIB, 2 * MIB), generation(1), Class.DEMAND, ClientId(1), Rank(0)
    )
    var part = up.answer(outside)
    assert_true(Bool(part.failure))
    assert_equal(part.failure.value().kind, UPSTREAM_TRANSPORT)
    assert_equal(part.failure.value().reason, String("range outside the object"))
    with assert_raises(contains="no object `missing` was added"):
        up.hold("missing", hot_dev(1), generation(2), pack.bytes())


def test_send_steps_scripted_twice_for_a_device_go_to_its_next_two_parts() raises:
    """Two scripts of send steps for one device are taken by its next two
    parts, in order; a third part has none.
    Catches: a second script that replaces the first."""
    var up = TestUpstream()
    var one = List[SendStep]()
    one.append(SendStep.waiting())
    var two = List[SendStep]()
    two.append(SendStep.out())
    two.append(SendStep.out())
    up.script_sends(hot_dev(1), one^)
    up.script_sends(hot_dev(1), two^)
    assert_equal(len(up.sends_of(hot_dev(1))), 1)
    assert_equal(len(up.sends_of(hot_dev(1))), 2)
    assert_equal(len(up.sends_of(hot_dev(1))), 0)


def test_charges_and_responses_differ_in_any_field() raises:
    """Two charges differ when their class, a device, or whether they name
    a node differs; two responses differ when their outcomes do.
    Catches: a comparison that passes a charge or response the test did not
    expect."""
    var devices: List[DeviceRef] = [drive(1, 1), drive(1, 2)]
    var other: List[DeviceRef] = [drive(1, 1), drive(1, 3)]
    var base = Charge(Class.DEMAND, 2, devices.copy(), Optional[NodeId](NodeId(1)))
    assert_true(same_charge(base, Charge(Class.DEMAND, 2, devices.copy(), Optional[NodeId](NodeId(1)))))
    assert_false(same_charge(base, Charge(Class.PREPARE, 2, devices.copy(), Optional[NodeId](NodeId(1)))))
    assert_false(same_charge(base, Charge(Class.DEMAND, 2, other.copy(), Optional[NodeId](NodeId(1)))))
    assert_false(same_charge(base, Charge(Class.DEMAND, 2, devices.copy(), Optional[NodeId]())))
    assert_false(same_charge(base, Charge(Class.DEMAND, 2, devices.copy(), Optional[NodeId](NodeId(2)))))
    var served = Response(OUTCOME_SERVED, Optional[UInt32](3))
    assert_true(served == Response(OUTCOME_SERVED, Optional[UInt32](3)))
    assert_true(served != Response(OUTCOME_TRANSPORT, Optional[UInt32](3)))
    assert_true(served != Response(OUTCOME_SERVED, Optional[UInt32]()))
    assert_true(served != Response(OUTCOME_SERVED, Optional[UInt32](4)))


def test_the_rig_says_when_a_wait_does_not_end_and_when_a_pack_has_no_entry() raises:
    """A read whose part never answers is an error of the rig, not an
    outcome; asking for the entry of a pack never opened is an error; ranges
    that overlap are not disjoint.
    Catches: a rig that reports a wait that never ended as ready, or reads
    bytes of an entry that does not exist."""
    var rig = Rig.default_rig()
    var pack = Pack.new("silent", MIB, 9)
    rig.add_hot(pack)
    rig.upstream.script(hot_dev(1), Script.no_answer())
    with assert_raises(contains="the wait for 0+1048576 of `silent` did not end"):
        _ = rig.read(pack, pack.all(), ClientId(1))
    var never = Pack.new("never", MIB, 10)
    with assert_raises(contains="no entry of `never`"):
        _ = rig.entry(never)
    assert_true(disjoint([ByteRange(0, 2), ByteRange(2, 2)]))
    assert_false(disjoint([ByteRange(0, 3), ByteRange(2, 2)]))


def main() raises:
    test_the_entry_store_refuses_an_entry_of_another_size_and_a_pack_past_the_cell_limit()
    print("test_the_entry_store_refuses_an_entry_of_another_size_and_a_pack_past_the_cell_limit: PASS")
    test_an_entry_refuses_a_publish_of_the_wrong_length_and_a_read_of_a_cell_not_present()
    print("test_an_entry_refuses_a_publish_of_the_wrong_length_and_a_read_of_a_cell_not_present: PASS")
    test_an_entry_restores_only_cells_of_its_pack_at_their_length()
    print("test_an_entry_restores_only_cells_of_its_pack_at_their_length: PASS")
    test_an_entry_counts_each_holders_holds_and_refuses_a_release_it_does_not_hold()
    print("test_an_entry_counts_each_holders_holds_and_refuses_a_release_it_does_not_hold: PASS")
    test_the_upstream_answers_a_range_outside_the_object_with_a_transport_error()
    print("test_the_upstream_answers_a_range_outside_the_object_with_a_transport_error: PASS")
    test_send_steps_scripted_twice_for_a_device_go_to_its_next_two_parts()
    print("test_send_steps_scripted_twice_for_a_device_go_to_its_next_two_parts: PASS")
    test_charges_and_responses_differ_in_any_field()
    print("test_charges_and_responses_differ_in_any_field: PASS")
    test_the_rig_says_when_a_wait_does_not_end_and_when_a_pack_has_no_entry()
    print("test_the_rig_says_when_a_wait_does_not_end_and_when_a_pack_has_no_entry: PASS")
