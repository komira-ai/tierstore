# =============================================================================
# test_entry.mojo: the engine's entry over a `PackEntry` of the cache's files:
# claims and gives them up, marks cells bad, holds, and answers "no" where the
# entry raises; its copies are one entry.
# =============================================================================

from std.memory import ArcPointer
from std.testing import assert_equal, assert_true

from runtime_paths import test_tmpdir
from tierstore_cache import CellState, EntryStore, HolderId, PackEntry, PackId, PackRoot
from tierstore_fetch import SETTLE_EXPIRE_BAD, SETTLE_RECHECK_FAILED, SETTLE_RECHECK_OK
from tierstore_fill import FillEntry


def _entry(name: String) raises -> ArcPointer[PackEntry]:
    var store = EntryStore(String(test_tmpdir(), "/", name))
    var root = PackRoot.etag(List[UInt8](length=16, fill=UInt8(1)))
    return ArcPointer[PackEntry](store.open(PackId(String("packs/e"), root^), 2 * 1048576 + 5))


def test_cells_are_claimed_given_up_and_marked_bad() raises:
    """A claim is won once; giving it up makes the cell absent again; a
    claimed cell marked bad is bad; a cell past the pack has no state and
    cannot be claimed. Catches: a claim that is won twice, and an error of
    the entry that reaches the engine."""
    var shared = _entry("fill_entry_cells")
    var entry = FillEntry(shared)
    assert_true(entry.cell_state(0).value() == CellState.ABSENT)
    assert_true(not entry.cell_state(3))
    assert_true(entry.claim(0))
    assert_true(not entry.claim(0))
    assert_true(entry.cell_state(0).value() == CellState.CLAIMED)
    entry.abandon(0)
    assert_true(entry.cell_state(0).value() == CellState.ABSENT)
    assert_true(entry.claim(1))
    entry.mark_bad(1)
    assert_true(entry.cell_state(1).value() == CellState.BAD)
    assert_true(not entry.claim(3))
    entry.abandon(3)
    entry.mark_bad(3)


def test_the_copies_of_an_entry_are_one_entry_and_hold_for_a_holder() raises:
    """A claim through one copy is seen by another; a hold is released once
    per hold, and a holder that holds nothing releases nothing; `settle`
    answers that no cell is in a state it names (no cell is `recheck`, and
    none is `bad` with no digest to fail). Catches: a copy that is another
    entry, and a release of a hold that was not made."""
    var shared = _entry("fill_entry_holds")
    var entry = FillEntry(shared)
    var copy = entry.copy()
    assert_true(copy.claim(2))
    assert_true(entry.cell_state(2).value() == CellState.CLAIMED)
    entry.hold(HolderId(7))
    assert_equal(shared[].holders(), 1)
    assert_true(copy.release(HolderId(7)))
    assert_true(not copy.release(HolderId(7)))
    assert_equal(shared[].holders(), 0)
    assert_true(not entry.settle(2, SETTLE_RECHECK_OK))
    assert_true(not entry.settle(2, SETTLE_RECHECK_FAILED))
    assert_true(not entry.settle(2, SETTLE_EXPIRE_BAD))


def main() raises:
    test_cells_are_claimed_given_up_and_marked_bad()
    test_the_copies_of_an_entry_are_one_entry_and_hold_for_a_holder()
