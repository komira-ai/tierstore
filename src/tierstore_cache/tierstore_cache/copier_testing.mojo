# =============================================================================
# copier_testing.mojo: what the copier's tests import, in one place, and the
# owner that runs the copier with them.
#
# The Rust tests run the copier's loop on a runtime, over a bucket under a
# counter and a gate, with a clock and a timer the test moves by hand
# (crates/tierstore/src/outbox_copier_tests.rs). The copier here does no I/O
# (outbox_copier.mojo), so `CopierRig` is its owner: `run()` takes every call
# the copier asks for and has the `CopierUpstream` answer it, and does so again
# until nothing more can happen. A call a gate holds stays held, and its record
# waits, until the test releases the gate and runs the rig again.
#
# - A record's put reads its body from the rig's `CopierShelf`.
# - `CALL_NOTICE` is answered at once and noted in `told` (the key, the
#   generation and how many calls had reached the upstream by then), as the
#   Rust tests' `Claimed` notes it.
# - The HEAD of a fence goes to `heads` once the test gave one
#   (`set_heads`), else to the upstream.
# - Time moves only by `advance(ms)`, which moves the clock the copier reads
#   and runs the rig. Nothing here sleeps or reads a wall clock.
#
# `copier_run_attempt` runs one attempt of one record against an upstream, as the Rust
# `copy_tests.rs` calls `attempt` on a store, and gives how it ended.
# =============================================================================

from clock import ManualClock

from .copier_actions import CALL_HEAD, CALL_NOTICE, CopyAnswer, CopyCall
from .copier_copy import AttemptEnd, CopyAttempt
from .copier_error import (
    COPY_ERR_CONFLICT,
    COPY_ERR_FULL,
    COPY_ERR_KINDS,
    COPY_ERR_NOT_FOUND,
    COPY_ERR_SLOW_DOWN,
    COPY_ERR_UNAVAILABLE,
    CopyError,
)
from .copier_failure import CopyFailure
from .copier_testing_upstream import (
    CopierStore,
    CopierUpstream,
    COPIER_OP_DELETE,
    COPIER_OP_DELETE_IF_MATCH,
    COPIER_OP_GET,
    COPIER_OP_HEAD,
    COPIER_OP_PUT,
    COPIER_OP_PUT_IF_MATCH,
    CopierServed,
    CopierShelf,
    copier_failed_answer,
    copier_op_name,
    copier_text_bytes,
)
from .copier_values import (
    CopierConfig,
    CopierCounts,
    CopyAction,
    CopyRecord,
    CopyWriteMode,
    PutRecord,
)
from .outbox_copier import Copier
from tstr_codec import TreeDigest
from .outbox_seq import OrderGroup, OutboxSeq

# The passes `run()` makes before it gives up on a copier that never settles
# (a fault of the copier: every pass that changes something moves a record on).
comptime _MOST_PASSES = 100_000


@fieldwise_init
struct CopierTold(Copyable, Movable):
    """What the node was told before a record was sent, and how many calls
    had reached the upstream by then."""

    var key: String
    var generation: UInt64
    var reached: Int


@fieldwise_init
struct _Parked(Copyable, Movable):
    var call: CopyCall
    var gate: Int
    var heads: Bool


def copier_put_of(body: String, mode: CopyWriteMode) -> CopyAction:
    """What a put record of `body` does."""
    var bytes = copier_text_bytes(body)
    return CopyAction.put(PutRecord(mode, UInt64(len(bytes)), TreeDigest.of(Span(bytes))))


def copier_failed(why: CopyFailure) -> List[UInt64]:
    """The failure counts of one failed attempt for `why`."""
    var counts = List[UInt64](length=8, fill=0)
    counts[why.index()] = 1
    return counts^


def copier_group(name: String) -> OrderGroup:
    """The order group named `name`."""
    return OrderGroup(name)


def copier_seq(n: Int) -> OutboxSeq:
    """The record number `n`."""
    return OutboxSeq(UInt64(n))


def copier_run_attempt(
    mut upstream: CopierUpstream,
    shelf: CopierShelf,
    var record: CopyRecord,
    claimed: Bool,
    mut told: List[CopierTold],
) raises -> AttemptEnd:
    """One attempt of `record` against `upstream`, whose bodies are `shelf`'s:
    how it ended. The node's notices (when `claimed`) are appended to `told`.
    The HEADs of a fence go to `upstream` too."""
    var attempt = CopyAttempt(record^, claimed, False)
    for _ in range(100):
        var asked = attempt.call()
        if not asked:
            break
        var call = asked.value().copy()
        if call.kind == CALL_NOTICE:
            told.append(CopierTold(call.key, call.generation, upstream.call_count()))
            _ = attempt.answer(CopyAnswer.noticed())
        else:
            var served = upstream.serve(call, shelf)
            if served.parked:
                raise Error("CopierError: a gate held a call of an attempt run alone")
            _ = attempt.answer(served.answer)
    var end = attempt.end()
    if not end:
        raise Error("CopierError: the attempt did not end")
    return end.value().copy()


def copier_run_attempt(mut upstream: CopierUpstream, shelf: CopierShelf, var record: CopyRecord) raises -> AttemptEnd:
    """One attempt of `record` that tells the node nothing."""
    var told = List[CopierTold]()
    return copier_run_attempt(upstream, shelf, record^, False, told)


struct CopierRig(Movable):
    """The copier on a manual clock, over an upstream, its owner
    (module header). The test reaches the doubles through its fields, which
    share their state with the copier's."""

    var clock: ManualClock
    """The copier's clock; `advance` moves it."""
    var copier: Copier[ManualClock]
    var upstream: CopierUpstream
    var heads: Optional[CopierUpstream]
    var shelf: CopierShelf
    var told: List[CopierTold]
    var _parked: List[_Parked]

    def __init__(out self, var upstream: CopierUpstream, config: CopierConfig):
        var clock = ManualClock(start_ns=0)
        self.copier = Copier[ManualClock](clock.copy(), config)
        self.clock = clock^
        self.upstream = upstream^
        self.heads = Optional[CopierUpstream]()
        self.shelf = CopierShelf()
        self.told = List[CopierTold]()
        self._parked = List[_Parked]()

    @staticmethod
    def replacing(config: CopierConfig) -> CopierRig:
        """A rig whose upstream replaces a key on a plain put, as Amazon S3
        does."""
        return CopierRig(CopierUpstream(CopierStore(), replaces=True, generations=False), config)

    @staticmethod
    def refusing(config: CopierConfig) -> CopierRig:
        """A rig whose upstream refuses a plain put of a key that exists
        (412), as a store that does not replace a key does."""
        return CopierRig(CopierUpstream(CopierStore()), config)

    @staticmethod
    def over(store: CopierStore, body: String, config: CopierConfig) -> CopierRig:
        """A rig over `store` (which another rig may share), whose every put
        record has the body `body`."""
        var rig = CopierRig(CopierUpstream(store), config)
        rig.shelf.fixed(body)
        return rig^

    def store(self) -> CopierStore:
        """The bucket the upstream keeps its objects in."""
        return self.upstream.store.copy()

    # ---- Committing ----

    def commit(mut self, n: Int, key: String, group_name: String, var action: CopyAction, generation: UInt64 = 0) raises:
        """Commits record `n` of `key` in `group_name` to the copier."""
        self.copier.commit(CopyRecord(copier_seq(n), key, copier_group(group_name), action^, generation))

    def put(mut self, n: Int, key: String, body: String, mode: CopyWriteMode) raises:
        """Commits a put of `body` to `key` in group `g`, whose body the
        outbox gives back whole."""
        self.shelf.body(copier_seq(n), body)
        self.commit(n, key, "g", copier_put_of(body, mode))

    def delete(mut self, n: Int, key: String) raises:
        """Commits a delete of `key` in group `g`."""
        self.commit(n, key, "g", CopyAction.delete())

    # ---- The doubles ----

    def set_heads(mut self, var heads: CopierUpstream):
        """Sends the HEAD of a fence to `heads` from now on."""
        self.heads = Optional[CopierUpstream](heads^)
        self.copier.set_heads()

    def set_claimed(mut self):
        """Has the copier tell the node before it sends a record with a
        generation."""
        self.copier.set_claimed()

    def gate(mut self, op: UInt8, key_prefix: String) -> Int:
        """A gate on the upstream (`CopierUpstream.gate`)."""
        return self.upstream.gate(op, key_prefix)

    def gate_heads(mut self, op: UInt8, key_prefix: String) -> Int:
        """A gate on the upstream the fence's HEADs go to (`set_heads`)."""
        return self.heads.value().gate(op, key_prefix)

    def parked_heads(self, gate: Int) -> Bool:
        """Whether the gate of the HEAD upstream has taken its call."""
        return self.heads.value().gate_taken(gate)

    def release_heads(mut self, gate: Int) -> Bool:
        """Releases the call the gate of the HEAD upstream holds."""
        return self.heads.value().release(gate)

    def parked(self, gate: Int) -> Bool:
        """Whether the gate has taken its call."""
        return self.upstream.gate_taken(gate)

    def release(mut self, gate: Int) -> Bool:
        """Releases the call the gate holds: whether there was one."""
        return self.upstream.release(gate)

    def release_with(mut self, gate: Int, error: CopyError) -> Bool:
        """Releases the call the gate holds with `error` as its answer."""
        return self.upstream.release_with(gate, error)

    # ---- Running ----

    def advance(mut self, ms: UInt64) raises:
        """Moves the clock on by `ms` milliseconds, and runs."""
        self.clock.advance_ns(ms * 1_000_000)
        self.run()

    def _gate_held(self, heads: Bool, gate: Int) -> Bool:
        if heads:
            return self.heads.value().gate_parked(gate)
        return self.upstream.gate_parked(gate)

    def _after(mut self, call: CopyCall, var served: CopierServed, heads: Bool):
        """A call served: held by a gate, or answered."""
        if served.parked:
            self._parked.append(_Parked(call.copy(), served.gate, heads))
        else:
            _ = self.copier.answered(call.seq, served.answer)

    def _serve(mut self, call: CopyCall) raises:
        if call.kind == CALL_NOTICE:
            self.told.append(CopierTold(call.key, call.generation, self.upstream.call_count()))
            _ = self.copier.answered(call.seq, CopyAnswer.noticed())
        elif call.kind == CALL_HEAD and call.heads and Bool(self.heads):
            self._after(call, self.heads.value().serve(call, self.shelf), True)
        else:
            self._after(call, self.upstream.serve(call, self.shelf), False)

    def _resume(mut self, parked: _Parked) raises:
        if parked.heads:
            self._after(parked.call, self.heads.value().resume(parked.call, parked.gate, self.shelf), True)
        else:
            self._after(parked.call, self.upstream.resume(parked.call, parked.gate, self.shelf), False)

    def run(mut self) raises:
        """Answers every call the copier asks for, and every call whose gate
        was released, until nothing more can happen."""
        for _ in range(_MOST_PASSES):
            var moved = False
            var held = List[_Parked]()
            var released = List[_Parked]()
            for i in range(len(self._parked)):
                if self._gate_held(self._parked[i].heads, self._parked[i].gate):
                    held.append(self._parked[i].copy())
                else:
                    released.append(self._parked[i].copy())
            self._parked = held^
            for i in range(len(released)):
                self._resume(released[i])
                moved = True
            while True:
                var next = self.copier.poll()
                if not next:
                    break
                self._serve(next.value())
                moved = True
            if not moved:
                return
        raise Error("CopierError: the copier did not come to rest")


def copier_every_error() -> List[CopyError]:
    """Every error an upstream gives, each naming the key `k`, in the order of
    the Rust release's `Error` variants."""
    var out = List[CopyError]()
    for kind in range(COPY_ERR_KINDS):
        out.append(CopyError(UInt8(kind), "k"))
    return out^


def copier_every_error_retried() -> List[Bool]:
    """For each error of `copier_every_error`, whether a copy that meets it is tried
    again: the five that can pass (404, 409, full, busy, unavailable) are,
    the rest are kept."""
    var retried = List[Bool](length=COPY_ERR_KINDS, fill=False)
    retried[Int(COPY_ERR_NOT_FOUND)] = True
    retried[Int(COPY_ERR_CONFLICT)] = True
    retried[Int(COPY_ERR_FULL)] = True
    retried[Int(COPY_ERR_SLOW_DOWN)] = True
    retried[Int(COPY_ERR_UNAVAILABLE)] = True
    return retried^


def copier_rig_config() -> CopierConfig:
    """The settings of the Rust tests' rigs: 16 copies in flight, retries from
    1 s doubling to 60 s, 100 records held."""
    return CopierConfig(16, 1000, 60_000, 100)
