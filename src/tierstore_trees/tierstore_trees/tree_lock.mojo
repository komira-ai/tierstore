# =============================================================================
# tree_lock.mojo: the names and the times of the locks of a folder
# (crates/tierstore/src/server/verbs/tree_lock.rs; docs/design/
# trees-for-users.md, section 5.4). The holding itself, which writes, renews
# and deletes them, is `Put`'s (tree_put.mojo), which makes every request.
#
# A lock is the empty object `<folder>locks/<kind>-<expiry>-<random>`: its
# kind (`put` or `gc`), the time it lapses in milliseconds since 1970, twenty
# digits, on the clock of its holder, and a random number, sixteen lower-case
# hex digits. A holder writes a lock that lapses half an hour ahead, writes a
# new one every five minutes and deletes the one before; when fifteen minutes
# pass with no new lock, its hold has lapsed and it takes the lock again. A
# lock of the other kind makes a holder wait while it counts: from an hour
# before its time (a time further ahead is a clock that is wrong, and counts
# for nothing) to half an hour after it.
# =============================================================================

from std.collections import Optional

comptime MINUTE_MS: UInt64 = 60_000
comptime AHEAD_MS: UInt64 = 30 * MINUTE_MS
"""A lock lapses this long after it is written."""
comptime RENEW_MS: UInt64 = 5 * MINUTE_MS
"""A holder writes a new lock this often."""
comptime LAPSE_MS: UInt64 = 15 * MINUTE_MS
"""A hold with no new lock for longer than this has lapsed."""
comptime COUNTS_PAST_MS: UInt64 = 30 * MINUTE_MS
"""A lock counts this long after its time."""
comptime TOO_FAR_MS: UInt64 = 60 * MINUTE_MS
"""A lock whose time is further ahead than this counts for nothing."""


struct LockKind(Equatable, ImplicitlyCopyable, Movable):
    """Who holds a lock: a put or a collection."""

    var _gc: Bool

    comptime PUT = LockKind(False)
    comptime GC = LockKind(True)

    def __init__(out self, gc: Bool):
        self._gc = gc

    def __eq__(self, other: Self) -> Bool:
        return self._gc == other._gc

    def word(self) -> String:
        """`put` or `gc`, as in the lock's name."""
        return String("gc") if self._gc else String("put")

    def other(self) -> LockKind:
        """The kind that makes this one wait."""
        return LockKind(not self._gc)

    def shortest_wait_ms(self) -> UInt64:
        """The shortest wait while the other's lock counts."""
        return UInt64(120_000) if self._gc else UInt64(30_000)

    def longest_wait_ms(self) -> UInt64:
        """The longest wait while the other's lock counts."""
        return UInt64(300_000) if self._gc else UInt64(90_000)

    def waiting(self) -> String:
        """What a holder says when it waits."""
        return String("waiting for a put") if self._gc else String("waiting for a collection")

    def verb(self) -> String:
        """The command whose lines a holder's notices are."""
        return String("tierstore tree gc") if self._gc else String("tierstore tree put")


@fieldwise_init
struct Lock(ImplicitlyCopyable, Movable):
    """What a lock's name says: its kind and its time."""

    var kind: LockKind
    var expiry: UInt64


def _padded(value: UInt64, width: Int, digits: String) -> String:
    """`value` in the base of `digits`, zero padded to `width`."""
    var base = UInt64(digits.byte_length())
    var out = List[UInt8](length=width, fill=digits.as_bytes()[0])
    var rest = value
    var i = width - 1
    while rest > 0 and i >= 0:
        out[i] = digits.as_bytes()[Int(rest % base)]
        rest //= base
        i -= 1
    return String(unsafe_from_utf8=Span(out))


def _twenty_digits(value: UInt64) -> String:
    """`value` in decimal, twenty digits."""
    return _padded(value, 20, "0123456789")


def lock_name(kind: LockKind, expiry: UInt64, random: UInt64) -> String:
    """The name of a lock, below `<folder>locks/`."""
    return String(kind.word(), "-", _twenty_digits(expiry), "-", _padded(random, 16, "0123456789abcdef"))


def _all_of(text: String, digits: String) -> Bool:
    for b in text.as_bytes():
        var found = False
        for d in digits.as_bytes():
            if b == d:
                found = True
        if not found:
            return False
    return True


def _decimal(text: String) -> Optional[UInt64]:
    """Twenty decimal digits as a number, none past 64 bits."""
    var value = UInt64(0)
    for b in text.as_bytes():
        var digit = UInt64(b - 48)
        if value > (UInt64.MAX - digit) // 10:
            return None
        value = value * 10 + digit
    return value


def parse_lock(name: String) -> Optional[Lock]:
    """The lock a name below `<folder>locks/` is, or none for a name in
    another form."""
    var parts = name.split("-")
    if len(parts) != 3:
        return None
    var kind: LockKind
    if parts[0] == "put":
        kind = LockKind.PUT
    elif parts[0] == "gc":
        kind = LockKind.GC
    else:
        return None
    var expiry = String(parts[1])
    var random = String(parts[2])
    if expiry.byte_length() != 20 or not _all_of(expiry, "0123456789"):
        return None
    if random.byte_length() != 16 or not _all_of(random, "0123456789abcdef"):
        return None
    var time = _decimal(expiry)
    if not time:
        return None
    return Lock(kind, time.value())


def counts(expiry: UInt64, now: UInt64) -> Bool:
    """Whether a lock of time `expiry` counts at `now`."""
    var ahead = now + TOO_FAR_MS if now <= UInt64.MAX - TOO_FAR_MS else UInt64.MAX
    var past = expiry + COUNTS_PAST_MS if expiry <= UInt64.MAX - COUNTS_PAST_MS else UInt64.MAX
    return expiry <= ahead and now <= past
