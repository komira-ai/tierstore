# =============================================================================
# test_queue.mojo: the queue of one class (queue.mojo) alone: deficit round
# robin across clients with a quantum in bytes, oldest client first,
# (rank, offset) order within a client, replacing a fill's items, and the
# active-pack window.
#
# The cases are the Rust release's crates/tierstore-fetch/tests/queue.rs, one
# for one, with the same expected values. No Rust test is left out.
# =============================================================================

from std.testing import assert_equal, assert_true

from tierstore_fetch import ClassQueue, ClientId, ItemRef, Queued, Rank

comptime A = ClientId(1)
comptime B = ClientId(2)


def _item(client: ClientId, rank: UInt32, offset: UInt64, size: UInt64, fill: UInt64, n: UInt64) raises -> Queued:
    return Queued(client, Rank(rank), offset, size, ItemRef(fill, n))


def _one(item: Queued) raises -> List[Queued]:
    var out = List[Queued]()
    out.append(item)
    return out^


def _items(client: ClientId, fill: UInt64, count: UInt64, size: UInt64) raises -> List[Queued]:
    """Items `0..count` of `fill` for `client`, all of `size` bytes, at rank 0,
    offsets in item order."""
    var out = List[Queued]()
    for i in range(Int(count)):
        var n = UInt64(i)
        out.append(_item(client, 0, n * 100, size, fill, n))
    return out^


def _activate(mut q: ClassQueue, first: UInt64, count: UInt64) raises:
    for i in range(Int(count)):
        q.activate(first + UInt64(i))


def _drain(mut q: ClassQueue, quantum: UInt64) raises -> List[Queued]:
    """Picks until nothing is left."""
    var out = List[Queued]()
    while True:
        var p = q.pick(quantum)
        if not p:
            break
        out.append(p.value())
    return out^


def _show(picks: List[Queued]) raises -> String:
    """Each pick as `client/fill/item`."""
    var out = String()
    for i in range(len(picks)):
        out += String(picks[i].client.value) + "/" + String(picks[i].what.fill) + "/" + String(picks[i].what.item) + " "
    return out^


def _clients(picks: List[Queued]) raises -> String:
    var out = String()
    for i in range(len(picks)):
        out += String(picks[i].client.value) + " "
    return out^


def test_two_clients_with_equal_items_alternate() raises:
    """Two clients with equal-size items at equal rank alternate A, B, A, B.
    Catches: clients that do not alternate at equal size."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(A, 1, 3, 4))
    q.set_fill(2, _items(B, 2, 3, 4))
    var picks = _drain(q, 4)
    assert_equal(_clients(picks), "1 2 1 2 1 2 ")
    assert_true(q.is_empty())


def test_a_client_with_quarter_quantum_items_gets_four_picks_per_turn() raises:
    """The quantum is in bytes: a client with items of a quarter of the quantum
    gets four picks per turn. Catches: a quantum counted in items instead of
    bytes."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(A, 1, 8, 1))
    q.set_fill(2, _items(B, 2, 2, 4))
    var picks = _drain(q, 4)
    assert_equal(_clients(picks), "1 1 1 1 2 1 1 1 1 2 ")


def test_an_item_larger_than_the_quantum_is_picked_after_enough_rounds() raises:
    """An item larger than the quantum is picked after enough rounds, and a
    small item of another client goes first meanwhile. Catches: an item
    larger than the quantum that is never picked."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(A, 1, 1, 10))
    q.set_fill(2, _items(B, 2, 1, 4))
    var picks = _drain(q, 4)
    assert_equal(_show(picks), "2/2/0 1/1/0 ")


def test_a_lone_item_larger_than_the_quantum_is_picked() raises:
    """A lone client's item larger than the quantum is still returned by one
    pick. Catches: a pick that gives up on an item above the quantum."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(A, 1, 1, 1000))
    var got = q.pick(3).value()
    assert_true(got.client == A)
    assert_equal(got.size, UInt64(1000))
    assert_true(got.what == ItemRef(1, 0))
    assert_true(q.is_empty())


def test_a_zero_quantum_still_picks() raises:
    """A quantum of zero is treated as one byte, so the pick still returns.
    Catches: a pick that spins forever on a zero quantum."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(A, 1, 1, 3))
    assert_true(q.pick(0).value().what == ItemRef(1, 0))


def test_the_oldest_client_is_picked_first_on_a_tie() raises:
    """The client that queued first is picked first, whatever the client ids.
    Catches: a newer client picked before the oldest."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(ClientId(9), 1, 1, 4))
    q.set_fill(2, _items(ClientId(1), 2, 1, 4))
    assert_true(q.pick(100).value().client == ClientId(9))
    assert_true(q.pick(100).value().client == ClientId(1))


def test_a_client_that_comes_back_joins_behind_the_others() raises:
    """A client that emptied and came back joins at the back of the round.
    Catches: a returning client that keeps its old place in the round."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(A, 1, 1, 4))
    q.set_fill(2, _items(B, 2, 1, 4))
    q.set_fill(1, List[Queued]())
    q.set_fill(3, _items(A, 3, 1, 4))
    assert_equal(_clients(_drain(q, 100)), "2 1 ")


def test_within_a_client_items_go_by_rank_then_offset() raises:
    """Within a client, items go by rank, then by offset: a lower rank of a
    later offset goes before a higher rank. Catches: a higher rank or a
    lower offset picked out of order."""
    var q = ClassQueue(Int.MAX)
    var v = List[Queued]()
    v.append(_item(A, 5, 0, 1, 1, 0))
    v.append(_item(A, 1, 100, 1, 1, 1))
    v.append(_item(A, 1, 50, 1, 1, 2))
    v.append(_item(A, 0, 900, 1, 1, 3))
    q.set_fill(1, v)
    var picks = _drain(q, 1 << 20)
    assert_equal(_show(picks), "1/1/3 1/1/2 1/1/1 1/1/0 ")


def test_within_a_client_the_order_holds_across_fills() raises:
    """Rank and offset order holds across fills of the same client. Catches: an
    order that only holds within one fill."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _one(_item(A, 2, 0, 1, 1, 0)))
    q.set_fill(2, _one(_item(A, 1, 0, 1, 2, 0)))
    assert_equal(_show(_drain(q, 1 << 20)), "1/2/0 1/1/0 ")


def test_set_fill_replaces_the_items_of_a_fill() raises:
    """set_fill replaces the items of a fill: the old ones are gone. Catches:
    stale items of a replaced fill still picked."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(A, 1, 2, 4))
    q.set_fill(1, _one(_item(A, 0, 0, 4, 1, 7)))
    assert_equal(len(q), 1)
    assert_equal(_show(_drain(q, 4)), "1/1/7 ")


def test_set_fill_leaves_other_fills_and_may_change_the_client() raises:
    """Replacing a fill leaves the items of other fills of the same client
    alone, and may move the fill to another client. Catches: a replacement
    that drops another fill's items, or keeps the old client."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(A, 1, 1, 4))
    q.set_fill(2, _items(A, 2, 1, 4))
    q.set_fill(1, _items(B, 1, 1, 4))
    assert_equal(len(q), 2)
    assert_equal(_show(_drain(q, 4)), "1/2/0 2/1/0 ")


def test_set_fill_with_no_items_removes_the_fill() raises:
    """Replacing a fill with no items empties the queue. Catches: items of a
    fill that stay queued after it is replaced by none."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(A, 1, 3, 4))
    q.set_fill(1, List[Queued]())
    assert_true(q.is_empty())
    assert_true(not q.pick(4))


def test_replacing_a_fill_after_a_pick_keeps_only_the_new_items() raises:
    """An item that was picked is not removed twice or brought back when its
    fill is replaced. Catches: a picked item that comes back, or a
    replacement that removes one item too many."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(A, 1, 2, 4))
    assert_equal(q.pick(4).value().what.item, UInt64(0))
    q.set_fill(1, _one(_item(A, 0, 0, 4, 1, 9)))
    assert_equal(len(q), 1)
    assert_equal(_show(_drain(q, 4)), "1/1/9 ")


def test_a_fourth_fill_is_not_picked_while_three_are_active() raises:
    """With a window of 3 and three active fills, an item of a fourth fill is
    not picked. Catches: a window that lets a fourth fill start."""
    var q = ClassQueue(3)
    _activate(q, 1, 3)
    q.set_fill(4, _items(A, 4, 1, 4))
    assert_true(not q.pick(4))
    assert_equal(len(q), 1)


def test_items_of_active_fills_are_picked_with_the_window_full() raises:
    """With the window full, items of the active fills are still picked, and
    the fourth stays queued. Catches: a window that blocks the items of
    active fills."""
    var q = ClassQueue(3)
    _activate(q, 1, 3)
    q.set_fill(4, _items(A, 4, 1, 4))
    q.set_fill(2, _items(A, 2, 1, 4))
    assert_equal(q.pick(4).value().what.fill, UInt64(2))
    assert_true(not q.pick(4))
    assert_equal(len(q), 1)


def test_a_blocked_item_does_not_hold_back_an_eligible_item_of_its_client() raises:
    """A blocked item of a lower rank does not hold back an eligible item of
    the same client. Catches: a blocked item at the head of a client that
    stalls its other items."""
    var q = ClassQueue(1)
    q.activate(2)
    q.set_fill(4, _one(_item(A, 0, 0, 4, 4, 0)))
    q.set_fill(2, _one(_item(A, 5, 0, 4, 2, 0)))
    assert_equal(q.pick(4).value().what.fill, UInt64(2))


def test_a_client_with_only_blocked_items_does_not_hold_back_another_client() raises:
    """A client whose items are all blocked does not hold back another client's
    items. Catches: a blocked client that stalls the other clients."""
    var q = ClassQueue(1)
    q.activate(2)
    q.set_fill(4, _items(A, 4, 1, 4))
    q.set_fill(2, _items(B, 2, 1, 4))
    assert_true(q.pick(4).value().client == B)
    assert_true(not q.pick(4))


def test_deactivate_opens_the_window_again() raises:
    """Deactivating a fill opens the window again for the blocked fill.
    Catches: a window that does not reopen on deactivate."""
    var q = ClassQueue(3)
    _activate(q, 1, 3)
    q.set_fill(4, _items(A, 4, 1, 4))
    assert_true(not q.pick(4))
    q.deactivate(1)
    assert_equal(q.pick(4).value().what.fill, UInt64(4))


def test_a_window_with_room_lets_a_new_fill_through() raises:
    """A window with room (two of three active) lets a new fill's items
    through. Catches: a window that blocks a new fill while it has room."""
    var q = ClassQueue(3)
    q.activate(1)
    q.activate(2)
    q.set_fill(4, _items(A, 4, 1, 4))
    assert_equal(q.pick(4).value().what.fill, UInt64(4))


def test_activating_a_fill_twice_takes_one_place_of_the_window() raises:
    """Activating the same fill twice counts it once. Catches: a fill that
    takes two places of the window."""
    var q = ClassQueue(2)
    q.activate(1)
    q.activate(1)
    q.set_fill(4, _items(A, 4, 1, 4))
    assert_equal(q.pick(4).value().what.fill, UInt64(4))


def test_an_unbounded_window_never_blocks() raises:
    """A window of Int.MAX never blocks, however many fills are active.
    Catches: a window that blocks when unbounded."""
    var q = ClassQueue(Int.MAX)
    for f in range(100):
        q.activate(UInt64(f))
    q.set_fill(1000, _items(A, 1000, 1, 4))
    assert_equal(q.pick(4).value().what.fill, UInt64(1000))


def test_is_active_follows_activate_and_deactivate() raises:
    """is_active tells whether a fill is activated, and deactivating an unknown
    fill changes nothing. Catches: an active flag that does not follow
    activate and deactivate, or a deactivate of an unknown fill that removes
    another."""
    var q = ClassQueue(3)
    assert_true(not q.is_active(1))
    q.activate(1)
    assert_true(q.is_active(1))
    assert_true(not q.is_active(2))
    q.deactivate(2)
    assert_true(q.is_active(1))
    q.deactivate(1)
    assert_true(not q.is_active(1))


def test_an_empty_queue_picks_none() raises:
    """An empty queue picks nothing and reports length 0 and empty. Catches: a
    pick on an empty queue that returns an item or loops."""
    var q = ClassQueue(3)
    assert_true(not q.pick(4))
    assert_equal(len(q), 0)
    assert_true(q.is_empty())


def test_len_counts_the_queued_items_and_falls_with_each_pick() raises:
    """len counts the queued items of all clients and falls with each pick.
    Catches: a length that miscounts across clients or does not fall on a
    pick."""
    var q = ClassQueue(Int.MAX)
    q.set_fill(1, _items(A, 1, 3, 4))
    q.set_fill(2, _items(B, 2, 2, 4))
    assert_equal(len(q), 5)
    assert_true(not q.is_empty())
    var first = q.pick(4).value()
    assert_true(first.client == A)
    assert_equal(first.size, UInt64(4))
    assert_equal(len(q), 4)


def main() raises:
    test_two_clients_with_equal_items_alternate()
    print("test_two_clients_with_equal_items_alternate: PASS")
    test_a_client_with_quarter_quantum_items_gets_four_picks_per_turn()
    print("test_a_client_with_quarter_quantum_items_gets_four_picks_per_turn: PASS")
    test_an_item_larger_than_the_quantum_is_picked_after_enough_rounds()
    print("test_an_item_larger_than_the_quantum_is_picked_after_enough_rounds: PASS")
    test_a_lone_item_larger_than_the_quantum_is_picked()
    print("test_a_lone_item_larger_than_the_quantum_is_picked: PASS")
    test_a_zero_quantum_still_picks()
    print("test_a_zero_quantum_still_picks: PASS")
    test_the_oldest_client_is_picked_first_on_a_tie()
    print("test_the_oldest_client_is_picked_first_on_a_tie: PASS")
    test_a_client_that_comes_back_joins_behind_the_others()
    print("test_a_client_that_comes_back_joins_behind_the_others: PASS")
    test_within_a_client_items_go_by_rank_then_offset()
    print("test_within_a_client_items_go_by_rank_then_offset: PASS")
    test_within_a_client_the_order_holds_across_fills()
    print("test_within_a_client_the_order_holds_across_fills: PASS")
    test_set_fill_replaces_the_items_of_a_fill()
    print("test_set_fill_replaces_the_items_of_a_fill: PASS")
    test_set_fill_leaves_other_fills_and_may_change_the_client()
    print("test_set_fill_leaves_other_fills_and_may_change_the_client: PASS")
    test_set_fill_with_no_items_removes_the_fill()
    print("test_set_fill_with_no_items_removes_the_fill: PASS")
    test_replacing_a_fill_after_a_pick_keeps_only_the_new_items()
    print("test_replacing_a_fill_after_a_pick_keeps_only_the_new_items: PASS")
    test_a_fourth_fill_is_not_picked_while_three_are_active()
    print("test_a_fourth_fill_is_not_picked_while_three_are_active: PASS")
    test_items_of_active_fills_are_picked_with_the_window_full()
    print("test_items_of_active_fills_are_picked_with_the_window_full: PASS")
    test_a_blocked_item_does_not_hold_back_an_eligible_item_of_its_client()
    print("test_a_blocked_item_does_not_hold_back_an_eligible_item_of_its_client: PASS")
    test_a_client_with_only_blocked_items_does_not_hold_back_another_client()
    print("test_a_client_with_only_blocked_items_does_not_hold_back_another_client: PASS")
    test_deactivate_opens_the_window_again()
    print("test_deactivate_opens_the_window_again: PASS")
    test_a_window_with_room_lets_a_new_fill_through()
    print("test_a_window_with_room_lets_a_new_fill_through: PASS")
    test_activating_a_fill_twice_takes_one_place_of_the_window()
    print("test_activating_a_fill_twice_takes_one_place_of_the_window: PASS")
    test_an_unbounded_window_never_blocks()
    print("test_an_unbounded_window_never_blocks: PASS")
    test_is_active_follows_activate_and_deactivate()
    print("test_is_active_follows_activate_and_deactivate: PASS")
    test_an_empty_queue_picks_none()
    print("test_an_empty_queue_picks_none: PASS")
    test_len_counts_the_queued_items_and_falls_with_each_pick()
    print("test_len_counts_the_queued_items_and_falls_with_each_pick: PASS")
