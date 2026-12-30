# =============================================================================
# test_plan.mojo: the part plan of one fill (plan.mojo) alone: which cells each
# part covers, for small and large packs, first touches at the start and in the
# middle, odd part sizes and cuts, plus the size helpers around it.
#
# The cases are the Rust release's crates/tierstore-fetch/tests/plan.rs, one
# for one, with the same expected values. No Rust test is left out.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_cache import CELL_BYTES
from tierstore_fetch import EngineConfig, Piece, PlanInput, cell_count, piece_of, plan, size_class

comptime MIB = UInt64(1) << 20


def _show(pieces: List[Piece]) raises -> String:
    var out = String()
    for i in range(len(pieces)):
        out += String(pieces[i].first) + ".." + String(pieces[i].end) + " "
    return out^


def _check(got: List[Piece], want: List[Tuple[Int, Int]]) raises:
    var expected = List[Piece]()
    for i in range(len(want)):
        expected.append(Piece(UInt32(want[i][0]), UInt32(want[i][1])))
    assert_equal(_show(got), _show(expected))


def _input(pack_cells: UInt64, part_cells: UInt64, first_touch: UInt32, touched: UInt32) raises -> PlanInput:
    return PlanInput(pack_cells * CELL_BYTES, part_cells * CELL_BYTES, first_touch, touched)


def _planned(input: PlanInput) raises -> List[Piece]:
    return plan(EngineConfig(), input, List[UInt32]())


def _planned_cut(input: PlanInput, cuts: List[UInt32]) raises -> List[Piece]:
    return plan(EngineConfig(), input, cuts)


def _count(size: UInt64) raises -> Int:
    var n = cell_count(size)
    return Int(n.value()) if n else -1


def _index(pieces: List[Piece], cell: UInt32) raises -> Int:
    var i = piece_of(pieces, cell)
    return i.value() if i else -1


def test_a_small_pack_is_the_touched_cells_then_the_rest_after_and_the_cells_before() raises:
    """A small pack takes the touched cells as the first piece, then one piece
    for the rest after them and one for the cells before them. Catches: a
    small pack planned with a ramp, or with its cells before the first touch
    left out."""
    _check(_planned(_input(20, 64, 5, 3)), [(0, 5), (5, 8), (8, 20)])


def test_a_small_pack_first_piece_is_at_least_two_cells() raises:
    """A first touch of one cell is widened to the minimum of two cells.
    Catches: a first piece shorter than two cells."""
    _check(_planned(_input(20, 64, 5, 1)), [(0, 5), (5, 7), (7, 20)])


def test_a_small_pack_first_piece_is_at_most_four_cells() raises:
    """A first touch of ten cells is cut to the maximum of four cells.
    Catches: a first piece longer than four cells."""
    _check(_planned(_input(20, 64, 5, 10)), [(0, 5), (5, 9), (9, 20)])


def test_a_small_pack_touched_at_the_start_has_no_piece_before_it() raises:
    """A first touch at cell 0 leaves no piece before it. Catches: an empty
    piece planned before cell 0."""
    _check(_planned(_input(20, 64, 0, 3)), [(0, 3), (3, 20)])


def test_a_small_pack_touched_at_the_end_has_no_piece_after_it() raises:
    """A first touch whose cells run past the end leaves no piece after it.
    Catches: an empty piece planned after the last cell, or a piece past the
    pack."""
    _check(_planned(_input(20, 64, 19, 3)), [(0, 19), (19, 20)])


def test_a_first_touch_past_the_end_of_the_pack_is_the_last_cell() raises:
    """A first touch beyond the pack is moved to the last cell. Catches: a
    plan that covers cells past the pack, or leaves the last cells out."""
    _check(_planned(_input(10, 64, 50, 3)), [(0, 9), (9, 10)])


def test_a_pack_of_exactly_the_small_pack_max_takes_no_ramp() raises:
    """A pack of exactly 32 MiB is small: no ramp. Catches: the small-pack
    limit off by one at the boundary."""
    _check(_planned(_input(32, 64, 0, 3)), [(0, 3), (3, 32)])


def test_a_pack_one_byte_over_the_small_pack_max_takes_the_ramp_trimmed_at_the_pack_end() raises:
    """One byte above 32 MiB is a large pack: the ramp starts, and the last
    piece is trimmed at the pack's end. Catches: the small-pack limit off by
    one, or a ramp piece that runs past the pack."""
    var i = _input(32, 64, 0, 3)
    i.pack_size += 1
    _check(_planned(i), [(0, 4), (4, 12), (12, 28), (28, 33)])


def test_a_large_pack_touched_at_offset_zero_ramps_4_8_16_32_then_4_and_then_whole_grid_parts() raises:
    """A large pack first touched at offset 0 ramps 4, 8, 16, 32 MiB, then
    4 MiB trimmed at the 64 MiB boundary, then whole grid parts, the last
    trimmed at the pack's end. Catches: a ramp that does not double, ignores
    the P/2 cap or is not trimmed at the grid boundary."""
    _check(
        _planned(_input(200, 64, 0, 3)),
        [(0, 4), (4, 12), (12, 28), (28, 60), (60, 64), (64, 128), (128, 192), (192, 200)],
    )


def test_a_large_pack_touched_mid_pack_ramps_to_the_grid_boundary_and_has_no_runt_after() raises:
    """A first touch mid-pack ramps to the next grid boundary with no runt
    after it; the cells before are whole grid parts plus the head of the first
    touch's grid part. Catches: a runt after the ramp, or cells before the
    first touch left out or cut off the grid."""
    _check(
        _planned(_input(300, 64, 100, 3)),
        [(0, 64), (64, 100), (100, 104), (104, 112), (112, 128), (128, 192), (192, 256), (256, 300)],
    )


def test_a_ramp_is_capped_at_half_a_part_and_trimmed_to_the_boundary() raises:
    """The ramp is capped at P/2 and its last piece is trimmed to the grid
    boundary. Catches: a ramp piece above half a part, or one that crosses
    the grid boundary."""
    _check(
        _planned(_input(130, 64, 65, 3)),
        [(0, 64), (64, 65), (65, 69), (69, 77), (77, 93), (93, 125), (125, 128), (128, 130)],
    )


def test_a_first_touch_on_a_grid_boundary_has_no_head_piece() raises:
    """A first touch on a grid boundary has no head piece before it in its own
    grid part. Catches: an empty head piece, or a head cut off the grid."""
    _check(
        _planned(_input(200, 64, 64, 3)),
        [(0, 64), (64, 68), (68, 76), (76, 92), (92, 124), (124, 128), (128, 192), (192, 200)],
    )


def test_a_part_size_of_32_mib_ramps_to_a_16_mib_cap_and_then_has_32_mib_parts() raises:
    """With P of 32 MiB the ramp is capped at 16 MiB and the grid parts are
    32 MiB. Catches: a ramp cap or a grid pitch that ignores the part size."""
    _check(
        _planned(_input(100, 32, 0, 3)),
        [(0, 4), (4, 12), (12, 28), (28, 32), (32, 64), (64, 96), (96, 100)],
    )


def test_a_ramp_in_the_last_grid_part_is_trimmed_at_the_pack_end() raises:
    """A ramp that fits in a short last grid part is trimmed at the pack's
    end. Catches: a ramp piece that runs past the pack."""
    _check(_planned(_input(70, 64, 66, 3)), [(0, 64), (64, 66), (66, 70)])


def test_a_part_size_smaller_than_a_cell_is_one_cell() raises:
    """A part size below one cell is one cell: every piece is a single cell.
    Catches: a zero part size that stalls the plan or divides by zero."""
    var i = _input(40, 1, 3, 3)
    i.part_size = 1000
    var got = _planned(i)
    assert_equal(len(got), 40)
    for c in range(40):
        assert_true(got[c] == Piece(UInt32(c), UInt32(c + 1)), "cell " + String(c))


def test_a_part_size_that_is_not_a_cell_multiple_is_rounded_down() raises:
    """A part size that is not a whole number of cells is rounded down: 64.5
    cells plans as 64. Catches: a part size that is not rounded down to
    cells."""
    var odd = _input(200, 64, 0, 3)
    odd.part_size += CELL_BYTES // 2
    assert_equal(_show(_planned(odd)), _show(_planned(_input(200, 64, 0, 3))))


def test_an_empty_pack_has_no_piece() raises:
    """A pack of no bytes has no piece. Catches: a piece planned for a pack
    without cells."""
    assert_equal(len(_planned(_input(0, 64, 0, 3))), 0)


def test_a_pack_of_one_byte_is_one_piece_of_one_cell() raises:
    """A pack of one byte is one piece of one cell. Catches: a partial cell
    left out of the plan."""
    var i = _input(0, 64, 0, 3)
    i.pack_size = 1
    _check(_planned(i), [(0, 1)])


def test_a_piece_counts_its_cells() raises:
    """Piece.cells is the number of cells of the piece. Catches: a cell count
    that is off by one."""
    assert_equal(Piece(4, 12).cells(), UInt32(8))
    assert_equal(Piece(7, 8).cells(), UInt32(1))


def test_pieces_are_sorted_disjoint_and_cover_every_cell_exactly_once() raises:
    """For many fixed inputs, small and large, the pieces are sorted,
    disjoint, non-empty and cover every cell exactly once. Catches: pieces
    that overlap, leave a gap or are unsorted."""
    var cells: List[UInt64] = [1, 2, 3, 31, 32, 33, 63, 64, 65, 100, 128, 129, 300, 513]
    var parts: List[UInt64] = [1, 2, 8, 32, 64]
    var touches: List[Tuple[Int, Int]] = [(0, 1), (0, 3), (1, 2), (31, 4), (64, 4), (100, 10), (5000, 3)]
    var runs = 0
    for a in range(len(cells)):
        for b in range(len(parts)):
            for t in range(len(touches)):
                var n = cells[a]
                var got = _planned(_input(n, parts[b], UInt32(touches[t][0]), UInt32(touches[t][1])))
                var label = "n=" + String(n) + " p=" + String(parts[b]) + " ft=" + String(touches[t][0])
                var next = UInt32(0)
                for k in range(len(got)):
                    assert_equal(got[k].first, next, label)
                    assert_true(got[k].cells() > 0, label)
                    next = got[k].end
                assert_equal(UInt64(next), n, label)
                runs += 1
    assert_equal(runs, 490)


def test_no_piece_of_a_large_pack_is_longer_than_the_part_size() raises:
    """For large packs, no piece is longer than one grid part. Catches: a
    piece that spans two grid parts."""
    var touches: List[Tuple[Int, Int]] = [(0, 3), (1, 2), (31, 4), (64, 4), (100, 10), (299, 1)]
    var parts: List[UInt64] = [2, 8, 32, 64]
    for b in range(len(parts)):
        for t in range(len(touches)):
            var got = _planned(_input(300, parts[b], UInt32(touches[t][0]), UInt32(touches[t][1])))
            var longest = UInt32(0)
            for k in range(len(got)):
                if got[k].cells() > longest:
                    longest = got[k].cells()
            assert_true(UInt64(longest) <= parts[b], "p=" + String(parts[b]) + " ft=" + String(touches[t][0]))


def test_a_cut_inside_a_piece_splits_it_there() raises:
    """Pieces are split at the cut cells only: a cut inside a piece splits
    it. Catches: a cut that is ignored."""
    var cuts: List[UInt32] = [5, 10, 15]
    _check(_planned_cut(_input(20, 64, 0, 4), cuts), [(0, 4), (4, 5), (5, 10), (10, 15), (15, 20)])


def test_cuts_on_piece_boundaries_or_outside_the_pack_change_nothing() raises:
    """A cut on a piece boundary, one past the pack, or at cell 0 changes
    nothing. Catches: an empty piece from a cut on a boundary, or a cut
    applied past the pack."""
    var cuts: List[UInt32] = [0, 4, 20, 99]
    _check(_planned_cut(_input(20, 64, 0, 4), cuts), [(0, 4), (4, 20)])


def test_cuts_split_the_ramp_and_the_grid_parts_of_a_large_pack() raises:
    """Cuts split the pieces of the ramp and of the grid parts of a large
    pack, and the result stays sorted and covering. Catches: a cut that only
    applies to small packs, or a result out of order."""
    var cuts: List[UInt32] = [6, 100]
    _check(
        _planned_cut(_input(130, 64, 0, 3), cuts),
        [(0, 4), (4, 6), (6, 12), (12, 28), (28, 60), (60, 64), (64, 100), (100, 128), (128, 130)],
    )


def test_no_piece_spans_a_cut_cell() raises:
    """With a cut every 3, 5 or 8 cells, every cut cell starts a piece, so no
    piece spans one. Catches: a part that crosses the extent of a block."""
    var everys: List[UInt32] = [3, 5, 8]
    for e in range(len(everys)):
        var every = everys[e]
        var cuts = List[UInt32]()
        for c in range(1, 150):
            if UInt32(c) % every == 0:
                cuts.append(UInt32(c))
        var got = _planned_cut(_input(150, 64, 70, 3), cuts)
        var next = UInt32(0)
        for k in range(len(got)):
            assert_equal(got[k].first, next)
            next = got[k].end
        assert_equal(next, UInt32(150))
        for k in range(len(cuts)):
            var i = _index(got, cuts[k])
            assert_true(i >= 0, "cut " + String(cuts[k]) + " has a piece")
            assert_equal(got[i].first, cuts[k], "every=" + String(every) + " cut=" + String(cuts[k]))


def test_cell_count_rounds_up_to_whole_cells() raises:
    """cell_count rounds up to whole cells and is 0 for 0 bytes. Catches: a
    count that rounds down."""
    assert_equal(_count(0), 0)
    assert_equal(_count(1), 1)
    assert_equal(_count(CELL_BYTES), 1)
    assert_equal(_count(CELL_BYTES + 1), 2)


def test_cell_count_beyond_u32_cells_is_none() raises:
    """cell_count is none above UInt32.MAX cells and exact at UInt32.MAX
    cells. Catches: a count that wraps past UInt32.MAX."""
    assert_equal(_count(UInt64(UInt32.MAX) * CELL_BYTES), 4_294_967_295)
    assert_equal(_count(UInt64(UInt32.MAX) * CELL_BYTES + 1), -1)
    assert_equal(_count(UInt64.MAX), -1)


def test_size_class_changes_at_32_mib_and_512_mib_exactly() raises:
    """The size class is 0 up to 32 MiB, 1 up to 512 MiB and 2 above, exact at
    each boundary. Catches: a size class off by one at its boundaries."""
    assert_equal(size_class(0), UInt8(0))
    assert_equal(size_class(32 * MIB), UInt8(0))
    assert_equal(size_class(32 * MIB + 1), UInt8(1))
    assert_equal(size_class(512 * MIB), UInt8(1))
    assert_equal(size_class(512 * MIB + 1), UInt8(2))
    assert_equal(size_class(UInt64.MAX), UInt8(2))


def _three() raises -> List[Piece]:
    var ps = List[Piece]()
    ps.append(Piece(0, 4))
    ps.append(Piece(4, 12))
    ps.append(Piece(12, 20))
    return ps^


def test_piece_of_finds_the_piece_of_first_and_last_cells() raises:
    """piece_of finds the piece holding a cell, at first and last cells of
    each piece. Catches: a piece lookup that is off by one."""
    var ps = _three()
    assert_equal(_index(ps, 0), 0)
    assert_equal(_index(ps, 3), 0)
    assert_equal(_index(ps, 4), 1)
    assert_equal(_index(ps, 11), 1)
    assert_equal(_index(ps, 12), 2)
    assert_equal(_index(ps, 19), 2)


def test_piece_of_past_the_end_or_in_an_empty_plan_is_none() raises:
    """piece_of is none past the end of the pack and for an empty plan.
    Catches: a lookup that answers the last piece for a cell past the pack."""
    var ps = _three()
    assert_equal(_index(ps, 20), -1)
    assert_equal(_index(ps, UInt32.MAX), -1)
    assert_equal(_index(List[Piece](), 0), -1)


def main() raises:
    test_a_small_pack_is_the_touched_cells_then_the_rest_after_and_the_cells_before()
    print("test_a_small_pack_is_the_touched_cells_then_the_rest_after_and_the_cells_before: PASS")
    test_a_small_pack_first_piece_is_at_least_two_cells()
    print("test_a_small_pack_first_piece_is_at_least_two_cells: PASS")
    test_a_small_pack_first_piece_is_at_most_four_cells()
    print("test_a_small_pack_first_piece_is_at_most_four_cells: PASS")
    test_a_small_pack_touched_at_the_start_has_no_piece_before_it()
    print("test_a_small_pack_touched_at_the_start_has_no_piece_before_it: PASS")
    test_a_small_pack_touched_at_the_end_has_no_piece_after_it()
    print("test_a_small_pack_touched_at_the_end_has_no_piece_after_it: PASS")
    test_a_first_touch_past_the_end_of_the_pack_is_the_last_cell()
    print("test_a_first_touch_past_the_end_of_the_pack_is_the_last_cell: PASS")
    test_a_pack_of_exactly_the_small_pack_max_takes_no_ramp()
    print("test_a_pack_of_exactly_the_small_pack_max_takes_no_ramp: PASS")
    test_a_pack_one_byte_over_the_small_pack_max_takes_the_ramp_trimmed_at_the_pack_end()
    print("test_a_pack_one_byte_over_the_small_pack_max_takes_the_ramp_trimmed_at_the_pack_end: PASS")
    test_a_large_pack_touched_at_offset_zero_ramps_4_8_16_32_then_4_and_then_whole_grid_parts()
    print("test_a_large_pack_touched_at_offset_zero_ramps_4_8_16_32_then_4_and_then_whole_grid_parts: PASS")
    test_a_large_pack_touched_mid_pack_ramps_to_the_grid_boundary_and_has_no_runt_after()
    print("test_a_large_pack_touched_mid_pack_ramps_to_the_grid_boundary_and_has_no_runt_after: PASS")
    test_a_ramp_is_capped_at_half_a_part_and_trimmed_to_the_boundary()
    print("test_a_ramp_is_capped_at_half_a_part_and_trimmed_to_the_boundary: PASS")
    test_a_first_touch_on_a_grid_boundary_has_no_head_piece()
    print("test_a_first_touch_on_a_grid_boundary_has_no_head_piece: PASS")
    test_a_part_size_of_32_mib_ramps_to_a_16_mib_cap_and_then_has_32_mib_parts()
    print("test_a_part_size_of_32_mib_ramps_to_a_16_mib_cap_and_then_has_32_mib_parts: PASS")
    test_a_ramp_in_the_last_grid_part_is_trimmed_at_the_pack_end()
    print("test_a_ramp_in_the_last_grid_part_is_trimmed_at_the_pack_end: PASS")
    test_a_part_size_smaller_than_a_cell_is_one_cell()
    print("test_a_part_size_smaller_than_a_cell_is_one_cell: PASS")
    test_a_part_size_that_is_not_a_cell_multiple_is_rounded_down()
    print("test_a_part_size_that_is_not_a_cell_multiple_is_rounded_down: PASS")
    test_an_empty_pack_has_no_piece()
    print("test_an_empty_pack_has_no_piece: PASS")
    test_a_pack_of_one_byte_is_one_piece_of_one_cell()
    print("test_a_pack_of_one_byte_is_one_piece_of_one_cell: PASS")
    test_a_piece_counts_its_cells()
    print("test_a_piece_counts_its_cells: PASS")
    test_pieces_are_sorted_disjoint_and_cover_every_cell_exactly_once()
    print("test_pieces_are_sorted_disjoint_and_cover_every_cell_exactly_once: PASS")
    test_no_piece_of_a_large_pack_is_longer_than_the_part_size()
    print("test_no_piece_of_a_large_pack_is_longer_than_the_part_size: PASS")
    test_a_cut_inside_a_piece_splits_it_there()
    print("test_a_cut_inside_a_piece_splits_it_there: PASS")
    test_cuts_on_piece_boundaries_or_outside_the_pack_change_nothing()
    print("test_cuts_on_piece_boundaries_or_outside_the_pack_change_nothing: PASS")
    test_cuts_split_the_ramp_and_the_grid_parts_of_a_large_pack()
    print("test_cuts_split_the_ramp_and_the_grid_parts_of_a_large_pack: PASS")
    test_no_piece_spans_a_cut_cell()
    print("test_no_piece_spans_a_cut_cell: PASS")
    test_cell_count_rounds_up_to_whole_cells()
    print("test_cell_count_rounds_up_to_whole_cells: PASS")
    test_cell_count_beyond_u32_cells_is_none()
    print("test_cell_count_beyond_u32_cells_is_none: PASS")
    test_size_class_changes_at_32_mib_and_512_mib_exactly()
    print("test_size_class_changes_at_32_mib_and_512_mib_exactly: PASS")
    test_piece_of_finds_the_piece_of_first_and_last_cells()
    print("test_piece_of_finds_the_piece_of_first_and_last_cells: PASS")
    test_piece_of_past_the_end_or_in_an_empty_plan_is_none()
    print("test_piece_of_past_the_end_or_in_an_empty_plan_is_none: PASS")
