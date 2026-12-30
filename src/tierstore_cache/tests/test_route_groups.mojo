# =============================================================================
# test_route_groups.mojo: the open prefixes, the order groups of an outbox and
# the claimable prefixes the route is built on. It ports the claimable-prefix
# tests of crates/tierstore/src/server/outbox/claims_tests.rs
# (`a_claimable_prefix_is_the_policy_prefix_and_k_segments`, its `claimable`
# part, and `a_key_with_too_few_segments_is_never_claimed`) and the gate test
# of crates/tierstore/src/server/outbox/node/claimed_tests.rs
# (`a_key_of_a_claimed_prefix_with_too_few_segments_goes_through`); the Rust
# release has no test of `order_group`, `copy_group`, `under`, `group_of`,
# `group_under` or `named_group` apart from the settings test of
# crates/tierstore/src/server/config_ack_tests.rs, whose file parsing lives in
# tierstore_config, so those have tests of their own below.
#
# Catches: a key claimed under a prefix it is not below; two claimable
# prefixes that nest; a shorter open prefix or policy deciding a key's group;
# an order named by an empty string taken as a group.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache.write_behind_route import (
    OpenPrefix,
    OrderedPolicy,
    OutboxRouting,
    claimable_prefix,
    copy_group,
    group_of,
    group_under,
    named_group,
    open_prefix_for,
    order_group,
)


def _order(name: String) -> Optional[String]:
    return Optional[String](name)


def _no_order() -> Optional[String]:
    return None


def _segments(count: UInt32) -> Optional[UInt32]:
    return Optional[UInt32](count)


def _no_segments() -> Optional[UInt32]:
    return None


def _claimable(policy: String, segments: UInt32, key: String) -> String:
    """The claimable prefix of `key`, or `none`."""
    var found = claimable_prefix(policy, segments, key)
    if found:
        return found.value()
    return String("none")


def _add(mut policies: List[OrderedPolicy], prefix: String, order: String):
    """Adds the policy of `prefix` that names the order group `order` (empty:
    its own)."""
    var named = _no_order()
    if order.byte_length() > 0:
        named = _order(order)
    policies.append(OrderedPolicy(prefix, named))


def test_a_claimable_prefix_is_the_policy_prefix_and_k_segments() raises:
    """Asserts that a key's claimable prefix is the policy's prefix and exactly
    `claim_segments` more segments, each with its `/`: a deeper key has the
    same one, and a key not under the policy has none. The Rust test's
    assertions of `is_claimable` are not ported: claims are a later step.

    Catches: a claimable prefix that is longer or shorter than k segments (two
    claims that nest), a key beside the policy claimed."""
    assert_equal(_claimable("wb/", 1, "wb/t1/a"), "wb/t1/")
    assert_equal(_claimable("wb/", 1, "wb/t1/a/b/c"), "wb/t1/")
    assert_equal(_claimable("wb/", 2, "wb/t1/s/a"), "wb/t1/s/")
    assert_equal(_claimable("wb/", 2, "wb/t1/s/a/b"), "wb/t1/s/")
    assert_equal(_claimable("", 1, "t1/a"), "t1/")
    assert_equal(_claimable("wb/", 1, "other/t1/a"), "none")


def test_a_key_with_too_few_segments_is_never_claimed() raises:
    """Asserts that a key with as many segments below the policy's prefix as
    `claim_segments`, or fewer, or with an empty segment among them, has no
    claimable prefix; and that one segment more, at the boundary, has one.

    Catches: a key whose last segment is its name claimed as a prefix; an empty
    segment (`a//b`) accepted."""
    assert_equal(_claimable("wb/", 1, "wb/a"), "none")
    assert_equal(_claimable("wb/", 1, "wb/t1/"), "none")
    assert_equal(_claimable("wb/", 1, "wb/t1"), "none")
    assert_equal(_claimable("wb/", 1, "wb/"), "none")
    assert_equal(_claimable("wb/", 1, "wb//a"), "none")
    assert_equal(_claimable("wb/", 2, "wb/t1/s"), "none")
    assert_equal(_claimable("wb/", 2, "wb/t1//a"), "none")
    assert_equal(_claimable("wb/", 2, "wb/t1/s/a"), "wb/t1/s/")


def _routing(open: List[OpenPrefix], live: List[String]) -> OutboxRouting:
    return OutboxRouting(True, open.copy(), List[OrderedPolicy](), live.copy())


def _claimed_prefix(claims: Optional[UInt32]) -> OpenPrefix:
    """The prefix `wb/`, with claim segments `claims`."""
    return OpenPrefix(String("wb/"), _no_order(), claims)


def test_a_key_of_a_claimed_prefix_with_too_few_segments_goes_through() raises:
    """Asserts that a key under a prefix with claim segments that has none of
    its own (too few segments) has no gate whatever claims the node holds, so
    it is never taken behind.

    Catches: a key under a claimed prefix taken behind without a claimable
    prefix to hold the claim on."""
    var open = List[OpenPrefix]()
    open.append(_claimed_prefix(_segments(1)))
    var live = List[String]()
    live.append(String("wb/t1/"))
    var routing = _routing(open^, live^)
    for key in ["wb/a", "wb/t1", "wb//a"]:
        assert_false(Bool(routing.gate_for(String(key))), String(key))


def test_a_gate_is_the_live_claim_of_the_claimable_prefix_and_free_where_no_claim_is_needed() raises:
    """Asserts `gate_for`: the claim held for a key under a prefix with claim
    segments, none for a claimable prefix the node holds no claim on, free
    under an open prefix with no claim segments (also for 0) and for a key
    under no open prefix.

    Catches: a claim on one claimable prefix letting a write of another be
    taken behind; a key that needs no claim refused; zero claim segments taken
    as a claim on the prefix itself."""
    var open = List[OpenPrefix]()
    open.append(_claimed_prefix(_segments(1)))
    open.append(OpenPrefix(String("free/"), _no_order(), _no_segments()))
    open.append(OpenPrefix(String("zero/"), _no_order(), _segments(0)))
    var live = List[String]()
    live.append(String("wb/t0/"))
    live.append(String("wb/t1/"))
    var routing = _routing(open^, live^)
    var held = routing.gate_for("wb/t1/a")
    assert_true(Bool(held))
    assert_false(held.value().free)
    assert_equal(held.value().prefix, "wb/t1/")
    assert_false(Bool(routing.gate_for("wb/t2/a")))
    for key in ["other/a", "free/a", "free/", "zero/a", "zero/"]:
        var free = routing.gate_for(String(key))
        assert_true(Bool(free), String(key))
        assert_true(free.value().free, String(key))
        assert_equal(free.value().prefix, "", String(key))


def test_the_longest_open_prefix_holds_a_key() raises:
    """Asserts `open_prefix_for`: none with no open prefix or none holding the
    key, the longest holding prefix, and the last of two of the same prefix.

    Catches: the first matching prefix winning over a longer one; a prefix that
    does not hold the key chosen; the first of two equal prefixes winning."""
    assert_false(Bool(open_prefix_for(List[OpenPrefix](), "a/b")))
    var open = List[OpenPrefix]()
    open.append(OpenPrefix(String("a/"), _no_order(), _no_segments()))
    open.append(OpenPrefix(String("a/b/"), _order("log"), _segments(2)))
    open.append(OpenPrefix(String("c/"), _no_order(), _no_segments()))
    var short = open_prefix_for(open, "a/x")
    assert_equal(short.value().prefix, "a/")
    assert_false(Bool(short.value().order))
    assert_false(Bool(short.value().claim_segments))
    var long = open_prefix_for(open, "a/b/x")
    assert_equal(long.value().prefix, "a/b/")
    assert_equal(long.value().order.value(), "log")
    assert_equal(long.value().claim_segments.value(), UInt32(2))
    assert_false(Bool(open_prefix_for(open, "z/x")))
    open.append(OpenPrefix(String("c/"), _order("last"), _no_segments()))
    var last = open_prefix_for(open, "c/x")
    assert_equal(last.value().order.value(), "last")


def test_an_order_group_is_the_one_named_or_the_policys_own() raises:
    """Asserts `order_group` and `copy_group`: the group an `order` names is
    `order:<name>`, a policy with none (or an empty one) has its own,
    `prefix:<prefix>`, and a record's group follows its header, with the open
    prefix's own for a header that names none and the empty prefix's for a
    record under no open prefix.

    Catches: an empty order taken as a group named by nothing; a header's group
    ignored for the open prefix's order."""
    assert_equal(order_group("wb/", _order("log")).name, "order:log")
    assert_equal(order_group("wb/", _no_order()).name, "prefix:wb/")
    assert_equal(order_group("wb/", _order("")).name, "prefix:wb/")
    var open = Optional[OpenPrefix](OpenPrefix(String("wb/"), _order("log"), _no_segments()))
    assert_equal(copy_group(open, "").name, "prefix:wb/")
    assert_equal(copy_group(open, "log").name, "order:log")
    assert_equal(copy_group(None, "").name, "prefix:")
    assert_equal(copy_group(None, "log").name, "order:log")


def test_the_order_group_of_a_key_is_that_of_the_longest_policy_that_holds_it() raises:
    """Asserts `group_of`: the group of the policy whose prefix is the longest
    that holds the key, the group named by its `order` if it names one, and for
    a key no policy holds the group of the empty prefix.

    Catches: the group of a shorter policy taken for a key a longer one holds;
    an `order` ignored; a key held by no policy refused a group."""
    var policies = List[OrderedPolicy]()
    _add(policies, "cas/", "")
    _add(policies, "tables/", "lance")
    _add(policies, "tables/hot/", "")
    assert_equal(group_of(policies, "cas/a").name, "prefix:cas/")
    assert_equal(group_of(policies, "tables/a").name, "order:lance")
    assert_equal(group_of(policies, "tables/hot/a").name, "prefix:tables/hot/")
    assert_equal(group_of(policies, "other/a").name, "prefix:")
    assert_equal(group_of(List[OrderedPolicy](), "a").name, "prefix:")
    var repeated = List[OrderedPolicy]()
    _add(repeated, "x/", "first")
    _add(repeated, "x/", "second")
    assert_equal(group_of(repeated, "x/a").name, "order:second")


def test_a_group_under_a_prefix_and_a_group_by_name_are_found_only_where_a_policy_has_them() raises:
    """Asserts `group_under` (the group of the policy that holds the keys under
    a prefix, none when no policy holds it) and `named_group` (the group a
    policy names with its `order`, none when none does).

    Catches: a prefix no policy holds given a group; an order name that no
    policy has given a group; the group of a name not spelled with its
    `order:` prefix."""
    var policies = List[OrderedPolicy]()
    _add(policies, "cas/", "")
    _add(policies, "tables/", "lance")
    assert_equal(group_under(policies, "cas/").value().name, "prefix:cas/")
    assert_equal(group_under(policies, "cas/sub/").value().name, "prefix:cas/")
    assert_equal(group_under(policies, "tables/").value().name, "order:lance")
    assert_false(Bool(group_under(policies, "other/")))
    assert_false(Bool(group_under(List[OrderedPolicy](), "cas/")))
    assert_equal(named_group(policies, "lance").value().name, "order:lance")
    assert_false(Bool(named_group(policies, "log")))
    assert_false(Bool(named_group(policies, "cas/")))
    assert_false(Bool(named_group(List[OrderedPolicy](), "lance")))


def test_an_outbox_counts_the_writes_it_sent_through() raises:
    """Asserts that `not_open` and `unclaimed` each count one write, apart.

    Catches: the two counters sharing one count."""
    var routing = _routing(List[OpenPrefix](), List[String]())
    assert_equal(routing.not_open_count, UInt64(0))
    assert_equal(routing.unclaimed_count, UInt64(0))
    routing.not_open()
    routing.not_open()
    routing.unclaimed()
    assert_equal(routing.not_open_count, UInt64(2))
    assert_equal(routing.unclaimed_count, UInt64(1))


def main() raises:
    test_a_claimable_prefix_is_the_policy_prefix_and_k_segments()
    test_a_key_with_too_few_segments_is_never_claimed()
    test_a_key_of_a_claimed_prefix_with_too_few_segments_goes_through()
    test_a_gate_is_the_live_claim_of_the_claimable_prefix_and_free_where_no_claim_is_needed()
    test_the_longest_open_prefix_holds_a_key()
    test_an_order_group_is_the_one_named_or_the_policys_own()
    test_the_order_group_of_a_key_is_that_of_the_longest_policy_that_holds_it()
    test_a_group_under_a_prefix_and_a_group_by_name_are_found_only_where_a_policy_has_them()
    test_an_outbox_counts_the_writes_it_sent_through()
    print("test_route_groups: PASS")
