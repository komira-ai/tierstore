# =============================================================================
# write_behind_route.mojo: where a `PUT` or `DELETE` of an object goes on a
# node with an outbox: behind, or through after the barrier of its order
# group (the Rust release's crates/tierstore/src/server/ack.rs `route_of`,
# `behind_of` and `barrier_of`, with the open prefixes and order groups of
# crates/tierstore/src/server/outbox/node/settings.rs and the order groups of
# crates/tierstore/src/server/outbox/node/barrier.rs, and the claimable prefix
# of crates/tierstore/src/server/outbox/claims/prefix.rs;
# docs/design/ack-levels.md 5.2, docs/design/write-behind-ownership.md 4.1).
#
# The node is a value (`AckNode`): whether it has a local cache and what the
# cache says of levels, and the outbox's routing facts (`OutboxRouting`):
# whether this process owns it (holds the cache lock), the prefixes open to
# write-behind, every policy's order group, and which claimable prefixes the
# node holds a live claim on (a plain list the caller gives: claims are not
# part of this module). `route_of` counts, on the outbox, a write that asked
# for `page` or `disk` and went through (`not_open`, `unclaimed`).
# =============================================================================

from .ack_levels import AckCache, AckLevel, ack_set_for
from .outbox_seq import OrderGroup

comptime _SLASH: UInt8 = 47


struct OpenPrefix(Copyable, Movable):
    """A prefix whose keys may be written behind: a policy with
    `writers = "node"`, the order group it names (`order`; none: its own) and
    its claim segments."""

    # The policy's prefix.
    var prefix: String
    # The order group it names; none for its own.
    var order: Optional[String]
    # `k` of `policy.claim_segments`: a key is written behind only under a
    # claimable prefix, the prefix and `k` more segments, that the node holds
    # a live claim on. None (also for 0) for a prefix with no claim segments.
    var claim_segments: Optional[UInt32]

    def __init__(out self, var prefix: String, var order: Optional[String], claim_segments: Optional[UInt32]):
        self.prefix = prefix^
        self.order = order^
        self.claim_segments = claim_segments
        if claim_segments and claim_segments.value() == 0:
            self.claim_segments = None


@fieldwise_init
struct OrderedPolicy(Copyable, Movable):
    """A policy's prefix and the order group it names with `order` (none: its
    own), for the order group of a barrier's key."""

    var prefix: String
    var order: Optional[String]


@fieldwise_init
struct WriteBehind(Copyable, Movable):
    """Where a write goes behind: its level (`page` or `disk`) and the open
    prefix its key is under."""

    var level: AckLevel
    var open: OpenPrefix


@fieldwise_init
struct ClaimGate(Copyable, Movable):
    """The claim a write may go behind under: the node holds a live claim on
    `prefix`, or the key needs none (`prefix` is then empty and `free` is
    true)."""

    var free: Bool
    var prefix: String


struct OutboxRouting(Copyable, Movable):
    """What the route needs of the outbox of a node."""

    # Whether this process owns the outbox: it holds the cache lock. One that
    # handed the lock over keeps its stopped outbox, which takes no write.
    var owned: Bool
    # The prefixes open to write-behind.
    var open: List[OpenPrefix]
    # Every policy's prefix and the order group it names.
    var ordered: List[OrderedPolicy]
    # The claimable prefixes the node holds a live claim on.
    var live_claims: List[String]
    # The writes that asked for `page` or `disk` of a key under no open
    # prefix and went through.
    var not_open_count: UInt64
    # The writes that asked for `page` or `disk` under a prefix with claim
    # segments the node holds no live claim for, and went through.
    var unclaimed_count: UInt64

    def __init__(
        out self,
        owned: Bool,
        var open: List[OpenPrefix],
        var ordered: List[OrderedPolicy],
        var live_claims: List[String],
    ):
        self.owned = owned
        self.open = open^
        self.ordered = ordered^
        self.live_claims = live_claims^
        self.not_open_count = 0
        self.unclaimed_count = 0

    def not_open(mut self):
        """Counts a write that asked for `page` or `disk` of a key under no
        open prefix: it went through."""
        self.not_open_count += 1

    def unclaimed(mut self):
        """Counts a write that asked for `page` or `disk` that goes through
        for want of a live claim on its claimable prefix."""
        self.unclaimed_count += 1

    def open_for(self, key: String) -> Optional[OpenPrefix]:
        """The open prefix `key` is under, if one is: the longest that holds
        it."""
        return open_prefix_for(self.open, key)

    def gate_for(self, key: String) -> Optional[ClaimGate]:
        """The claim a write of `key` may go behind under: free under an open
        prefix with no claim segments (or under none), the live claim on its
        claimable prefix under one with them; none when the node holds no live
        claim on it, or the key has no claimable prefix."""
        var open = self.open_for(key)
        if not open:
            return Optional[ClaimGate](ClaimGate(True, String()))
        var segments = open.value().claim_segments
        if not segments:
            return Optional[ClaimGate](ClaimGate(True, String()))
        var prefix = claimable_prefix(open.value().prefix, segments.value(), key)
        if not prefix:
            return None
        for i in range(len(self.live_claims)):
            if self.live_claims[i] == prefix.value():
                return Optional[ClaimGate](ClaimGate(False, prefix.value().copy()))
        return None


@fieldwise_init
struct AckNode(Copyable, Movable):
    """The node a request reaches: its local cache, if it has one (an outbox
    is the cache's, so a node without a cache has none to route to), and the
    outbox's routing facts, if the cache has an outbox."""

    var cache: Optional[AckCache]
    var outbox: Optional[OutboxRouting]


struct RouteGoes(Copyable, Movable):
    """Where `behind_of` sends a write: behind, through as a write at `hot`
    for want of a live claim, or through at the level asked."""

    var _kind: UInt8
    # The level and open prefix of a write that goes behind.
    var behind: Optional[WriteBehind]

    def __init__(out self, *, _kind: UInt8, var behind: Optional[WriteBehind]):
        """Private (`goes_behind`, `unclaimed` and `through` are the only
        ways in): it does not check the kind."""
        self._kind = _kind
        self.behind = behind^

    @staticmethod
    def goes_behind(var write: WriteBehind) -> RouteGoes:
        """Behind, there."""
        return RouteGoes(_kind=0, behind=Optional[WriteBehind](write^))

    @staticmethod
    def unclaimed() -> RouteGoes:
        """Through, as a write at `hot`: the node holds no live claim on the
        key's claimable prefix, or the key has none."""
        return RouteGoes(_kind=1, behind=None)

    @staticmethod
    def through() -> RouteGoes:
        """Through, at the level asked."""
        return RouteGoes(_kind=2, behind=None)

    def is_behind(self) -> Bool:
        return self._kind == 0

    def is_unclaimed(self) -> Bool:
        return self._kind == 1

    def is_through(self) -> Bool:
        return self._kind == 2


@fieldwise_init
struct WriteRoute(Copyable, Movable):
    """Where a `PUT` or `DELETE` of an object goes: behind, or through after
    the barrier of its order group; neither for a write on a node with no
    outbox."""

    # The level and the open prefix, for a write that goes behind.
    var behind: Optional[WriteBehind]
    # The order group the write is a barrier of, for a write at `hot` or
    # `cold`, or at no level, on a node that owns an outbox.
    var barrier: Optional[OrderGroup]


def order_group(prefix: String, order: Optional[String]) -> OrderGroup:
    """The copier's name of an order group: the one `order` names, if it names
    one (not empty), or else the own group of the policy of `prefix`."""
    if order and order.value().byte_length() > 0:
        return OrderGroup(String("order:", order.value()))
    return OrderGroup(String("prefix:", prefix))


def copy_group(open: Optional[OpenPrefix], header_group: String) -> OrderGroup:
    """The copier's name of the order group of a record under `open` whose
    header names `header_group` (empty for the policy's own)."""
    var prefix = String()
    if open:
        prefix = open.value().prefix.copy()
    return order_group(prefix, Optional[String](header_group.copy()))


def open_prefix_for(open: List[OpenPrefix], key: String) -> Optional[OpenPrefix]:
    """The longest prefix of `open` that holds `key`; of two of the same
    prefix, the last."""
    var found = Optional[OpenPrefix]()
    var longest = -1
    for i in range(len(open)):
        var length = open[i].prefix.byte_length()
        if key.startswith(open[i].prefix) and length >= longest:
            longest = length
            found = Optional[OpenPrefix](open[i].copy())
    return found^


def _policy_of(ordered: List[OrderedPolicy], key: String) -> Optional[Int]:
    """The index of the policy whose prefix is the longest that holds `key`;
    of two of the same prefix, the last."""
    var found = Optional[Int]()
    var longest = -1
    for i in range(len(ordered)):
        var length = ordered[i].prefix.byte_length()
        if key.startswith(ordered[i].prefix) and length >= longest:
            longest = length
            found = Optional[Int](i)
    return found


def group_of(ordered: List[OrderedPolicy], key: String) -> OrderGroup:
    """The order group of `key`: that of the policy whose prefix is the
    longest that holds it, and for a key that no policy holds, the group its
    records are copied in (the own group of the empty prefix)."""
    var policy = _policy_of(ordered, key)
    if not policy:
        return order_group(String(), None)
    return order_group(ordered[policy.value()].prefix, ordered[policy.value()].order)


def group_under(ordered: List[OrderedPolicy], prefix: String) -> Optional[OrderGroup]:
    """The order group of the policy that holds the keys under `prefix`, if
    one does."""
    var policy = _policy_of(ordered, prefix)
    if not policy:
        return None
    return Optional[OrderGroup](order_group(ordered[policy.value()].prefix, ordered[policy.value()].order))


def named_group(ordered: List[OrderedPolicy], name: String) -> Optional[OrderGroup]:
    """The order group a policy names `name` with its `order`, if one does."""
    for i in range(len(ordered)):
        if ordered[i].order and ordered[i].order.value() == name:
            return Optional[OrderGroup](order_group(String(), Optional[String](name.copy())))
    return None


def claimable_prefix(policy: String, segments: UInt32, key: String) -> Optional[String]:
    """The claimable prefix of `key` under the policy of prefix `policy` and
    `segments` claim segments: `policy` and the first `segments` segments of
    the rest of `key`, each with the `/` that ends it. None when `key` is not
    under `policy`, has no more than `segments` segments below it, or one of
    those segments is empty (`a//b`): such a key is never claimed."""
    if not key.startswith(policy):
        return None
    var bytes = key.as_bytes()
    var end = len(bytes)
    var at = policy.byte_length()
    for _ in range(Int(segments)):
        var slash = at
        while slash < end and bytes[slash] != _SLASH:
            slash += 1
        if slash == end or slash == at:
            return None
        at = slash + 1
    if at >= end:
        return None
    return Optional[String](String(key[byte=0:at]))


def behind_of(mut node: AckNode, key: String, asked: Optional[AckLevel]) -> RouteGoes:
    """Where a write of `key` that asked for `asked` (or none) goes behind: on
    a node whose cache owns an outbox, under a prefix open to write-behind, at
    `page` or `disk`, asked or set by the key's policy, and, under a prefix
    with claim segments, while the node holds a live claim on the key's
    claimable prefix. Through for any other write, and for one that the front
    refuses because another process owns the outbox. A write at `page` or
    `disk` of a key under no open prefix goes through, and the outbox counts it
    (`not_open`); one under a prefix with claim segments the node holds no
    claim for goes through as a write at `hot`, and the outbox counts it
    (`unclaimed`)."""
    if not node.cache:
        return RouteGoes.through()
    var level = asked.copy()
    if not asked:
        level = ack_set_for(node.cache.value().policies, key)
    if not level:
        return RouteGoes.through()
    if level.value() != AckLevel.PAGE and level.value() != AckLevel.DISK:
        return RouteGoes.through()
    if not node.outbox or not node.outbox.value().owned:
        return RouteGoes.through()
    var open = node.outbox.value().open_for(key)
    if not open:
        # The write asked for `page` or `disk` and is written through: no
        # prefix is open to it.
        node.outbox.value().not_open()
        return RouteGoes.through()
    if not node.outbox.value().gate_for(key):
        node.outbox.value().unclaimed()
        return RouteGoes.unclaimed()
    return RouteGoes.goes_behind(WriteBehind(level.value(), open.take()))


def barrier_of(node: AckNode, key: String, asked: Optional[AckLevel]) -> Optional[OrderGroup]:
    """The order group a write of `key` that asked for `asked` (or none) is a
    barrier of: on a node whose cache has an outbox it owns, a write whose
    level, asked or set by the key's policy, is `hot`, `cold` or none. A write
    that asked for `page` or `disk` names nothing, and is no barrier wherever
    it goes."""
    if not node.cache:
        return None
    var level = asked.copy()
    if not asked:
        level = ack_set_for(node.cache.value().policies, key)
    if level and level.value() < AckLevel.HOT:
        return None
    if not node.outbox or not node.outbox.value().owned:
        return None
    return Optional[OrderGroup](group_of(node.outbox.value().ordered, key))


def route_of(mut node: AckNode, key: String, asked: Optional[AckLevel]) -> WriteRoute:
    """Where a `PUT` or `DELETE` of the object `key` that asked for `asked`
    (or none) goes: behind (`behind_of`), or through after its barrier
    (`barrier_of`). A write at `page` or `disk` that may not go behind for
    want of the node's claim on its key's claimable prefix goes through as a
    write at `hot` does, after its barrier, and is answered at the level the
    node's writes reach."""
    var goes = behind_of(node, key, asked)
    if goes.is_behind():
        return WriteRoute(goes.behind.copy(), None)
    if goes.is_unclaimed():
        return WriteRoute(None, barrier_of(node, key, Optional[AckLevel](AckLevel.HOT)))
    return WriteRoute(None, barrier_of(node, key, asked))
