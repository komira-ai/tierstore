# =============================================================================
# test_write_behind_route.mojo: where a `PUT` or `DELETE` of an object goes on
# a node with an outbox. It ports the decisions of
# crates/tierstore/src/server/ack_tests.rs about the route
# (`a_write_behind_put_outside_an_open_prefix_is_answered_at_the_policy_level`,
# `a_page_or_disk_write_under_no_open_prefix_is_counted_as_not_open`) and of
# crates/tierstore/src/server/outbox/node/claimed_tests.rs
# (`no_page_or_disk_answer_without_a_live_claim`), and is where the step names
# its test, `a_prefix_that_no_node_owns_is_refused_for_write_behind`.
#
# Catches: a page or disk write under a prefix no node owns that goes behind
# or is not counted; a write under an open prefix that does not go behind; a
# write at hot, cold or no level that is no barrier; a write at page or disk
# that is a barrier; a write that goes behind on a process that does not own
# the outbox.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache.ack_levels import (
    AckCache,
    AckLevel,
    AckPolicy,
    AckRequest,
    ack_level_of,
    asked_level,
)
from tierstore_cache.write_behind_route import (
    AckNode,
    OpenPrefix,
    OrderedPolicy,
    OutboxRouting,
    RouteGoes,
    WriteBehind,
    WriteRoute,
    barrier_of,
    behind_of,
    route_of,
)


def _some(level: AckLevel) -> Optional[AckLevel]:
    return Optional[AckLevel](level)


def _none() -> Optional[AckLevel]:
    return None


def _named(name: String) -> Optional[String]:
    return Optional[String](name)


def _unnamed() -> Optional[String]:
    return None


def _segments(count: UInt32) -> Optional[UInt32]:
    return Optional[UInt32](count)


def _no_segments() -> Optional[UInt32]:
    return None


def _policies() -> List[AckPolicy]:
    """`cas/` with no level, `wb/` at `disk`, `tables/` at `page`, `hot/` at
    `hot`, and `log/` with no level."""
    var policies = List[AckPolicy]()
    policies.append(AckPolicy(String("cas/"), _none()))
    policies.append(AckPolicy(String("wb/"), _some(AckLevel.DISK)))
    policies.append(AckPolicy(String("tables/"), _some(AckLevel.PAGE)))
    policies.append(AckPolicy(String("hot/"), _some(AckLevel.HOT)))
    policies.append(AckPolicy(String("log/"), _none()))
    return policies^


def _ordered() -> List[OrderedPolicy]:
    """Every policy's order group: `tables/` and `log/` name one."""
    var ordered = List[OrderedPolicy]()
    ordered.append(OrderedPolicy(String("cas/"), _unnamed()))
    ordered.append(OrderedPolicy(String("wb/"), _unnamed()))
    ordered.append(OrderedPolicy(String("tables/"), _named("lance")))
    ordered.append(OrderedPolicy(String("hot/"), _unnamed()))
    ordered.append(OrderedPolicy(String("log/"), _named("log")))
    return ordered^


def _open(wb_segments: Optional[UInt32]) -> List[OpenPrefix]:
    """The prefixes open to write-behind: `wb/` (with claim segments
    `wb_segments`) and `log/`, which names the order group `log`."""
    var open = List[OpenPrefix]()
    open.append(OpenPrefix(String("wb/"), _unnamed(), wb_segments))
    open.append(OpenPrefix(String("log/"), _named("log"), _no_segments()))
    return open^


def _routing(owned: Bool, wb_segments: Optional[UInt32], live: List[String]) -> OutboxRouting:
    return OutboxRouting(owned, _open(wb_segments), _ordered(), live.copy())


def _node(upstream: AckLevel) -> AckNode:
    """A cache node that owns an outbox open to `wb/` and `log/`, with no
    claim segments."""
    var cache = Optional[AckCache](AckCache(upstream, _policies()))
    var outbox = Optional[OutboxRouting](_routing(True, _no_segments(), List[String]()))
    return AckNode(cache^, outbox^)


def _not_open(node: AckNode) -> UInt64:
    return node.outbox.value().not_open_count


def _unclaimed(node: AckNode) -> UInt64:
    return node.outbox.value().unclaimed_count


def _asked(level: String) raises -> Optional[AckLevel]:
    """The level a request that gives the header once with `level` asks for."""
    var values = List[String]()
    values.append(level)
    return asked_level(values)


def _request(method: String, key: String, level: String) -> AckRequest:
    var values = List[String]()
    if level.byte_length() > 0:
        values.append(level)
    return AckRequest(method, True, key, String(), values^)


def _answered(node: AckNode, method: String, key: String, level: String) raises -> String:
    """The level the answer to the request names (`none` for no level)."""
    var named = ack_level_of(_request(method, key, level), node.cache)
    if named:
        return String(named.value().name())
    return String("none")


def _barrier(route: WriteRoute) -> String:
    """The order group the route is a barrier of, or `none`."""
    if route.barrier:
        return route.barrier.value().name
    return String("none")


def _assert_through(mut node: AckNode, key: String, asked: Optional[AckLevel], what: String) raises:
    """Asserts that the write goes through and is no barrier."""
    var route = route_of(node, key, asked)
    assert_false(Bool(route.behind), what)
    assert_equal(_barrier(route), "none", what)


def test_a_prefix_that_no_node_owns_is_refused_for_write_behind() raises:
    """Asserts that a `PUT` and a `DELETE` asking `page` or `disk`, by the
    header and by a policy's `ack`, of a key under no prefix a policy opens
    with `writers = "node"` do not go behind: they go through, are answered at
    the node's own level (`hot`, or `cold` when its upstream is the final
    store), are no barrier, and the outbox counts each as not open; and that
    the same writes under an open prefix go behind at the level asked or set,
    uncounted.

    Catches: a write under an unowned prefix taken behind and acknowledged at
    `page` or `disk` with no node to copy it; such a write answered at the
    level asked; an unowned write not counted; a write under an open prefix
    sent through."""
    var node = _node(AckLevel.HOT)
    var through = 0
    for method in ["PUT", "DELETE"]:
        for level in ["page", "disk"]:
            assert_equal(_answered(node, String(method), "other/a", String(level)), "hot")
            var route = route_of(node, "other/a", _asked(String(level)))
            assert_false(Bool(route.behind), String(method, " ", level, " by header"))
            assert_equal(_barrier(route), "none")
            through += 1
            assert_equal(_not_open(node), UInt64(through), String(method, " ", level, " count"))
        assert_equal(_answered(node, String(method), "tables/t", ""), "hot")
        var by_policy = route_of(node, "tables/t", _none())
        assert_false(Bool(by_policy.behind), String(method, " by policy"))
        assert_equal(_barrier(by_policy), "none")
        through += 1
        assert_equal(_not_open(node), UInt64(through), String(method, " policy count"))
    assert_equal(_not_open(node), UInt64(6))
    assert_equal(_unclaimed(node), UInt64(0))

    var disk = route_of(node, "wb/a", _asked("disk"))
    assert_true(Bool(disk.behind))
    assert_equal(String(disk.behind.value().level.name()), "disk")
    assert_equal(disk.behind.value().open.prefix, "wb/")
    assert_equal(_barrier(disk), "none")
    var page = route_of(node, "wb/a", _asked("page"))
    assert_equal(String(page.behind.value().level.name()), "page")
    var by_set = route_of(node, "wb/b", _none())
    assert_equal(String(by_set.behind.value().level.name()), "disk")
    assert_equal(_answered(node, "PUT", "wb/a", "page"), "hot")
    assert_equal(_not_open(node), UInt64(6))

    var final = _node(AckLevel.COLD)
    assert_equal(_answered(final, "PUT", "other/a", "page"), "cold")
    assert_equal(_answered(final, "DELETE", "other/a", "disk"), "cold")
    assert_false(Bool(route_of(final, "other/a", _asked("disk")).behind))
    assert_equal(_not_open(final), UInt64(1))


def test_a_write_behind_put_outside_an_open_prefix_is_answered_at_the_policy_level() raises:
    """Asserts that a `page` or `disk` header under a prefix that is not open
    to write-behind is answered at the level the node's writes reach, `hot`, on
    a node with no outbox and on one whose outbox is open to other prefixes
    alike, for a key under no policy level and one whose policy sets `hot`; that
    a delete asking `page` is answered the same way; and that on a node with no
    outbox the write is neither behind nor a barrier.

    Catches: a write that asks for `page` answered `page` for want of an outbox
    to hold it; a node without an outbox routing a write behind."""
    var policies = List[AckPolicy]()
    policies.append(AckPolicy(String("cas/"), _none()))
    policies.append(AckPolicy(String("tables/"), _some(AckLevel.HOT)))
    var cache = Optional[AckCache](AckCache(AckLevel.HOT, policies^))
    var plain = AckNode(cache.copy(), None)
    var with_outbox = AckNode(cache.copy(), Optional[OutboxRouting](_routing(True, _no_segments(), List[String]())))
    for key in ["cas/a", "cas/b", "tables/a", "tables/b"]:
        for level in ["disk", "page"]:
            assert_equal(_answered(plain, "PUT", String(key), String(level)), "hot", String(key))
            assert_equal(_answered(with_outbox, "PUT", String(key), String(level)), "hot", String(key))
            var route = route_of(plain, String(key), _asked(String(level)))
            assert_false(Bool(route.behind), String(key))
            assert_equal(_barrier(route), "none", String(key))
            assert_false(Bool(route_of(with_outbox, String(key), _asked(String(level))).behind), String(key))
    assert_equal(_answered(plain, "DELETE", "cas/a", "page"), "hot")
    assert_equal(_answered(with_outbox, "DELETE", "cas/a", "page"), "hot")
    assert_equal(_not_open(with_outbox), UInt64(8))
    assert_false(Bool(plain.outbox))


def test_a_page_or_disk_write_under_no_open_prefix_is_counted_as_not_open() raises:
    """Asserts that a write that asks for `page` or `disk` of a key under no
    open prefix, in the header or by the key's policy, goes through, is
    answered at `hot` (for a put of two keys and for a delete) and is counted
    as not open once, and that a write behind under the open prefix, a
    write at `hot` and a write that asks nothing are not counted so, nor as
    unclaimed.

    Catches: a write under no open prefix answered at the level asked, not
    counted, or counted twice; a
    write that is not a page or disk write counted; the not-open count shared
    with the unclaimed one."""
    var node = _node(AckLevel.HOT)
    assert_false(Bool(route_of(node, "other/a", _asked("disk")).behind))
    assert_equal(_answered(node, "PUT", "other/a", "disk"), "hot", "other/a disk")
    assert_false(Bool(route_of(node, "other/b", _asked("page")).behind))
    assert_equal(_answered(node, "PUT", "other/b", "page"), "hot", "other/b page")
    assert_false(Bool(route_of(node, "other/a", _asked("page")).behind))
    assert_equal(_answered(node, "DELETE", "other/a", "page"), "hot", "delete other/a page")
    assert_equal(_not_open(node), UInt64(3))

    assert_true(Bool(route_of(node, "wb/c", _asked("disk")).behind))
    assert_false(Bool(route_of(node, "other/c", _asked("hot")).behind))
    assert_false(Bool(route_of(node, "other/d", _none()).behind))
    assert_equal(_not_open(node), UInt64(3))
    assert_equal(_unclaimed(node), UInt64(0))


def test_no_page_or_disk_answer_without_a_live_claim() raises:
    """Asserts that no write is taken behind under a claimable prefix the node
    holds no live claim on (before the claim, for another claimable prefix,
    for a key with too few segments, and after the claim is gone): it goes
    through as a write at `hot` does, a barrier of its order group, and the
    outbox counts it as unclaimed; that a write is taken behind while the claim
    is live; and that a key under no open prefix is counted as not open, not as
    unclaimed.

    Catches: a write acknowledged at `page` or `disk` under a claimable prefix
    that another node may own; an unclaimed write that is no barrier; an
    unclaimed write counted as not open."""
    var node = _node(AckLevel.HOT)
    node.outbox = Optional[OutboxRouting](_routing(True, _segments(1), List[String]()))
    var unclaimed = behind_of(node, "wb/t1/a", _asked("disk"))
    assert_true(unclaimed.is_unclaimed())
    assert_false(unclaimed.is_behind())
    assert_false(unclaimed.is_through())
    assert_equal(_unclaimed(node), UInt64(1))
    var route = route_of(node, "wb/t1/a", _asked("disk"))
    assert_false(Bool(route.behind))
    assert_equal(_barrier(route), "prefix:wb/")
    assert_equal(_unclaimed(node), UInt64(2))
    assert_equal(_barrier(route_of(node, "wb/t1/a", _asked("page"))), "prefix:wb/")
    assert_equal(_barrier(route_of(node, "wb/t1/b", _none())), "prefix:wb/")
    assert_equal(_unclaimed(node), UInt64(4))

    var live = List[String]()
    live.append(String("wb/t1/"))
    node.outbox = Optional[OutboxRouting](_routing(True, _segments(1), live))
    var held = route_of(node, "wb/t1/a", _asked("disk"))
    assert_true(Bool(held.behind))
    assert_equal(held.behind.value().open.prefix, "wb/")
    assert_equal(_barrier(held), "none")
    assert_true(behind_of(node, "wb/t1/b", _asked("page")).is_behind())
    assert_equal(_unclaimed(node), UInt64(0))
    assert_false(Bool(route_of(node, "wb/t2/a", _asked("disk")).behind), "another claimable prefix")
    assert_false(Bool(route_of(node, "wb/a", _asked("disk")).behind), "too few segments")
    assert_equal(_unclaimed(node), UInt64(2))
    assert_false(Bool(route_of(node, "other/a", _asked("disk")).behind))
    assert_equal(_unclaimed(node), UInt64(2))
    assert_equal(_not_open(node), UInt64(1))

    node.outbox = Optional[OutboxRouting](_routing(True, _segments(1), List[String]()))
    assert_false(Bool(route_of(node, "wb/t1/b", _asked("disk")).behind), "the claim is gone")
    assert_equal(_unclaimed(node), UInt64(1))


def test_a_write_at_hot_cold_or_no_level_is_a_barrier_of_its_order_group() raises:
    """Asserts that, on a node that owns an outbox, a write whose level, asked
    or set by the key's policy, is `hot`, `cold` or none is a barrier of the
    order group of its key (its policy's own, the one its `order` names, or the
    empty prefix's for a key no policy holds), whether or not its key is under
    an open prefix, and goes through; and that a write at `page` or `disk` that
    goes through is no barrier.

    Catches: a write at `hot` or `cold` sent upstream with no wait for the
    records before it; a write that asked `page` made to wait; a group named
    from the wrong policy."""
    var node = _node(AckLevel.COLD)
    var hot = route_of(node, "wb/a", _asked("hot"))
    assert_false(Bool(hot.behind))
    assert_equal(_barrier(hot), "prefix:wb/")
    assert_equal(_barrier(route_of(node, "log/a", _asked("cold"))), "order:log")
    assert_equal(_barrier(route_of(node, "hot/x", _none())), "prefix:hot/")
    assert_equal(_barrier(route_of(node, "cas/x", _none())), "prefix:cas/")
    assert_equal(_barrier(route_of(node, "other/x", _none())), "prefix:")
    assert_equal(_barrier(route_of(node, "log/x", _none())), "order:log")
    assert_equal(_barrier(route_of(node, "tables/x", _asked("hot"))), "order:lance")
    assert_false(Bool(barrier_of(node, "tables/x", _asked("page"))))
    assert_equal(barrier_of(node, "tables/x", _asked("hot")).value().name, "order:lance")
    assert_equal(_not_open(node), UInt64(0))
    assert_equal(_unclaimed(node), UInt64(0))


def test_a_process_that_does_not_own_the_outbox_sends_every_write_through_unordered_and_uncounted() raises:
    """Asserts that a node whose outbox this process does not own (the cache
    lock handed over), a node with a cache and no outbox, and a node with no
    cache send every write through with no barrier, and count nothing.

    Catches: a write taken behind into an outbox that is stopped; a barrier on
    an outbox whose records this process no longer copies; a count for a write
    that the front refuses."""
    var cache = Optional[AckCache](AckCache(AckLevel.HOT, _policies()))
    var unowned = AckNode(cache.copy(), Optional[OutboxRouting](_routing(False, _no_segments(), List[String]())))
    var no_outbox = AckNode(cache.copy(), None)
    var no_cache = AckNode(None, Optional[OutboxRouting](_routing(True, _no_segments(), List[String]())))
    for level in ["page", "disk", "hot", "cold", ""]:
        var asked = _none()
        if String(level).byte_length() > 0:
            asked = _asked(String(level))
        for key in ["wb/a", "other/a", "tables/t"]:
            var what = String(key, " ", level)
            _assert_through(unowned, String(key), asked, String("unowned ", what))
            _assert_through(no_outbox, String(key), asked, String("no outbox ", what))
            _assert_through(no_cache, String(key), asked, String("no cache ", what))
    assert_equal(_not_open(unowned), UInt64(0))
    assert_equal(_unclaimed(unowned), UInt64(0))
    assert_equal(_not_open(no_cache), UInt64(0))
    assert_true(behind_of(unowned, "wb/a", _asked("disk")).is_through())
    assert_true(behind_of(no_cache, "wb/a", _asked("disk")).is_through())
    assert_true(behind_of(no_outbox, "wb/a", _asked("disk")).is_through())
    assert_true(behind_of(no_outbox, "wb/a", _asked("hot")).is_through())


def test_a_route_goes_one_of_three_ways_and_no_other() raises:
    """Asserts that each of the three ways a write is sent (behind, unclaimed,
    through) answers true to its own query alone, and that only the way behind
    carries the level and open prefix.

    Catches: a way that answers to two queries, or to none; a write sent
    through that carries a level to acknowledge it at."""
    var open = OpenPrefix(String("wb/"), _unnamed(), _no_segments())
    var behind = RouteGoes.goes_behind(WriteBehind(AckLevel.DISK, open^))
    assert_true(behind.is_behind())
    assert_false(behind.is_unclaimed())
    assert_false(behind.is_through())
    assert_equal(String(behind.behind.value().level.name()), "disk")
    assert_equal(behind.behind.value().open.prefix, "wb/")
    var unclaimed = RouteGoes.unclaimed()
    assert_false(unclaimed.is_behind())
    assert_true(unclaimed.is_unclaimed())
    assert_false(unclaimed.is_through())
    assert_false(Bool(unclaimed.behind))
    var through = RouteGoes.through()
    assert_false(through.is_behind())
    assert_false(through.is_unclaimed())
    assert_true(through.is_through())
    assert_false(Bool(through.behind))


def main() raises:
    test_a_prefix_that_no_node_owns_is_refused_for_write_behind()
    test_a_write_behind_put_outside_an_open_prefix_is_answered_at_the_policy_level()
    test_a_page_or_disk_write_under_no_open_prefix_is_counted_as_not_open()
    test_no_page_or_disk_answer_without_a_live_claim()
    test_a_write_at_hot_cold_or_no_level_is_a_barrier_of_its_order_group()
    test_a_process_that_does_not_own_the_outbox_sends_every_write_through_unordered_and_uncounted()
    test_a_route_goes_one_of_three_ways_and_no_other()
    print("test_write_behind_route: PASS")
