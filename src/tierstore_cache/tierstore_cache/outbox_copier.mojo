# =============================================================================
# outbox_copier.mojo: `Copier`, the background copier of a node's outbox
# (docs/design/ack-levels.md, section 7), as a sans-IO engine.
#
# A port of crates/tierstore/src/outbox_copier.rs. It takes the outbox's
# records in sequence order and copies each to the node's upstream, a put
# record as a put of its body and a delete record as a delete:
#
# - Order (7.1). Up to `CopierConfig.copy_parallel` copies are in flight at
#   once, taken in sequence order. Two records of one key never run at once,
#   and a key's records are applied in sequence order: a record starts only
#   once every earlier record of its key has passed.
# - Watermarks (5.2). Each record belongs to an order group. The watermark of a
#   group is the highest number up to which every record of it has passed;
#   copies finish out of order, and the watermark moves only over a run with no
#   gap.
# - Barriers (5.2, 5.3). A barrier takes the number of the last record
#   committed when it arrives (`last`) and waits for the records of its scope (a
#   group, or every record) and of its own key numbered up to it: `hold` says
#   whether one of them is kept or has not passed, and `waits` counts them.
# - Retries (7.2). A copy that fails for a reason that can pass is tried again
#   after `retry_min_ms`, doubling to `retry_max_ms`, with no limit on
#   attempts. A refusal that will not pass keeps the record: it holds its key
#   and its group's watermark until the operator drops it (`drop_kept`); later
#   records of other keys go on.
# - What a create-only copy finds (7.4), cancellation by a delete (7.5),
#   generations and the fence (docs/design/write-behind-ownership.md 5.1, 5.2)
#   and the body check are `CopyAttempt`'s (copier_copy.mojo).
# - `refusing`: the last attempt that ended with an answer failed for a reason
#   that can pass; the outbox then refuses a write at its budget (7.3).
# - `lose` (6.2) passes a record the outbox found it lost; `drop_kept` (5.2)
#   passes a kept record the operator dropped; `counts` counts each attempt
#   that did not end with the record passed, by why (`CopyFailure`).
# - `stop` (6.5): the copier starts no copy from then on, a record waiting for
#   a retry included; `stopped` says so once the copies in flight have
#   answered. The records not passed stay for the process that replays the
#   outbox next.
#
# The Rust copier is a loop over a `Backend`, a `Clock`, a `Sleeper`, `Bodies`
# and `Claimed`; this one does no I/O and never waits (the way
# tierstore_fetch's engine does none). Its owner calls `poll` for the next
# `CopyCall` (copier_actions.mojo), does it, and gives the `CopyAnswer` back
# under the call's record with `answered`. The retry timers are the injected
# clock's: `poll` starts a record whose retry time has come, and `wait_ms` says
# how long until the next one does, so the owner has something to sleep on.
# =============================================================================

from clock import Clock

from .copier_actions import CopyAnswer, CopyCall
from .copier_copy import CopyAttempt
from .copier_queue import CopyQueue
from .copier_values import (
    BarrierHold,
    BarrierScope,
    BarrierWaits,
    CopierCommitError,
    CopierConfig,
    CopierCounts,
    CopierDropError,
    CopyRecord,
    KeptRecord,
    PassedRecord,
)
from .outbox_seq import OrderGroup, OutboxSeq

comptime _NS_PER_MS = UInt64(1_000_000)


struct _Slot(Copyable, Movable):
    """An attempt in flight, and whether its call was handed out."""

    var attempt: CopyAttempt
    var handed: Bool

    def __init__(out self, var attempt: CopyAttempt):
        self.attempt = attempt^
        self.handed = False


struct Copier[C: Clock](Movable):
    """The records not yet passed, and the attempts that copy them (module
    header). At most `CopierConfig.max_records` records are held, and at most
    `CopierConfig.copy_parallel` attempts are in flight."""

    var _clock: Self.C
    var _config: CopierConfig
    var _queue: CopyQueue
    var _slots: List[_Slot]
    var _stopping: Bool
    var _claimed: Bool
    var _heads: Bool

    def __init__(out self, var clock: Self.C, config: CopierConfig):
        """A copier with no record, timing its retries by `clock` (which
        reads nanoseconds; the copier counts milliseconds)."""
        self._clock = clock^
        self._config = config.copy()
        self._queue = CopyQueue(config.max_records)
        self._slots = List[_Slot](capacity=config.copy_parallel)
        self._stopping = False
        self._claimed = False
        self._heads = False

    def _now_ms(self) -> UInt64:
        return self._clock.now_ns() // _NS_PER_MS

    # ---- Settings ----

    def set_heads(mut self):
        """Sends the HEAD of a record with a generation to the heads store
        from now on (`CopyCall.heads`). The outbox gives the raw upstream: a
        cache in front of it could answer from its own copy, which has no
        generation."""
        self._heads = True

    def set_claimed(mut self):
        """Has each attempt of a record with a generation ask the owner to
        tell the node (`CALL_NOTICE`) before it sends the record."""
        self._claimed = True

    # ---- Records ----

    def commit(mut self, var record: CopyRecord) raises CopierCommitError:
        """Takes a record that was committed to the outbox, after every record
        committed before it. A delete cancels the earlier records of its key
        that are waiting, neither in flight nor kept. Raises
        `CopierCommitError` if `record` is not after the last record taken, or
        the copier holds `max_records` records; nothing is taken then."""
        self._queue.commit(record^)

    def last(self) -> OutboxSeq:
        """The number of the last record committed (`OutboxSeq.ZERO` before the
        first): a barrier that arrives now waits for the records numbered up to
        it, and for none committed after."""
        return self._queue.last()

    def hold(self, scope: BarrierScope, key: Optional[String], upto: OutboxSeq) -> Optional[BarrierHold]:
        """What holds a barrier that waits for the records of `scope`, and of
        `key` if it names one, numbered up to `upto`: one of them kept for the
        operator, or else one not passed yet; none once each has passed."""
        return self._queue.hold(scope, key, upto)

    def waits(self, scope: BarrierScope, key: Optional[String], upto: OutboxSeq) -> BarrierWaits:
        """The records a barrier holds for, as `hold` judges them, counted,
        with the kept ones among them."""
        return self._queue.waits(scope, key, upto)

    def watermark(self, group: OrderGroup) -> OutboxSeq:
        """The highest number up to which every record of `group` has
        passed."""
        return self._queue.watermark(group)

    def kept(self) -> List[KeptRecord]:
        """The records kept for the operator, in sequence order."""
        return self._queue.kept()

    def unpassed(self) -> Int:
        """The records that have not passed, the kept ones included."""
        return self._queue.unpassed()

    def counts(self) -> CopierCounts:
        """What the copier has done."""
        return self._queue.counts()

    def refusing(self) -> Bool:
        """Whether the upstream refuses the copies now: the last attempt that
        ended with the upstream's answer (a put or a delete made, found the
        same, kept for an answer that will not change, or failed for one that
        can pass) failed for a reason that can pass."""
        return self._queue.refusing()

    def lose(mut self, seq: OutboxSeq) -> Bool:
        """Passes the record `seq` as lost, never sent, unless its copy is in
        flight or it is not held: whether it did."""
        return self._queue.lose(seq)

    def drop_kept(mut self, seq: OutboxSeq) raises CopierDropError -> KeptRecord:
        """Drops the record `seq`, which is kept for the operator: it passes
        as dropped, never sent, and the records of its key and its group
        behind it go on. The record, as it was kept. Raises
        `CopierDropError` when no record `seq` has not passed, or when it is
        waiting or in flight."""
        return self._queue.drop_kept(seq)

    def take_passed(mut self) -> List[PassedRecord]:
        """The records that passed since the last call, in the order they
        passed, each with how: the outbox that committed them writes their
        passing. The outbox takes them after each change and commits no record
        past its own bound on the records it has not seen pass, so what waits
        here is bounded by that."""
        return self._queue.take_passed()

    # ---- Driving ----

    def poll(mut self) -> Optional[CopyCall]:
        """The next call the copier asks its owner for, or none when every
        attempt waits for an answer and no record may start. Unless the copier
        was stopped, the records that may start now start first (in sequence
        order, so many that `copy_parallel` are in flight)."""
        if not self._stopping:
            var jobs = self._queue.start(self._now_ms(), self._config.copy_parallel)
            for i in range(len(jobs)):
                self._slots.append(_Slot(CopyAttempt(jobs[i].copy(), self._claimed, self._heads)))
        for i in range(len(self._slots)):
            if not self._slots[i].handed:
                var call = self._slots[i].attempt.call()
                if Bool(call):
                    self._slots[i].handed = True
                    return call^
        return Optional[CopyCall]()

    def answered(mut self, seq: OutboxSeq, answer: CopyAnswer) -> Bool:
        """Takes the owner's answer to the call it was handed for record
        `seq`. Whether it was taken: an answer for a record with no attempt in
        flight, or of a kind the attempt does not wait for, changes nothing.
        An answer that ends the attempt passes the record, keeps it, or
        schedules its retry."""
        var at = -1
        for i in range(len(self._slots)):
            if self._slots[i].attempt.seq() == seq:
                at = i
                break
        if at < 0 or not self._slots[at].attempt.answer(answer):
            return False
        self._slots[at].handed = False
        var end = self._slots[at].attempt.end()
        if Bool(end):
            _ = self._slots.pop(at)
            var now = self._now_ms()
            self._queue.finish(seq, end.value(), now, self._config.retry_min_ms, self._config.retry_max_ms)
        return True

    def wait_ms(self) -> Optional[UInt64]:
        """How long, in milliseconds, until the first record that waits for
        a retry may start (0 when it may now), or none when none waits or the
        copier was stopped. The owner moves its clock or sleeps this long, then
        polls."""
        if self._stopping:
            return Optional[UInt64]()
        var due = self._queue.next_due()
        if not due:
            return Optional[UInt64]()
        var now = self._now_ms()
        return Optional[UInt64](due.value() - now if due.value() > now else UInt64(0))

    # ---- Stopping ----

    def stop(mut self):
        """Tells the copier to stop (6.5): from now on it starts no copy, a
        record waiting for a retry included, and `stopped` is true once the
        copies in flight have answered. The records not passed stay unpassed
        here."""
        self._stopping = True

    def stopped(self) -> Bool:
        """Whether the copier was told to stop and no copy is in flight: at
        once for a copier that never started one."""
        return self._stopping and len(self._slots) == 0

    def cut(mut self):
        """Drops the copies in flight, as a loop that is dropped cuts them:
        their records stay unpassed here and are copied again by the process
        that replays the outbox next, and an answer to one of their calls is
        not taken."""
        self._slots.clear()
