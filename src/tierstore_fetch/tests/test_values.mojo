# =============================================================================
# test_values.mojo: the value types of the engine's surface at their edges:
# a byte range's cells, a 16-byte id from bytes, the order of ids, devices
# and queued items, a degraded source's equality, how a wait's outcome and a
# range print, a queued item queued twice, and a cell past a plan.
#
# The Rust types get these from derives (`Ord`, `PartialEq`, `Debug`) and
# `TryFrom`; the Mojo ones are written out, so their arms are tested here.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_raises, assert_true

from tierstore_fetch import (
    ByteRange,
    ClassQueue,
    ClientId,
    DeviceRef,
    EngineConfig,
    Id16,
    ItemRef,
    Piece,
    PlanInput,
    Queued,
    Rank,
    WaitOutcome,
    piece_of,
    plan,
)
from tierstore_fetch.testing import MIB, degraded, drive


def test_a_range_has_no_cells_when_empty_past_64_bits_or_past_the_cell_limit() raises:
    """An empty range, one whose end does not fit in 64 bits, and one past
    UInt32.MAX cells have no cells; a range in the pack has its cells.
    Catches: a range past the limits taken as some cells of the pack."""
    assert_false(Bool(ByteRange(MIB, 0).cells()))
    assert_false(Bool(ByteRange(UInt64.MAX, 2).cells()))
    assert_false(Bool(ByteRange((UInt64(UInt32.MAX) + 1) * MIB, MIB).cells()))
    var run = ByteRange(MIB - 1, 2).cells().value()
    assert_equal(run.first, 0)
    assert_equal(run.count, 2)


def test_a_range_and_a_wait_outcome_print_as_the_tests_read_them() raises:
    """A range prints as `offset+len`; an outcome as `ready`, `eio(N)` or
    `lost`.
    Catches: an assertion message that names another range or outcome."""
    assert_equal(String(ByteRange(3, 4)), "3+4")
    assert_equal(String(WaitOutcome.ready()), "ready")
    assert_equal(String(WaitOutcome.eio(7)), "eio(7)")
    assert_equal(String(WaitOutcome.lost()), "lost")


def test_an_id_is_made_of_exactly_16_bytes_and_ordered_by_its_bytes() raises:
    """An id of 15 bytes is refused; ids order by their first eight bytes,
    then by the last eight.
    Catches: an id made of the wrong number of bytes, or an order that reads
    only one half."""
    var short = List[UInt8](length=15, fill=1)
    with assert_raises(contains="an id is 16 bytes, 15 given"):
        _ = Id16.from_bytes(short)
    assert_true(Id16(1, 9) < Id16(2, 0))
    assert_false(Id16(2, 0) < Id16(1, 9))
    assert_true(Id16(1, 1) < Id16(1, 2))


def test_devices_order_hot_first_then_by_node_then_by_drive() raises:
    """A hot device goes before any drive; then the node, then the drive
    decides, as the Rust `DeviceRef`'s order.
    Catches: an order that puts a drive before the hot device."""
    assert_true(DeviceRef.hot(9) < drive(1, 1))
    assert_false(drive(1, 1) < DeviceRef.hot(9))
    assert_true(drive(1, 9) < drive(2, 1))
    assert_true(drive(1, 1) < drive(1, 2))


def test_degraded_sources_differ_when_one_of_their_drives_differs() raises:
    """Two degraded reads of as many drives are the same source only when
    every drive is the same.
    Catches: a comparison that reads only how many drives a source has."""
    var a = degraded(1, [drive(2, 1), drive(3, 1)], 0, MIB)
    var b = degraded(1, [drive(2, 1), drive(3, 2)], 0, MIB)
    assert_true(a == degraded(1, [drive(2, 1), drive(3, 1)], 0, MIB))
    assert_true(a != b)


def test_items_of_one_fill_order_by_item_and_an_item_queued_twice_is_kept_once() raises:
    """Two items of one fill order by their item; a fill whose items name
    one item twice queues it once, as the last one said.
    Catches: an item that is picked twice, or picked with its stale size."""
    assert_true(ItemRef(1, 2) < ItemRef(1, 3))
    assert_false(ItemRef(1, 3) < ItemRef(1, 2))
    var q = ClassQueue(4)
    var first = Queued(ClientId(1), Rank(0), 0, 100, ItemRef(1, 0))
    var again = Queued(ClientId(1), Rank(0), 0, 200, ItemRef(1, 0))
    q.set_fill(1, [first, again])
    assert_equal(len(q), 1)
    var picked = q.pick(1000).value()
    assert_equal(picked.size, 200)
    assert_true(q.is_empty())


def test_a_cell_past_the_plan_is_in_no_piece() raises:
    """The cell after a plan's last piece is in no piece.
    Catches: a cell past the pack given the last piece."""
    var pieces = plan(EngineConfig(), PlanInput(4 * MIB, 32 * MIB, 0, 1), List[UInt32]())
    assert_true(len(pieces) > 0)
    assert_equal(pieces[len(pieces) - 1].end, 4)
    assert_false(Bool(piece_of(pieces, 4)))
    assert_equal(piece_of(pieces, 3).value(), len(pieces) - 1)


def test_a_cell_before_the_first_piece_of_a_list_is_in_no_piece() raises:
    """In a list of pieces that starts past cell 0, a cell before its first
    piece is in no piece.
    Catches: a cell given the first piece that ends after it, though the
    piece starts after it too."""
    var pieces: List[Piece] = [Piece(2, 4), Piece(4, 6)]
    assert_false(Bool(piece_of(pieces, 1)))
    assert_equal(piece_of(pieces, 2).value(), 0)
    assert_equal(piece_of(pieces, 5).value(), 1)


def main() raises:
    test_a_range_has_no_cells_when_empty_past_64_bits_or_past_the_cell_limit()
    print("test_a_range_has_no_cells_when_empty_past_64_bits_or_past_the_cell_limit: PASS")
    test_a_range_and_a_wait_outcome_print_as_the_tests_read_them()
    print("test_a_range_and_a_wait_outcome_print_as_the_tests_read_them: PASS")
    test_an_id_is_made_of_exactly_16_bytes_and_ordered_by_its_bytes()
    print("test_an_id_is_made_of_exactly_16_bytes_and_ordered_by_its_bytes: PASS")
    test_devices_order_hot_first_then_by_node_then_by_drive()
    print("test_devices_order_hot_first_then_by_node_then_by_drive: PASS")
    test_degraded_sources_differ_when_one_of_their_drives_differs()
    print("test_degraded_sources_differ_when_one_of_their_drives_differs: PASS")
    test_items_of_one_fill_order_by_item_and_an_item_queued_twice_is_kept_once()
    print("test_items_of_one_fill_order_by_item_and_an_item_queued_twice_is_kept_once: PASS")
    test_a_cell_past_the_plan_is_in_no_piece()
    print("test_a_cell_past_the_plan_is_in_no_piece: PASS")
    test_a_cell_before_the_first_piece_of_a_list_is_in_no_piece()
    print("test_a_cell_before_the_first_piece_of_a_list_is_in_no_piece: PASS")
