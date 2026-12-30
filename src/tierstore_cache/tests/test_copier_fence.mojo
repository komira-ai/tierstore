# =============================================================================
# test_copier_fence.mojo: the copier's fence at work (docs/design/
# write-behind-ownership.md 5.2, 12.1): two nodes, each a copier over its own
# counter and gate in front of one bucket, copy records of two generations of
# one key. Time is not involved: a call is held on an explicit step.
#
# Ports crates/tierstore/src/outbox_copier/fence_tests.rs, one test for one
# with the same names (prefixed test_) and every assertion. A node is a
# `CopierRig` over the shared `CopierStore`, whose put records all hold the
# one body the node wrote.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true
from tierstore_cache.outbox_seq import OrderGroup, OutboxSeq

from tierstore_cache.copier_error import CopyError
from tierstore_cache.copier_testing import CopierRig, copier_put_of, copier_rig_config, copier_seq
from tierstore_cache.copier_testing_upstream import (
    CopierStore,
    CopierUpstream,
    COPIER_OP_DELETE,
    COPIER_OP_DELETE_IF_MATCH,
    COPIER_OP_HEAD,
    COPIER_OP_PUT,
    COPIER_OP_PUT_IF_MATCH,
    copier_text_bytes,
)
from tierstore_cache.copier_values import CopyAction, CopyWriteMode, Passed, PassedRecord

comptime OTHER = "theirs"


def _node(store: CopierStore, body: String) -> CopierRig:
    """A node over `store` whose put records hold `body`."""
    return CopierRig.over(store, body, copier_rig_config())


def _put(body: String) -> CopyAction:
    """What a put record of `body` does: a plain put."""
    return copier_put_of(body, CopyWriteMode.replace())


def _gen_of(store: CopierStore, key: String) raises -> Int:
    var held = store.generation_of(key)
    if not held:
        return -1
    return Int(held.value())


def _taken(mut node: CopierRig) -> List[PassedRecord]:
    return node.copier.take_passed()


def _sorted_by_seq(var taken: List[PassedRecord]) -> List[PassedRecord]:
    """`taken` in the order of the records' numbers."""
    for i in range(1, len(taken)):
        var j = i
        while j > 0 and taken[j].seq < taken[j - 1].seq:
            var held = taken[j]
            taken[j] = taken[j - 1]
            taken[j - 1] = held
            j -= 1
    return taken^


def test_a_lower_generation_overwrite_never_replaces_a_higher_one() raises:
    """5.2: node N's `If-Match` put of generation G is held in the store while
    node M copies G + 1. On release it is refused (412), N's next HEAD shows
    G + 1, N's record passes as fenced, and the store holds M's bytes, written
    at G + 1.
    Catches a late write of a lower generation that replaces a higher one."""
    var memory = CopierStore()
    memory.put("k", "old")
    var n = _node(memory, "from n")
    var m = _node(memory, "from m")
    var held = n.gate(COPIER_OP_PUT_IF_MATCH, "k")
    n.commit(1, "k", "g", _put("from n"), 3)
    n.run()
    assert_true(n.parked(held))

    m.commit(1, "k", "g", _put("from m"), 4)
    m.run()
    assert_equal(m.copier.unpassed(), 0)
    var made: List[PassedRecord] = [PassedRecord(copier_seq(1), Passed.created())]
    assert_equal(m.copier.take_passed(), made)
    assert_equal(memory.bytes_of("k"), copier_text_bytes("from m"))

    assert_true(n.release(held))
    n.run()
    assert_equal(n.copier.unpassed(), 0)
    var fenced: List[PassedRecord] = [PassedRecord(copier_seq(1), Passed.fenced(4))]
    assert_equal(n.copier.take_passed(), fenced)
    var counts = n.copier.counts()
    assert_equal(counts.fenced, 1)
    assert_equal(counts.created, 0)
    assert_equal(n.upstream.ops_on("k"), [COPIER_OP_HEAD, COPIER_OP_PUT_IF_MATCH, COPIER_OP_HEAD])
    assert_equal(memory.bytes_of("k"), copier_text_bytes("from m"))
    assert_equal(_gen_of(memory, "k"), 4)


def test_a_lower_generation_head_after_the_higher_write_sends_nothing() raises:
    """5.2: node N's HEAD follows node M's copy of G + 1: it shows G + 1, and N
    sends no write at all.
    Catches a write sent after a HEAD that showed a higher generation."""
    var memory = CopierStore()
    memory.put("k", "old")
    var n = _node(memory, "from n")
    var m = _node(memory, "from m")
    m.commit(1, "k", "g", _put("from m"), 4)
    m.run()

    n.commit(1, "k", "g", _put("from n"), 3)
    n.run()
    assert_equal(n.copier.unpassed(), 0)
    var fenced: List[PassedRecord] = [PassedRecord(copier_seq(1), Passed.fenced(4))]
    assert_equal(n.copier.take_passed(), fenced)
    assert_equal(n.upstream.ops_on("k"), [COPIER_OP_HEAD])
    assert_equal(n.upstream.calls(COPIER_OP_PUT) + n.upstream.calls(COPIER_OP_PUT_IF_MATCH), 0)
    assert_equal(memory.bytes_of("k"), copier_text_bytes("from m"))
    assert_equal(_gen_of(memory, "k"), 4)


def test_a_lower_generation_write_that_lands_first_is_replaced() raises:
    """5.2: node N's copy of G lands first: node M's HEAD shows G, and M's copy
    replaces it, the object keeping G + 1.
    Catches a higher generation that is held off by a lower one that landed
    before it."""
    var memory = CopierStore()
    var n = _node(memory, "from n")
    var m = _node(memory, "from m")
    n.commit(1, "k", "g", _put("from n"), 3)
    n.run()
    assert_equal(n.copier.unpassed(), 0)
    var landed: List[PassedRecord] = [PassedRecord(copier_seq(1), Passed.created())]
    assert_equal(n.copier.take_passed(), landed)
    assert_equal(memory.bytes_of("k"), copier_text_bytes("from n"))
    assert_equal(_gen_of(memory, "k"), 3)

    m.commit(1, "k", "g", _put("from m"), 4)
    m.run()
    assert_equal(m.copier.unpassed(), 0)
    assert_equal(m.copier.take_passed(), landed)
    assert_equal(m.upstream.ops_on("k"), [COPIER_OP_HEAD, COPIER_OP_PUT_IF_MATCH])
    assert_equal(memory.bytes_of("k"), copier_text_bytes("from m"))
    assert_equal(_gen_of(memory, "k"), 4)


def test_a_late_delete_of_a_lower_generation_deletes_nothing_newer() raises:
    """5.2: node N's delete of G, sent with `If-Match`, is held in the store
    while node M copies G + 1. On release it is refused (412), N's next HEAD
    shows G + 1, N's record passes as fenced, and M's object stays.
    Catches a late delete that removes the object of a higher generation."""
    var memory = CopierStore()
    memory.put("k", "old")
    var n = _node(memory, "from n")
    var m = _node(memory, "from m")
    var held = n.gate(COPIER_OP_DELETE_IF_MATCH, "k")
    n.commit(1, "k", "g", CopyAction.delete(), 3)
    n.run()
    assert_true(n.parked(held))

    m.commit(1, "k", "g", _put("from m"), 4)
    m.run()
    assert_equal(memory.bytes_of("k"), copier_text_bytes("from m"))

    assert_true(n.release(held))
    n.run()
    assert_equal(n.copier.unpassed(), 0)
    var fenced: List[PassedRecord] = [PassedRecord(copier_seq(1), Passed.fenced(4))]
    assert_equal(n.copier.take_passed(), fenced)
    assert_equal(n.copier.counts().fenced, 1)
    assert_equal(n.copier.counts().deleted, 0)
    assert_equal(n.upstream.ops_on("k"), [COPIER_OP_HEAD, COPIER_OP_DELETE_IF_MATCH, COPIER_OP_HEAD])
    assert_equal(memory.bytes_of("k"), copier_text_bytes("from m"))
    assert_equal(_gen_of(memory, "k"), 4)


def test_a_fenced_record_lets_the_records_behind_it_go_on() raises:
    """5.3: a fenced record is a pass for ordering: the records behind it on its
    key and in its group go on and land, the group's watermark moves over it,
    and nothing is kept.
    Catches a fenced record that holds its key, its group's watermark, or the
    refusing state."""
    var memory = CopierStore()
    memory.seed("k", OTHER, 5)
    var n = _node(memory, "from n")
    n.commit(1, "k", "g", _put("from n"), 3)
    n.commit(2, "k", "g", _put("from n"), 6)
    n.commit(3, "j", "g", _put("from n"), 3)
    n.run()
    assert_equal(n.copier.unpassed(), 0)
    var passed: List[PassedRecord] = [
        PassedRecord(copier_seq(1), Passed.fenced(5)),
        PassedRecord(copier_seq(2), Passed.created()),
        PassedRecord(copier_seq(3), Passed.created()),
    ]
    assert_equal(_sorted_by_seq(_taken(n)), passed)
    assert_equal(n.copier.watermark(OrderGroup("g")), copier_seq(3))
    assert_equal(len(n.copier.kept()), 0)
    assert_false(n.copier.refusing())
    assert_equal(_gen_of(memory, "k"), 6)


def test_set_heads_routes_the_fences_heads_to_the_given_store() raises:
    """5.2: the HEAD of a record with a generation goes to the store `set_heads`
    gave, whatever the upstream holds, and no other call of the record goes
    there; a record without a generation sends no HEAD.
    Catches a fence that looks at the upstream through a cache, and a record
    with no generation that sends a HEAD."""
    var memory = CopierStore()
    var shown = CopierStore()
    shown.seed("k", OTHER, 9)
    var n = _node(memory, "from n")
    n.set_heads(CopierUpstream(shown.copy()))

    n.commit(1, "k", "g", _put("from n"), 3)
    n.run()
    assert_equal(n.copier.unpassed(), 0)
    var fenced: List[PassedRecord] = [PassedRecord(copier_seq(1), Passed.fenced(9))]
    assert_equal(n.copier.take_passed(), fenced)
    assert_equal(n.heads.value().ops_on("k"), [COPIER_OP_HEAD])
    assert_equal(n.heads.value().call_count(), 1)
    assert_equal(n.upstream.call_count(), 0)

    n.commit(2, "k", "g", CopyAction.delete(), 0)
    n.commit(3, "j", "g", _put("from n"), 0)
    n.run()
    assert_equal(n.heads.value().ops_on("k"), [COPIER_OP_HEAD])
    assert_equal(n.heads.value().call_count(), 1)
    assert_equal(n.upstream.ops_on("k"), [COPIER_OP_DELETE])
    assert_equal(memory.bytes_of("j"), copier_text_bytes("from n"))


def test_set_claimed_is_told_of_each_record_with_a_generation() raises:
    """5.3: the copier gives each attempt the hook `set_claimed` gave: it is
    told the key and the generation of each record whose generation is above 0,
    and nothing of the others.
    Catches a hook that is not called, one called for a record with no
    generation, and one told another key or generation."""
    var memory = CopierStore()
    var n = _node(memory, "from n")
    n.set_claimed()

    n.commit(1, "a", "g", _put("from n"), 0)
    n.run()
    n.commit(2, "b", "g", _put("from n"), 2)
    n.run()
    n.commit(3, "b", "g", CopyAction.delete(), 3)
    n.run()
    assert_equal(len(n.told), 2)
    assert_equal(n.told[0].key, "b")
    assert_equal(n.told[0].generation, 2)
    assert_equal(n.told[1].key, "b")
    assert_equal(n.told[1].generation, 3)
    assert_equal(n.copier.unpassed(), 0)


def test_a_head_held_by_a_gate_of_the_heads_store_waits_for_its_release() raises:
    """5.2: a HEAD that the store of the fence's HEADs holds keeps its record
    waiting, with nothing sent to the upstream, and goes on, fenced, once it is
    released.
    Catches a fence that sends a write past a HEAD that has not answered."""
    var memory = CopierStore()
    var shown = CopierStore()
    shown.seed("k", OTHER, 9)
    var n = _node(memory, "from n")
    n.set_heads(CopierUpstream(shown.copy()))
    var held = n.gate_heads(COPIER_OP_HEAD, "k")
    n.commit(1, "k", "g", _put("from n"), 3)
    n.run()
    assert_true(n.parked_heads(held))
    assert_equal(n.copier.unpassed(), 1)
    assert_equal(n.upstream.call_count(), 0)
    assert_true(n.release_heads(held))
    n.run()
    assert_equal(n.copier.unpassed(), 0)
    var fenced: List[PassedRecord] = [PassedRecord(copier_seq(1), Passed.fenced(9))]
    assert_equal(n.copier.take_passed(), fenced)
    assert_equal(n.upstream.call_count(), 0)


def main() raises:
    test_a_lower_generation_overwrite_never_replaces_a_higher_one()
    test_a_lower_generation_head_after_the_higher_write_sends_nothing()
    test_a_lower_generation_write_that_lands_first_is_replaced()
    test_a_late_delete_of_a_lower_generation_deletes_nothing_newer()
    test_a_fenced_record_lets_the_records_behind_it_go_on()
    test_set_heads_routes_the_fences_heads_to_the_given_store()
    test_set_claimed_is_told_of_each_record_with_a_generation()
    test_a_head_held_by_a_gate_of_the_heads_store_waits_for_its_release()
    print("test_copier_fence: PASS")
