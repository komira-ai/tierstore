# =============================================================================
# test_cell_sets.mojo: the cell byte, its transitions, and the cell sets.
#
# Proves that every state has its number and name, that a cell byte holds the
# state in its low bits and `durable` in bit 7, that only `present` (durable
# or not) is servable, that a byte with any of bits 3 to 6 set has no state
# and is never served or moved, that each transition succeeds only from its
# predecessor and sets, keeps or clears `durable` as the Rust release's table
# says, that a `CellSet` holds the cells of its pack only, that `runs_of`
# cuts cells into their maximal runs, and how sets, runs and bytes are
# written.
#
# Ports the CellSet, runs_of and cell-count tests of
# crates/tierstore-journal/tests/format.rs and the cell byte and transition
# tests of crates/tierstore-fetch-api/tests/cell.rs.
#
# Catches: a state whose number changes; bits 3 to 6 read as part of a state
# or served as present; a transition that succeeds from a state other than
# its predecessor; `DURABLE` that fails to set the bit, an eviction abort
# that drops it, or any other transition that keeps it; a settle that maps to
# the wrong transition; a cell set that keeps a cell outside its pack, accepts
# a bitmap of the wrong length or with a bit past the last cell; runs split
# or merged wrongly; a set, run or byte written in another form.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache import (
    DURABLE_BIT,
    CellByte,
    CellRun,
    CellSet,
    CellState,
    Settle,
    Transition,
    journal_cells,
    runs_of,
)


def _states() -> List[CellState]:
    """The six states in number order."""
    var out = List[CellState]()
    out.append(CellState.ABSENT)
    out.append(CellState.CLAIMED)
    out.append(CellState.PRESENT)
    out.append(CellState.RECHECK)
    out.append(CellState.EVICTING)
    out.append(CellState.BAD)
    return out^


def _transitions() -> List[Transition]:
    """Every transition, in the order of `_names`, `_from` and `_to`."""
    var out = List[Transition]()
    out.append(Transition.CLAIM)
    out.append(Transition.ABANDON)
    out.append(Transition.PUBLISH)
    out.append(Transition.MARK_BAD)
    out.append(Transition.DURABLE)
    out.append(Transition.BEGIN_EVICT)
    out.append(Transition.ABORT_EVICT)
    out.append(Transition.FINISH_EVICT)
    out.append(Transition.RECHECK_OK)
    out.append(Transition.RECHECK_FAILED)
    out.append(Transition.EXPIRE_BAD)
    return out^


def _names() -> List[String]:
    var out = List[String]()
    out.append("claim")
    out.append("abandon")
    out.append("publish")
    out.append("mark_bad")
    out.append("durable")
    out.append("begin_evict")
    out.append("abort_evict")
    out.append("finish_evict")
    out.append("recheck_ok")
    out.append("recheck_failed")
    out.append("expire_bad")
    return out^


def _from() -> List[CellState]:
    """The state each transition (in `_transitions` order) starts from."""
    var out = List[CellState]()
    out.append(CellState.ABSENT)
    out.append(CellState.CLAIMED)
    out.append(CellState.CLAIMED)
    out.append(CellState.CLAIMED)
    out.append(CellState.PRESENT)
    out.append(CellState.PRESENT)
    out.append(CellState.EVICTING)
    out.append(CellState.EVICTING)
    out.append(CellState.RECHECK)
    out.append(CellState.RECHECK)
    out.append(CellState.BAD)
    return out^


def _to() -> List[CellState]:
    """The state each transition (in `_transitions` order) ends in."""
    var out = List[CellState]()
    out.append(CellState.CLAIMED)
    out.append(CellState.ABSENT)
    out.append(CellState.PRESENT)
    out.append(CellState.BAD)
    out.append(CellState.PRESENT)
    out.append(CellState.EVICTING)
    out.append(CellState.PRESENT)
    out.append(CellState.ABSENT)
    out.append(CellState.PRESENT)
    out.append(CellState.ABSENT)
    out.append(CellState.ABSENT)
    return out^


def _expected_durable(index: Int, before: Bool) -> Bool:
    """The durable bit after transition number `index` of `_transitions`:
    DURABLE sets it, BEGIN_EVICT and ABORT_EVICT keep it, the rest clear it."""
    if index == 4:
        return True
    if index == 5 or index == 6:
        return before
    return False


def _assert_some(got: Optional[CellByte], want: CellByte, what: String) raises:
    assert_true(Bool(got), String(what, ": no byte, wanted ", want))
    assert_true(got.value() == want, String(what, ": got ", got.value(), ", wanted ", want))


def _assert_none(got: Optional[CellByte], what: String) raises:
    if got:
        assert_true(False, String(what, ": got ", got.value(), ", wanted no byte"))


def _assert_no_state(b: CellByte, what: String) raises:
    var state = b.state()
    if state:
        assert_true(False, String(what, ": has the state ", state.value()))


def _assert_state(b: CellByte, want: CellState, what: String) raises:
    var state = b.state()
    assert_true(Bool(state), String(what, ": has no state, wanted ", want))
    assert_true(state.value() == want, String(what, ": state ", state.value(), ", wanted ", want))


def _assert_members(got: List[UInt32], want: List[UInt32], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": number of cells"))
    for i in range(len(want)):
        assert_equal(got[i], want[i], String(what, ": cell number ", i))


def _assert_bytes(got: List[UInt8], want: List[UInt8], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": length"))
    for i in range(len(want)):
        assert_equal(got[i], want[i], String(what, ": byte ", i))


def _assert_runs(got: List[CellRun], want: List[CellRun], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": number of runs"))
    for i in range(len(want)):
        assert_true(got[i] == want[i], String(what, ": run ", i, " is ", got[i], ", wanted ", want[i]))


def _assert_cells(got: Optional[UInt32], want: Optional[UInt32], what: String) raises:
    assert_equal(Bool(got), Bool(want), String(what, ": whether a count exists"))
    if want:
        assert_equal(got.value(), want.value(), String(what, ": count"))


def _set(cells: UInt32, members: List[UInt32]) -> CellSet:
    var s = CellSet(cells)
    for i in range(len(members)):
        s.insert(members[i])
    return s^


def _list(*cells: UInt32) -> List[UInt32]:
    var out = List[UInt32]()
    for i in range(len(cells)):
        out.append(cells[i])
    return out^


def _run(first: UInt32, count: UInt32) -> CellRun:
    return CellRun(first, count)


def test_the_states_have_the_rust_releases_numbers_and_names() raises:
    """Each state is the Rust release's number and is written by its name, so
    a log or a metric of either release names the same state, `recheck` (3)
    and `evicting` (4) included."""
    var states = _states()
    var names = List[String]()
    names.append("absent")
    names.append("claimed")
    names.append("present")
    names.append("recheck")
    names.append("evicting")
    names.append("bad")
    var numbers = List[UInt8]()
    numbers.append(UInt8(0))
    numbers.append(UInt8(1))
    numbers.append(UInt8(2))
    numbers.append(UInt8(3))
    numbers.append(UInt8(4))
    numbers.append(UInt8(5))
    for i in range(len(states)):
        assert_equal(states[i].bits(), numbers[i], String("the number of ", names[i]))
        assert_equal(String(states[i]), names[i], String("the name of state ", i))
        for j in range(len(states)):
            assert_equal(states[i] == states[j], i == j, String("equality of states ", i, " and ", j))
            assert_equal(states[i] != states[j], i != j, String("inequality of states ", i, " and ", j))
    assert_equal(CellState.RECHECK.bits(), UInt8(3))
    assert_equal(CellState.EVICTING.bits(), UInt8(4))


def test_a_cell_byte_holds_the_state_in_the_low_bits_and_durable_in_bit_seven() raises:
    """`CellByte.of` puts the state's number in the low bits and `durable` in
    bit 7, and `state` and `durable` read them back, for every state."""
    assert_equal(DURABLE_BIT, UInt8(0x80))
    var states = _states()
    for i in range(len(states)):
        var s = states[i]
        var clean = CellByte.of(s, False)
        var durable = CellByte.of(s, True)
        assert_equal(clean.value, s.bits(), String(s, ": clean byte"))
        assert_equal(durable.value, s.bits() | UInt8(0x80), String(s, ": durable byte"))
        _assert_state(clean, s, String(s, ": clean"))
        _assert_state(durable, s, String(s, ": durable"))
        assert_false(clean.durable(), String(s, ": clean reads as durable"))
        assert_true(durable.durable(), String(s, ": durable reads as clean"))
        assert_true(CellByte(s.bits()) == clean, String(s, ": the byte of the number"))
        assert_false(clean == durable, String(s, ": clean equals durable"))


def test_a_byte_whose_state_bits_are_six_or_seven_has_no_state() raises:
    """The numbers 6 and 7, with or without `durable`, and wider values, name
    no state."""
    var values = List[UInt8]()
    values.append(UInt8(6))
    values.append(UInt8(7))
    values.append(UInt8(0x86))
    values.append(UInt8(0x87))
    values.append(UInt8(0x0E))
    values.append(UInt8(0xFF))
    for i in range(len(values)):
        _assert_no_state(CellByte(values[i]), String("byte ", Int(values[i])))


def test_a_byte_with_any_of_bits_three_to_six_set_has_no_state() raises:
    """A state byte with bit 3, 4, 5 or 6 also set is no state, so it is not
    read as one of the states below it, and no claim moves it."""
    var states = _states()
    for bit in range(3, 7):
        for i in range(len(states)):
            for d in range(2):
                var b = CellByte(CellByte.of(states[i], d == 1).value | (UInt8(1) << UInt8(bit)))
                var what = String("state ", states[i], " durable ", d, " bit ", bit)
                _assert_no_state(b, what)
                assert_false(b.servable(), String(what, ": served"))
                _assert_none(Transition.CLAIM.apply(b), String(what, ": claim"))


def test_only_present_with_or_without_durable_is_servable() raises:
    """Over every byte value, exactly 0x02 and 0x82 are servable."""
    for v in range(256):
        var b = CellByte(UInt8(v))
        assert_equal(b.servable(), v == 2 or v == 0x82, String("servable of byte ", v))


def test_a_present_byte_with_a_reserved_bit_set_is_not_servable() raises:
    """`present` with any of bits 3 to 6 set has no state and is not served,
    durable or not."""
    for bit in range(3, 7):
        var b = CellByte(CellState.PRESENT.bits() | (UInt8(1) << UInt8(bit)))
        var what = String("bit ", bit)
        _assert_no_state(b, what)
        assert_false(b.servable(), String(what, ": clean served"))
        assert_false(CellByte(b.value | DURABLE_BIT).servable(), String(what, ": durable served"))


def test_present_is_servable_durable_or_not_and_no_other_state_is() raises:
    """Of the six states only `present` is servable, with either durable bit."""
    var states = _states()
    for i in range(len(states)):
        for d in range(2):
            assert_equal(
                CellByte.of(states[i], d == 1).servable(),
                states[i] == CellState.PRESENT,
                String("servable of ", states[i], " durable ", d),
            )


def test_a_cell_byte_is_written_as_its_state_with_durable_or_as_hex() raises:
    """A byte is written as its state, `+durable` after it when the bit is
    set, and as hex when it has no state."""
    assert_equal(String(CellByte.of(CellState.ABSENT, False)), "absent")
    assert_equal(String(CellByte.of(CellState.PRESENT, True)), "present+durable")
    assert_equal(String(CellByte.of(CellState.RECHECK, False)), "recheck")
    assert_equal(String(CellByte.of(CellState.EVICTING, True)), "evicting+durable")
    assert_equal(String(CellByte(UInt8(0x86))), "0x86")
    assert_equal(String(CellByte(UInt8(0x06))), "0x06")


def test_each_transition_names_its_predecessor_and_successor_as_the_state_table_says() raises:
    """Each transition's `source` and `target` are the state table's."""
    var ts = _transitions()
    var names = _names()
    var from_ = _from()
    var to = _to()
    assert_equal(len(ts), 11, "the number of transitions")
    for i in range(len(ts)):
        assert_true(ts[i].source() == from_[i], String(names[i], ": source is ", ts[i].source()))
        assert_true(ts[i].target() == to[i], String(names[i], ": target is ", ts[i].target()))
        for j in range(len(ts)):
            assert_equal(ts[i] == ts[j], i == j, String(names[i], " equals ", names[j]))


def test_a_transition_succeeds_only_from_its_predecessor_for_every_state_and_durable_bit() raises:
    """Over every transition, state and durable bit, the transition moves the
    byte only from its source state and gives the target with the durable
    bit the table says; from any other state it gives nothing."""
    var ts = _transitions()
    var names = _names()
    var from_ = _from()
    var to = _to()
    var states = _states()
    for i in range(len(ts)):
        for k in range(len(states)):
            for d in range(2):
                var before = d == 1
                var what = String(names[i], " on ", states[k], " durable ", d)
                var got = ts[i].apply(CellByte.of(states[k], before))
                if states[k] == from_[i]:
                    _assert_some(got, CellByte.of(to[i], _expected_durable(i, before)), what)
                else:
                    _assert_none(got, what)


def test_no_transition_applies_to_a_byte_with_no_state() raises:
    """No transition moves the bytes 6 and 7, durable or not."""
    var ts = _transitions()
    var names = _names()
    var values = List[UInt8]()
    values.append(UInt8(6))
    values.append(UInt8(7))
    values.append(UInt8(0x86))
    values.append(UInt8(0x87))
    for i in range(len(ts)):
        for k in range(len(values)):
            _assert_none(ts[i].apply(CellByte(values[k])), String(names[i], " on byte ", Int(values[k])))


def test_durable_sets_the_bit_and_is_idempotent() raises:
    """`DURABLE` on a present cell sets the bit; on a durable one it gives
    the same byte again."""
    var present = CellByte.of(CellState.PRESENT, False)
    var durable = Transition.DURABLE.apply(present)
    _assert_some(durable, CellByte.of(CellState.PRESENT, True), "durable on a clean present cell")
    _assert_some(
        Transition.DURABLE.apply(durable.value()),
        CellByte.of(CellState.PRESENT, True),
        "durable on a durable cell",
    )


def test_an_aborted_eviction_returns_a_durable_cell_as_durable_and_a_clean_one_as_clean() raises:
    """BEGIN_EVICT keeps the durable bit through `evicting` (0x04 or 0x84)
    and ABORT_EVICT gives back the byte the cell had before."""
    for d in range(2):
        var present = CellByte.of(CellState.PRESENT, d == 1)
        var what = String("durable ", d)
        var evicting = Transition.BEGIN_EVICT.apply(present)
        _assert_some(evicting, CellByte.of(CellState.EVICTING, d == 1), String(what, ": begin"))
        assert_equal(evicting.value().value, UInt8(0x84) if d == 1 else UInt8(0x04), String(what, ": evicting byte"))
        _assert_some(Transition.ABORT_EVICT.apply(evicting.value()), present, String(what, ": abort"))


def test_a_finished_eviction_and_every_other_settle_leave_no_durable_bit() raises:
    """FINISH_EVICT, RECHECK_OK and PUBLISH give a byte without the durable
    bit even from a byte that has it."""
    _assert_some(
        Transition.FINISH_EVICT.apply(CellByte.of(CellState.EVICTING, True)),
        CellByte.of(CellState.ABSENT, False),
        "finish evict",
    )
    _assert_some(
        Transition.RECHECK_OK.apply(CellByte.of(CellState.RECHECK, True)),
        CellByte.of(CellState.PRESENT, False),
        "recheck ok",
    )
    _assert_some(
        Transition.PUBLISH.apply(CellByte.of(CellState.CLAIMED, True)),
        CellByte.of(CellState.PRESENT, False),
        "publish",
    )


def test_a_cell_walks_its_whole_life_one_cas_at_a_time() raises:
    """A cell goes absent, claimed, present, durable, evicting, present,
    evicting, absent, then through bad back to absent, each step taken from
    the byte the last one gave; a second claim of a claimed cell gives
    nothing and an abandon frees it."""
    var b = CellByte.of(CellState.ABSENT, False)
    var steps = List[Transition]()
    steps.append(Transition.CLAIM)
    steps.append(Transition.PUBLISH)
    steps.append(Transition.DURABLE)
    steps.append(Transition.BEGIN_EVICT)
    steps.append(Transition.ABORT_EVICT)
    steps.append(Transition.BEGIN_EVICT)
    steps.append(Transition.FINISH_EVICT)
    for i in range(len(steps)):
        var moved = steps[i].apply(b)
        assert_true(Bool(moved), String("step ", i, " from ", b))
        b = moved.value()
    _assert_some(Optional[CellByte](b), CellByte.of(CellState.ABSENT, False), "after the eviction")
    b = Transition.CLAIM.apply(b).value()
    b = Transition.MARK_BAD.apply(b).value()
    b = Transition.EXPIRE_BAD.apply(b).value()
    _assert_some(Optional[CellByte](b), CellByte.of(CellState.ABSENT, False), "after the bad cell expired")
    b = Transition.CLAIM.apply(b).value()
    _assert_none(Transition.CLAIM.apply(b), "a second claim")
    _assert_some(Transition.ABANDON.apply(b), CellByte.of(CellState.ABSENT, False), "abandon")


def test_settles_map_to_their_transitions() raises:
    """Each settle of a recheck or bad cell is its transition."""
    assert_true(Settle.RECHECK_OK.transition() == Transition.RECHECK_OK, "recheck ok")
    assert_true(Settle.RECHECK_FAILED.transition() == Transition.RECHECK_FAILED, "recheck failed")
    assert_true(Settle.EXPIRE_BAD.transition() == Transition.EXPIRE_BAD, "expire bad")


def test_no_transition_starts_from_a_byte_with_a_reserved_bit_set() raises:
    """Each transition moves the byte of its source state and none that has
    any of bits 3 to 6 also set."""
    var ts = _transitions()
    var names = _names()
    for i in range(len(ts)):
        var from_byte = CellByte.of(ts[i].source(), False)
        assert_true(Bool(ts[i].apply(from_byte)), String(names[i], ": its own source"))
        for bit in range(3, 7):
            _assert_none(
                ts[i].apply(CellByte(from_byte.value | (UInt8(1) << UInt8(bit)))),
                String(names[i], " with bit ", bit),
            )


def test_a_pack_has_one_cell_per_mib_rounded_up() raises:
    """The cells of a size are the size in MiB rounded up, none past the
    32-bit cell numbers."""
    var max_cells = UInt64(0xFFFFFFFF)
    _assert_cells(journal_cells(UInt64(0)), Optional[UInt32](UInt32(0)), "empty")
    _assert_cells(journal_cells(UInt64(1)), Optional[UInt32](UInt32(1)), "one byte")
    _assert_cells(journal_cells(UInt64(1) << 20), Optional[UInt32](UInt32(1)), "one MiB")
    _assert_cells(journal_cells((UInt64(1) << 20) + 1), Optional[UInt32](UInt32(2)), "one MiB and a byte")
    _assert_cells(journal_cells(max_cells << 20), Optional[UInt32](UInt32(0xFFFFFFFF)), "the most cells")
    _assert_cells(journal_cells((max_cells << 20) + 1), Optional[UInt32](), "one byte past the most cells")


def test_a_cell_set_holds_the_cells_of_its_pack_only() raises:
    """A set of 10 cells keeps the members inside the pack and ignores the
    others, counts, removes, and round-trips through its bits."""
    var s = CellSet(UInt32(10))
    assert_true(s.is_empty(), "a new set is empty")
    assert_equal(s.cell_count(), UInt32(10), "cells of the pack")
    assert_equal(len(s.bits()), 2, "bytes of the bitmap")
    s.insert(UInt32(0))
    s.insert(UInt32(3))
    s.insert(UInt32(9))
    s.insert(UInt32(10))
    s.insert(UInt32(400))
    _assert_members(s.members(), _list(UInt32(0), UInt32(3), UInt32(9)), "members after the inserts")
    assert_equal(s.count(), UInt32(3), "count after the inserts")
    assert_true(s.contains(UInt32(9)), "contains 9")
    assert_false(s.contains(UInt32(10)), "contains 10 outside the pack")
    assert_false(s.contains(UInt32(400)), "contains 400 outside the pack")
    assert_false(s.contains(UInt32(1)), "contains 1")
    s.remove(UInt32(3))
    s.remove(UInt32(10))
    _assert_members(s.members(), _list(UInt32(0), UInt32(9)), "members after the removes")
    assert_false(s.is_empty(), "a set of two is not empty")
    var bits = s.bits()
    var back = CellSet.from_bits(UInt32(10), Span(bits))
    assert_true(Bool(back), "from_bits of the set's own bits")
    assert_true(back.value() == s, "the set read back from its bits")


def test_a_cell_set_reads_only_bits_of_its_pack() raises:
    """`from_bits` refuses a bitmap of the wrong length and one with a bit
    past the last cell, takes a full one, and an empty pack."""
    var short = List[UInt8](length=1, fill=UInt8(0))
    assert_false(Bool(CellSet.from_bits(UInt32(10), Span(short))), "too short")
    var past = List[UInt8](length=2, fill=UInt8(0))
    past[1] = UInt8(4)
    assert_false(Bool(CellSet.from_bits(UInt32(10), Span(past))), "bit 10 of 10 cells")
    var long = List[UInt8](length=3, fill=UInt8(0))
    assert_false(Bool(CellSet.from_bits(UInt32(10), Span(long))), "too long")
    var last = List[UInt8](length=2, fill=UInt8(0))
    last[1] = UInt8(2)
    var ok = CellSet.from_bits(UInt32(10), Span(last))
    assert_true(Bool(ok), "bit 9 of 10 cells")
    _assert_members(ok.value().members(), _list(UInt32(9)), "bit 9 of 10 cells")
    var full = List[UInt8](length=2, fill=UInt8(0xFF))
    var every = CellSet.from_bits(UInt32(16), Span(full))
    assert_true(Bool(every), "sixteen bits of 16 cells")
    assert_equal(every.value().count(), UInt32(16), "cells of a full set")
    var nothing = List[UInt8]()
    var empty = CellSet.from_bits(UInt32(0), Span(nothing))
    assert_true(Bool(empty), "a pack of no cells")
    assert_true(empty.value() == CellSet(UInt32(0)), "a pack of no cells is the empty set")
    assert_equal(CellSet.bytes_for(UInt32(17)), 3, "bytes for 17 cells")
    assert_equal(CellSet.bytes_for(UInt32(16)), 2, "bytes for 16 cells")
    assert_equal(CellSet.bytes_for(UInt32(0)), 0, "bytes for no cells")


def test_a_cell_set_keeps_its_members_in_bits_of_the_documented_layout() raises:
    """Cell `n` is bit `n % 8` of byte `n / 8`, and sets of the same members
    are equal while sets of other members or of other packs are not."""
    var s = _set(UInt32(17), _list(UInt32(0), UInt32(9), UInt32(16)))
    var want = List[UInt8]()
    want.append(UInt8(1))
    want.append(UInt8(2))
    want.append(UInt8(1))
    _assert_bytes(s.bits(), want, "bits of {0, 9, 16}")
    assert_true(s == _set(UInt32(17), _list(UInt32(16), UInt32(0), UInt32(9))), "the same members")
    assert_false(s == _set(UInt32(17), _list(UInt32(0), UInt32(9))), "other members")
    assert_false(
        _set(UInt32(10), _list(UInt32(1))) == _set(UInt32(11), _list(UInt32(1))), "other packs"
    )


def test_a_set_and_a_run_are_written_as_their_cells() raises:
    """A set is written `{0, 3, 9}`, a run `first+count`, and a run's end is
    its first cell plus its count, past the 32-bit range when it reaches it."""
    assert_equal(String(_set(UInt32(10), _list(UInt32(0), UInt32(3), UInt32(9)))), "{0, 3, 9}")
    assert_equal(String(CellRun(UInt32(1), UInt32(2))), "1+2")
    assert_equal(CellRun(UInt32(1), UInt32(2)).end(), UInt64(3))
    assert_equal(CellRun(UInt32(0xFFFFFFFE), UInt32(2)).end(), UInt64(1) << 32)
    assert_true(CellRun(UInt32(1), UInt32(2)) == CellRun(UInt32(1), UInt32(2)), "equal runs")
    assert_false(CellRun(UInt32(1), UInt32(2)) == CellRun(UInt32(1), UInt32(3)), "runs of other counts")
    assert_false(CellRun(UInt32(1), UInt32(2)) == CellRun(UInt32(2), UInt32(2)), "runs of other firsts")


def test_runs_are_the_maximal_sequences_of_consecutive_cells() raises:
    """`runs_of` gives one run per maximal sequence of consecutive cells, a
    repeat joins its run, descending cells are separate runs, and the last
    cell number does not wrap."""
    var none = List[CellRun]()
    _assert_runs(runs_of(List[UInt32]()), none, "no cells")
    var one = List[CellRun]()
    one.append(_run(UInt32(4), UInt32(1)))
    _assert_runs(runs_of(_list(UInt32(4))), one, "one cell")
    var three = List[CellRun]()
    three.append(_run(UInt32(0), UInt32(3)))
    three.append(_run(UInt32(5), UInt32(2)))
    three.append(_run(UInt32(9), UInt32(1)))
    _assert_runs(
        runs_of(_list(UInt32(0), UInt32(1), UInt32(2), UInt32(5), UInt32(6), UInt32(9))),
        three,
        "three runs",
    )
    var joined = List[CellRun]()
    joined.append(_run(UInt32(1), UInt32(2)))
    _assert_runs(runs_of(_list(UInt32(1), UInt32(1), UInt32(2), UInt32(2))), joined, "a repeat joins its run")
    var top = List[CellRun]()
    top.append(_run(UInt32(0xFFFFFFFE), UInt32(2)))
    _assert_runs(runs_of(_list(UInt32(0xFFFFFFFE), UInt32(0xFFFFFFFF))), top, "the last cells")
    var down = List[CellRun]()
    down.append(_run(UInt32(3), UInt32(1)))
    down.append(_run(UInt32(1), UInt32(1)))
    _assert_runs(runs_of(_list(UInt32(3), UInt32(1))), down, "descending cells are separate runs")


def main() raises:
    test_the_states_have_the_rust_releases_numbers_and_names()
    test_a_cell_byte_holds_the_state_in_the_low_bits_and_durable_in_bit_seven()
    test_a_byte_whose_state_bits_are_six_or_seven_has_no_state()
    test_a_byte_with_any_of_bits_three_to_six_set_has_no_state()
    test_only_present_with_or_without_durable_is_servable()
    test_a_present_byte_with_a_reserved_bit_set_is_not_servable()
    test_present_is_servable_durable_or_not_and_no_other_state_is()
    test_a_cell_byte_is_written_as_its_state_with_durable_or_as_hex()
    test_each_transition_names_its_predecessor_and_successor_as_the_state_table_says()
    test_a_transition_succeeds_only_from_its_predecessor_for_every_state_and_durable_bit()
    test_no_transition_applies_to_a_byte_with_no_state()
    test_durable_sets_the_bit_and_is_idempotent()
    test_an_aborted_eviction_returns_a_durable_cell_as_durable_and_a_clean_one_as_clean()
    test_a_finished_eviction_and_every_other_settle_leave_no_durable_bit()
    test_a_cell_walks_its_whole_life_one_cas_at_a_time()
    test_settles_map_to_their_transitions()
    test_no_transition_starts_from_a_byte_with_a_reserved_bit_set()
    test_a_pack_has_one_cell_per_mib_rounded_up()
    test_a_cell_set_holds_the_cells_of_its_pack_only()
    test_a_cell_set_reads_only_bits_of_its_pack()
    test_a_cell_set_keeps_its_members_in_bits_of_the_documented_layout()
    test_a_set_and_a_run_are_written_as_their_cells()
    test_runs_are_the_maximal_sequences_of_consecutive_cells()
    print("test_cell_sets: PASS")
