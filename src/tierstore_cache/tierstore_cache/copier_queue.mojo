# =============================================================================
# copier_queue.mojo: the records the copier holds and the rules of which one
# may start: sequence order, one record of a key at a time, the retry times,
# the cancellations of a delete, the watermarks and what a barrier still waits
# for. No I/O and no clock: the caller gives the time (in milliseconds).
#
# A port of crates/tierstore/src/outbox_copier/queue.rs, with `retry_delay` of
# crates/tierstore/src/entry_reconciler/backoff.rs. The Rust maps and sets are
# indexes whose pass or start costs O(log n), as a BTreeMap's does, so a
# backlog of `max_records` records drains in O(n log n): the records sit in
# slots found by number through a hash map, the order of the numbers is a
# `CopyRun`, each key's and each group's numbers are a `CopyRun` found by name
# through a hash map, and `ready` and `delayed` are `CopyDueHeap`s. Only
# `kept` is a sorted list: a record is kept for the operator, usually after
# the kept ones before it, so an insert moves nothing then, and a drop is the
# operator's. At most `max_records` records are held (`commit` refuses the
# next), so no index holds more than that.
# =============================================================================

from .copier_copy import AttemptEnd
from .copier_failure import CopyFailure
from .copier_index import CopyDueHeap, CopyRun
from .copier_values import (
    BarrierHold,
    BarrierScope,
    BarrierWaits,
    CopierCommitError,
    CopierCounts,
    CopierDropError,
    CopyAction,
    CopyRecord,
    KeptRecord,
    KeptWhy,
    Passed,
    PassedRecord,
)
from .outbox_seq import OrderGroup, OutboxSeq

comptime _WAITING = UInt8(0)
comptime _IN_FLIGHT = UInt8(1)
comptime _KEPT = UInt8(2)


def copier_retry_delay_ms(min_ms: UInt64, max_ms: UInt64, failures: UInt32) -> UInt64:
    """The delay before an item that has now failed `failures` times in a row
    (at least one) is tried again: `min_ms`, doubled for each failure after the
    first, and at most `max_ms`. A `failures` of 0 is a first failure."""
    var doublings = (failures - 1) if failures > 0 else UInt32(0)
    if doublings > 20:
        doublings = 20
    var factor = UInt64(1) << UInt64(doublings)
    var wait = UInt64.MAX if min_ms > UInt64.MAX // factor else min_ms * factor
    return wait if wait < max_ms else max_ms


def _sat_add(a: UInt64, b: UInt64) -> UInt64:
    if b > UInt64.MAX - a:
        return UInt64.MAX
    return a + b


def _lower_bound(items: List[OutboxSeq], seq: OutboxSeq) -> Int:
    """The place of the first number of the sorted `items` that is not before
    `seq`."""
    var lo = 0
    var hi = len(items)
    while lo < hi:
        var mid = (lo + hi) // 2
        if items[mid] < seq:
            lo = mid + 1
        else:
            hi = mid
    return lo


struct _Entry(Copyable, Movable):
    var record: CopyRecord
    var state: UInt8
    """`_WAITING`: not in flight; it starts when it is the first record of its
    key and its retry time, if it has one, has come. `_IN_FLIGHT`: an attempt
    is in flight. `_KEPT`: kept for the operator, for `why`."""
    var why: Optional[KeptWhy]
    var failures: UInt32
    """How many attempts in a row have failed."""

    def __init__(out self, var record: CopyRecord):
        self.record = record^
        self.state = _WAITING
        self.why = Optional[KeptWhy]()
        self.failures = 0

    @staticmethod
    def vacant() -> _Entry:
        """What a freed slot holds: no key, no body."""
        return _Entry(CopyRecord(OutboxSeq.ZERO, String(), OrderGroup(String()), CopyAction.delete()))


struct _Chain(Copyable, Movable):
    """One key's records, in sequence order; the first is the only one that
    may run."""

    var key: String
    var seqs: CopyRun

    def __init__(out self, key: String):
        self.key = key
        self.seqs = CopyRun()


struct _Members(Copyable, Movable):
    """One group's records, in sequence order."""

    var group: OrderGroup
    var seqs: CopyRun

    def __init__(out self, group: OrderGroup):
        self.group = group.copy()
        self.seqs = CopyRun()


struct _KeptItem(Copyable, Movable):
    var seq: OutboxSeq
    var group: OrderGroup
    var record: KeptRecord

    def __init__(out self, seq: OutboxSeq, group: OrderGroup, var record: KeptRecord):
        self.seq = seq
        self.group = group.copy()
        self.record = record^


struct CopyQueue(Movable):
    """The records that have not passed, and the indexes over them (module
    header)."""

    var _max_records: Int
    var _last: OutboxSeq
    var _entries: List[_Entry]
    var _entry_free: List[Int]
    var _entry_at: Dict[UInt64, Int]
    var _order: CopyRun
    var _chains: List[_Chain]
    var _chain_free: List[Int]
    var _chain_at: Dict[String, Int]
    var _members: List[_Members]
    var _member_free: List[Int]
    var _member_at: Dict[String, Int]
    var _kept: List[_KeptItem]
    var _ready: CopyDueHeap
    var _delayed: CopyDueHeap
    var _in_flight: Int
    var _counts: CopierCounts
    var _passed: List[PassedRecord]
    var _refusing: Bool

    def __init__(out self, max_records: Int):
        """A queue that holds at most `max_records` records."""
        self._max_records = max_records
        self._last = OutboxSeq.ZERO
        self._entries = List[_Entry]()
        self._entry_free = List[Int]()
        self._entry_at = Dict[UInt64, Int]()
        self._order = CopyRun()
        self._chains = List[_Chain]()
        self._chain_free = List[Int]()
        self._chain_at = Dict[String, Int]()
        self._members = List[_Members]()
        self._member_free = List[Int]()
        self._member_at = Dict[String, Int]()
        self._kept = List[_KeptItem]()
        self._ready = CopyDueHeap()
        self._delayed = CopyDueHeap()
        self._in_flight = 0
        self._counts = CopierCounts()
        self._passed = List[PassedRecord]()
        self._refusing = False

    # ---- Finding ----

    def _slot(self, seq: OutboxSeq) -> Int:
        """The slot of record `seq` in `_entries`, or -1."""
        return self._entry_at.get(seq.value, -1)

    def _chain_slot(self, key: String) -> Int:
        """The slot of `key`'s chain in `_chains`, or -1."""
        return self._chain_at.get(key, -1)

    def _member_slot(self, group: OrderGroup) -> Int:
        """The slot of `group`'s members in `_members`, or -1."""
        return self._member_at.get(group.name, -1)

    def _is_waiting(self, seq: OutboxSeq) -> Bool:
        var slot = self._slot(seq)
        return slot >= 0 and self._entries[slot].state == _WAITING

    def _remove_kept(mut self, seq: OutboxSeq):
        var lo = 0
        var hi = len(self._kept)
        while lo < hi:
            var mid = (lo + hi) // 2
            if self._kept[mid].seq < seq:
                lo = mid + 1
            else:
                hi = mid
        if lo < len(self._kept) and self._kept[lo].seq == seq:
            _ = self._kept.pop(lo)

    # ---- Taking and starting ----

    def commit(mut self, var record: CopyRecord) raises CopierCommitError:
        """Takes `record`; a delete first cancels its key's records that are
        waiting (neither in flight nor kept). Raises `CopierCommitError` if its
        number is not after the last taken or the queue holds as many records
        as it may; nothing is taken then."""
        if record.seq <= self._last:
            raise CopierCommitError.out_of_order(record.seq, record.key, self._last)
        if self._order.count() >= self._max_records:
            raise CopierCommitError.full(record.seq, record.key, self._max_records)
        if record.is_delete():
            self._cancel_waiting(record.key)
        var seq = record.seq
        self._last = seq
        var chain = self._chain_slot(record.key)
        if chain < 0:
            if len(self._chain_free) > 0:
                chain = self._chain_free.pop()
                self._chains[chain] = _Chain(record.key)
            else:
                chain = len(self._chains)
                self._chains.append(_Chain(record.key))
            self._chain_at[record.key] = chain
        self._chains[chain].seqs.append(seq)
        if self._chains[chain].seqs.count() == 1:
            self._ready.push(0, seq)
        var members = self._member_slot(record.group)
        if members < 0:
            if len(self._member_free) > 0:
                members = self._member_free.pop()
                self._members[members] = _Members(record.group)
            else:
                members = len(self._members)
                self._members.append(_Members(record.group))
            self._member_at[record.group.name] = members
        self._members[members].seqs.append(seq)
        self._order.append(seq)
        var slot: Int
        if len(self._entry_free) > 0:
            slot = self._entry_free.pop()
            self._entries[slot] = _Entry(record^)
        else:
            slot = len(self._entries)
            self._entries.append(_Entry(record^))
        self._entry_at[seq.value] = slot

    def _cancel_waiting(mut self, key: String):
        """Passes as cancelled each record of `key` that is waiting."""
        var chain = self._chain_slot(key)
        if chain < 0:
            return
        var waiting = List[OutboxSeq]()
        var at = self._chains[chain].seqs.begin()
        while at < self._chains[chain].seqs.end():
            var seq = self._chains[chain].seqs.at(at)
            if self._is_waiting(seq):
                waiting.append(seq)
            at = self._chains[chain].seqs.next_held(at + 1)
        for i in range(len(waiting)):
            self._retire(waiting[i], Passed.cancelled())

    def start(mut self, now: UInt64, parallel: Int) -> List[CopyRecord]:
        """The records that start now, at most so many that `parallel` are in
        flight, in sequence order; each is in flight until `finish`."""
        while True:
            var top = self._delayed.peek()
            if not Bool(top) or top.value().due > now:
                break
            var due = self._delayed.pop()
            self._ready.push(0, due.value().seq)
        var free = parallel - self._in_flight if parallel > self._in_flight else 0
        var started = List[CopyRecord]()
        for _ in range(free):
            var item = self._ready.pop()
            if not Bool(item):
                break
            var slot = self._slot(item.value().seq)
            self._entries[slot].state = _IN_FLIGHT
            started.append(self._entries[slot].record.copy())
        self._in_flight += len(started)
        return started^

    def next_due(self) -> Optional[UInt64]:
        """The time the first record that waits for a retry may start."""
        var top = self._delayed.peek()
        if not Bool(top):
            return Optional[UInt64]()
        return Optional[UInt64](top.value().due)

    def finish(mut self, seq: OutboxSeq, end: AttemptEnd, now: UInt64, retry_min_ms: UInt64, retry_max_ms: UInt64):
        """The end of the attempt of record `seq`, at `now`: it passes, is
        kept, or waits its retry delay (`retry_min_ms` doubling to
        `retry_max_ms`), unless a delete of its key waits behind it, in which
        case it is cancelled. A record that is not in flight is left as it
        is."""
        var slot = self._slot(seq)
        if slot < 0 or self._entries[slot].state != _IN_FLIGHT:
            return
        self._in_flight -= 1
        if end.is_passed():
            self._refusing = False
            self._retire(seq, end.how)
        elif end.is_kept():
            self._failed(CopyFailure.of_kept(end.why))
            # A body that does not read back is the node's, not the upstream's
            # answer.
            self._refusing = self._refusing and end.why.is_read_back()
            var key = self._entries[slot].record.key
            var group = self._entries[slot].record.group.copy()
            self._kept_insert(_KeptItem(seq, group, KeptRecord(seq, key, end.why.copy())))
            self._entries[slot].state = _KEPT
            self._entries[slot].why = Optional[KeptWhy](end.why.copy())
        else:
            self._failed(CopyFailure.of_retry(end.error))
            self._refusing = True
            self._counts.failed_attempts += 1
            if self._deleted_later(self._entries[slot].record.key, seq):
                self._retire(seq, Passed.cancelled())
                return
            if self._entries[slot].failures != UInt32.MAX:
                self._entries[slot].failures += 1
            var wait = copier_retry_delay_ms(retry_min_ms, retry_max_ms, self._entries[slot].failures)
            self._entries[slot].state = _WAITING
            self._delayed.push(_sat_add(now, wait), seq)

    def _kept_insert(mut self, var item: _KeptItem):
        """Adds `item` among the kept, by number; looking from the last, so a
        record kept after the ones kept before it moves none."""
        var at = len(self._kept)
        while at > 0 and self._kept[at - 1].seq > item.seq:
            at -= 1
        self._kept.insert(at, item^)

    # ---- What a barrier asks ----

    def watermark(self, group: OrderGroup) -> OutboxSeq:
        """The highest number up to which every record of `group` has passed
        (the last number committed when none of it is left)."""
        var at = self._member_slot(group)
        if at < 0:
            return self._last
        var first = self._members[at].seqs.first().value()
        return OutboxSeq(first.value - 1)

    def last(self) -> OutboxSeq:
        """The number of the last record committed."""
        return self._last

    def hold(self, scope: BarrierScope, key: Optional[String], upto: OutboxSeq) -> Optional[BarrierHold]:
        """What holds a barrier that waits for the records of `scope` and of
        `key` numbered up to `upto`: one such record kept for the operator,
        or else one not passed yet. It looks only at the first record of the
        group and of the key, and at the kept records."""
        for i in range(len(self._kept)):
            if self._kept[i].seq > upto:
                break
            if scope.holds(self._kept[i].group, key, self._kept[i].record.key):
                return Optional[BarrierHold](BarrierHold.kept())
        var first = Optional[OutboxSeq]()
        if scope.is_all():
            first = self._order.first()
        else:
            var at = self._member_slot(scope.members())
            if at >= 0:
                first = self._members[at].seqs.first()
        if Bool(first) and first.value() <= upto:
            return Optional[BarrierHold](BarrierHold.waiting())
        if Bool(key):
            var chain = self._chain_slot(key.value())
            if chain >= 0 and self._chains[chain].seqs.first().value() <= upto:
                return Optional[BarrierHold](BarrierHold.waiting())
        return Optional[BarrierHold]()

    def waits(self, scope: BarrierScope, key: Optional[String], upto: OutboxSeq) -> BarrierWaits:
        """The records of `scope` and of `key` numbered up to `upto` that have
        not passed, counted, with the kept ones among them in sequence
        order."""
        var of_key = List[OutboxSeq]()
        if Bool(key):
            var chain = self._chain_slot(key.value())
            if chain >= 0:
                of_key = self._chains[chain].seqs.upto(upto)
        var of_scope = List[OutboxSeq]()
        if scope.is_all():
            of_scope = self._order.upto(upto)
        else:
            var at = self._member_slot(scope.members())
            if at >= 0:
                of_scope = self._members[at].seqs.upto(upto)
        var seqs = _merged(of_key, of_scope)
        var out = BarrierWaits(len(seqs))
        for i in range(len(self._kept)):
            var at = _lower_bound(seqs, self._kept[i].seq)
            if at < len(seqs) and seqs[at] == self._kept[i].seq:
                out.kept.append(self._kept[i].record.copy())
        return out^

    def kept(self) -> List[KeptRecord]:
        """The records kept for the operator, in sequence order."""
        var out = List[KeptRecord]()
        for i in range(len(self._kept)):
            out.append(self._kept[i].record.copy())
        return out^

    def refusing(self) -> Bool:
        """Whether the last attempt that ended with the upstream's answer
        failed for a reason that can pass."""
        return self._refusing

    def unpassed(self) -> Int:
        """The records that have not passed, the kept ones included."""
        return self._order.count()

    def in_flight(self) -> Int:
        """The records whose attempt is in flight."""
        return self._in_flight

    def counts(self) -> CopierCounts:
        """What the queue has counted."""
        return self._counts.copy()

    def take_passed(mut self) -> List[PassedRecord]:
        """The records that passed since the last call, in the order they
        passed."""
        var out = self._passed.copy()
        self._passed.clear()
        return out^

    # ---- Taking a record out ----

    def lose(mut self, seq: OutboxSeq) -> Bool:
        """Passes record `seq` as lost, unless its copy is in flight or it is
        not held: whether it did."""
        var slot = self._slot(seq)
        if slot < 0 or self._entries[slot].state == _IN_FLIGHT:
            return False
        self._retire(seq, Passed.lost())
        return True

    def drop_kept(mut self, seq: OutboxSeq) raises CopierDropError -> KeptRecord:
        """Passes the record `seq`, which is kept, as dropped, and gives it as
        it was kept. Raises `CopierDropError` when no record `seq` has not
        passed, or when it is waiting or in flight."""
        var slot = self._slot(seq)
        if slot < 0:
            raise CopierDropError.not_held()
        if self._entries[slot].state != _KEPT:
            raise CopierDropError.not_kept()
        var dropped = KeptRecord(seq, self._entries[slot].record.key, self._entries[slot].why.value().copy())
        self._retire(seq, Passed.dropped())
        return dropped^

    # ---- Bookkeeping ----

    def _failed(mut self, why: CopyFailure):
        """Counts an attempt that failed for `why`."""
        self._counts.failures[why.index()] += 1

    def _deleted_later(self, key: String, seq: OutboxSeq) -> Bool:
        """Whether a delete of `key` comes after record `seq`, which is held:
        its key has a chain."""
        var chain = self._chain_slot(key)
        var at = self._chains[chain].seqs.next_held(self._chains[chain].seqs.upper(seq))
        while at < self._chains[chain].seqs.end():
            var slot = self._slot(self._chains[chain].seqs.at(at))
            if self._entries[slot].record.is_delete():
                return True
            at = self._chains[chain].seqs.next_held(at + 1)
        return False

    def _retire(mut self, seq: OutboxSeq, how: Passed):
        """Passes record `seq`, which is held and not in the middle of an
        attempt that ends otherwise than by passing, as `how`: forgets it and
        lets the next record of its key start."""
        var slot = self._slot(seq)
        var key = self._entries[slot].record.key
        var group = self._entries[slot].record.group.copy()
        self._entries[slot] = _Entry.vacant()
        self._entry_free.append(slot)
        _ = self._entry_at.pop(seq.value, -1)
        self._order.remove(seq)
        self._ready.remove(seq)
        self._delayed.remove(seq)
        self._counts.count(how)
        self._passed.append(PassedRecord(seq, how))
        self._remove_kept(seq)
        var members = self._member_slot(group)
        self._members[members].seqs.remove(seq)
        if self._members[members].seqs.count() == 0:
            _ = self._member_at.pop(group.name, -1)
            self._members[members] = _Members(OrderGroup(String()))
            self._member_free.append(members)
        var chain = self._chain_slot(key)
        var was_first = self._chains[chain].seqs.first().value() == seq
        self._chains[chain].seqs.remove(seq)
        if self._chains[chain].seqs.count() == 0:
            _ = self._chain_at.pop(key, -1)
            self._chains[chain] = _Chain(String())
            self._chain_free.append(chain)
        elif was_first:
            self._ready.push(0, self._chains[chain].seqs.first().value())


def _merged(a: List[OutboxSeq], b: List[OutboxSeq]) -> List[OutboxSeq]:
    """The numbers of the two sorted lists, each once, in order."""
    var out = List[OutboxSeq]()
    var i = 0
    var j = 0
    while i < len(a) or j < len(b):
        if j >= len(b) or (i < len(a) and a[i] < b[j]):
            out.append(a[i])
            i += 1
        elif i >= len(a) or b[j] < a[i]:
            out.append(b[j])
            j += 1
        else:
            out.append(a[i])
            i += 1
            j += 1
    return out^
