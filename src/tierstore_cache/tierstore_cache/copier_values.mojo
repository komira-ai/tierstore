# =============================================================================
# copier_values.mojo: the values of the outbox copier: the records it is given,
# how a record passes, why one is kept, what a barrier waits for, the counts and
# the settings, and the two errors of its calls.
#
# A port of the types of crates/tierstore/src/outbox_copier.rs (`Record`,
# `Action`, `WriteMode`, `PutRecord`, `Passed`, `Kept`, `Scope`, `Hold`,
# `Waits`, `KeptRecord`, `Counts`, `CopierConfig`, `DropError`, `CommitError`).
# `Seq` and `Group` are `OutboxSeq` and `OrderGroup` (outbox_seq.mojo). The Rust
# `Action` is `CopyAction` here, and the word "action" of the sans-IO copier
# (what its owner does for it) is `CopyCall` (copier_actions.mojo).
# =============================================================================

from tstr_codec import TreeDigest

from .copier_error import CopyError
from .outbox_seq import OrderGroup, OutboxSeq

comptime COPY_FAILURES = 8
"""How many reasons an attempt fails for (copier_failure.mojo)."""


struct CopyWriteMode(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """How a put record is written upstream: as the client wrote it."""

    var _v: UInt8

    def __init__(out self, *, v: UInt8):
        self._v = v

    @staticmethod
    def create() -> CopyWriteMode:
        """A create-only put (`If-None-Match: *`)."""
        return CopyWriteMode(v=UInt8(0))

    @staticmethod
    def replace() -> CopyWriteMode:
        """A plain put, which replaces the key."""
        return CopyWriteMode(v=UInt8(1))

    def is_create(self) -> Bool:
        """Whether this is a create-only put."""
        return self._v == 0

    def __eq__(self, other: CopyWriteMode) -> Bool:
        return self._v == other._v

    def __ne__(self, other: CopyWriteMode) -> Bool:
        return self._v != other._v

    def write_to[W: Writer](self, mut writer: W):
        """`Create` or `Replace`."""
        writer.write("Create" if self._v == 0 else "Replace")


@fieldwise_init
struct PutRecord(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What a put record's body is: create-only or plain, its length in
    bytes and its SHA-256."""

    var mode: CopyWriteMode
    var len: UInt64
    var sha256: TreeDigest

    def __eq__(self, other: PutRecord) -> Bool:
        return self.mode == other.mode and self.len == other.len and self.sha256 == other.sha256

    def __ne__(self, other: PutRecord) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`Put(mode, len, sha256)`."""
        writer.write("Put(", self.mode, ", ", self.len, ", ", self.sha256, ")")


struct CopyAction(Copyable, Equatable, Movable, Writable):
    """What a record does upstream: a put of its body, or a delete of its
    key."""

    var _put: Optional[PutRecord]

    def __init__(out self, *, put: Optional[PutRecord]):
        self._put = put.copy()

    @staticmethod
    def put(record: PutRecord) -> CopyAction:
        """A put of the record's body."""
        return CopyAction(put=Optional[PutRecord](record))

    @staticmethod
    def delete() -> CopyAction:
        """A delete of the key."""
        return CopyAction(put=Optional[PutRecord]())

    def is_delete(self) -> Bool:
        """Whether this is a delete."""
        return not self._put

    def put_record(self) -> PutRecord:
        """The put's body. Only for a put."""
        return self._put.value()

    def __eq__(self, other: CopyAction) -> Bool:
        if self.is_delete() or other.is_delete():
            return self.is_delete() == other.is_delete()
        return self._put.value() == other._put.value()

    def __ne__(self, other: CopyAction) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`Delete`, or the put."""
        if self.is_delete():
            writer.write("Delete")
        else:
            writer.write(self._put.value())


struct CopyRecord(Copyable, Equatable, Movable, Writable):
    """An outbox record, as the copier is given it when it is committed."""

    var seq: OutboxSeq
    """Its sequence number."""
    var key: String
    """The key it writes or deletes."""
    var group: OrderGroup
    """Its order group."""
    var action: CopyAction
    """What it does."""
    var generation: UInt64
    """The generation of the claim it was written under (0: none)."""

    def __init__(
        out self, seq: OutboxSeq, key: String, group: OrderGroup, var action: CopyAction, generation: UInt64 = 0
    ):
        self.seq = seq
        self.key = key
        self.group = group.copy()
        self.action = action^
        self.generation = generation

    def is_delete(self) -> Bool:
        """Whether the record deletes its key."""
        return self.action.is_delete()

    def __eq__(self, other: CopyRecord) -> Bool:
        return (
            self.seq == other.seq
            and self.key == other.key
            and self.group == other.group
            and self.action == other.action
            and self.generation == other.generation
        )

    def __ne__(self, other: CopyRecord) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`seq key group action generation`."""
        writer.write(self.seq, " ", self.key, " ", self.group, " ", self.action, " gen ", self.generation)


struct Passed(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """How a record passed: it no longer needs copying."""

    var _kind: UInt8
    var higher: UInt64
    """For `fenced`: the higher generation the HEAD showed."""

    def __init__(out self, *, kind: UInt8, higher: UInt64 = 0):
        self._kind = kind
        self.higher = higher

    @staticmethod
    def created() -> Passed:
        """Its put was made upstream."""
        return Passed(kind=UInt8(0))

    @staticmethod
    def same() -> Passed:
        """Its create-only put found the key upstream holding its own bytes."""
        return Passed(kind=UInt8(1))

    @staticmethod
    def cancelled() -> Passed:
        """A later delete of its key cancelled it before it was sent, or
        after an attempt that failed."""
        return Passed(kind=UInt8(2))

    @staticmethod
    def deleted() -> Passed:
        """Its delete was acknowledged upstream."""
        return Passed(kind=UInt8(3))

    @staticmethod
    def lost() -> Passed:
        """It was lost on the node before it was sent: its bytes do not read
        back."""
        return Passed(kind=UInt8(4))

    @staticmethod
    def dropped() -> Passed:
        """It was kept, and the operator dropped it: it was never sent."""
        return Passed(kind=UInt8(5))

    @staticmethod
    def fenced(higher: UInt64) -> Passed:
        """Its overwrite or delete was not sent: a HEAD showed an object of
        this higher generation."""
        return Passed(kind=UInt8(6), higher=higher)

    def kind(self) -> UInt8:
        """0 created, 1 same, 2 cancelled, 3 deleted, 4 lost, 5 dropped, 6
        fenced."""
        return self._kind

    def is_fenced(self) -> Bool:
        """Whether this is `fenced`."""
        return self._kind == 6

    def __eq__(self, other: Passed) -> Bool:
        return self._kind == other._kind and self.higher == other.higher

    def __ne__(self, other: Passed) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The variant's name; `Fenced(n)` with its generation."""
        var names: List[String] = ["Created", "Same", "Cancelled", "Deleted", "Lost", "Dropped", "Fenced"]
        writer.write(names[Int(self._kind)])
        if self._kind == 6:
            writer.write("(", self.higher, ")")


struct KeptWhy(Copyable, Equatable, Movable, Writable):
    """Why a record is kept for the operator: it holds its key and its group
    until it is dropped."""

    var _kind: UInt8
    var error: CopyError
    """For `refused` and `read_back`: the error."""
    var generation: UInt64
    """For `fenced`: the generation of the record."""
    var higher: UInt64
    """For `fenced`: the higher generation the HEAD showed."""

    def __init__(out self, *, kind: UInt8, var error: CopyError, generation: UInt64 = 0, higher: UInt64 = 0):
        self._kind = kind
        self.error = error^
        self.generation = generation
        self.higher = higher

    @staticmethod
    def conflict() -> KeptWhy:
        """A create-only put found other bytes under its key upstream."""
        return KeptWhy(kind=UInt8(0), error=CopyError(UInt8(0), String()))

    @staticmethod
    def refused(var error: CopyError) -> KeptWhy:
        """The upstream refused the copy with an answer that will not
        change."""
        return KeptWhy(kind=UInt8(1), error=error^)

    @staticmethod
    def read_back(var error: CopyError) -> KeptWhy:
        """The body read back from the outbox could not be read, or is not
        the record's length and SHA-256."""
        return KeptWhy(kind=UInt8(2), error=error^)

    @staticmethod
    def fenced(generation: UInt64, higher: UInt64) -> KeptWhy:
        """A HEAD showed an object of a higher generation than the record's.
        The copier does not keep a record for this (it passes it as
        `Passed.fenced`); the outbox lists the record with the kept ones."""
        return KeptWhy(kind=UInt8(3), error=CopyError(UInt8(0), String()), generation=generation, higher=higher)

    def is_conflict(self) -> Bool:
        """Whether this is `conflict`."""
        return self._kind == 0

    def is_refused(self) -> Bool:
        """Whether this is `refused`."""
        return self._kind == 1

    def is_read_back(self) -> Bool:
        """Whether this is `read_back`."""
        return self._kind == 2

    def is_fenced(self) -> Bool:
        """Whether this is `fenced`."""
        return self._kind == 3

    def __eq__(self, other: KeptWhy) -> Bool:
        if self._kind != other._kind:
            return False
        if self._kind == 1 or self._kind == 2:
            return self.error == other.error
        return self.generation == other.generation and self.higher == other.higher

    def __ne__(self, other: KeptWhy) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`Conflict`, `Refused(error)`, `ReadBack(error)` or
        `Fenced { generation, higher }`."""
        if self._kind == 0:
            writer.write("Conflict")
        elif self._kind == 1:
            writer.write("Refused(", self.error, ")")
        elif self._kind == 2:
            writer.write("ReadBack(", self.error, ")")
        else:
            writer.write("Fenced { generation: ", self.generation, ", higher: ", self.higher, " }")


struct KeptRecord(Copyable, Equatable, Movable, Writable):
    """A record kept for the operator."""

    var seq: OutboxSeq
    var key: String
    var why: KeptWhy

    def __init__(out self, seq: OutboxSeq, key: String, var why: KeptWhy):
        self.seq = seq
        self.key = key
        self.why = why^

    def __eq__(self, other: KeptRecord) -> Bool:
        return self.seq == other.seq and self.key == other.key and self.why == other.why

    def __ne__(self, other: KeptRecord) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`seq key why`."""
        writer.write(self.seq, " ", self.key, " ", self.why)


@fieldwise_init
struct PassedRecord(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A record that passed, and how (`Copier.take_passed`)."""

    var seq: OutboxSeq
    var how: Passed

    def __eq__(self, other: PassedRecord) -> Bool:
        return self.seq == other.seq and self.how == other.how

    def __ne__(self, other: PassedRecord) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`(seq, how)`."""
        writer.write("(", self.seq, ", ", self.how, ")")


struct BarrierScope(Copyable, Movable):
    """The records a barrier waits for, besides those of its own key: those
    of one order group (a put or a delete at `hot` or `cold`, or a flush of a
    group), or every record (a flush of `{}`)."""

    var _all: Bool
    var _group: OrderGroup

    def __init__(out self, *, all: Bool, var group: OrderGroup):
        self._all = all
        self._group = group^

    @staticmethod
    def group(var group: OrderGroup) -> BarrierScope:
        """The records of this group."""
        return BarrierScope(all=False, group=group^)

    @staticmethod
    def every() -> BarrierScope:
        """Every record."""
        return BarrierScope(all=True, group=OrderGroup(String()))

    def is_all(self) -> Bool:
        """Whether this is every record."""
        return self._all

    def members(self) -> OrderGroup:
        """The group of a scope of one group."""
        return self._group.copy()

    def holds(self, group: OrderGroup, key: Optional[String], record_key: String) -> Bool:
        """Whether a barrier of this scope and of the key `key` waits for a
        record of `group` and of the key `record_key`."""
        if self._all:
            return True
        if self._group == group:
            return True
        return Bool(key) and key.value() == record_key


struct BarrierHold(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What holds a barrier."""

    var _kept: Bool

    def __init__(out self, *, kept: Bool):
        self._kept = kept

    @staticmethod
    def kept() -> BarrierHold:
        """A record it waits for is kept for the operator: it will not pass
        until it is dropped."""
        return BarrierHold(kept=True)

    @staticmethod
    def waiting() -> BarrierHold:
        """A record it waits for has not passed yet."""
        return BarrierHold(kept=False)

    def is_kept(self) -> Bool:
        """Whether this is `kept`."""
        return self._kept

    def __eq__(self, other: BarrierHold) -> Bool:
        return self._kept == other._kept

    def __ne__(self, other: BarrierHold) -> Bool:
        return self._kept != other._kept

    def write_to[W: Writer](self, mut writer: W):
        """`Kept` or `Waiting`."""
        writer.write("Kept" if self._kept else "Waiting")


struct BarrierWaits(Copyable, Equatable, Movable, Writable):
    """The records a barrier still waits for."""

    var unpassed: Int
    """How many have not passed, the kept ones included."""
    var kept: List[KeptRecord]
    """The kept ones, in sequence order."""

    def __init__(out self, unpassed: Int = 0):
        self.unpassed = unpassed
        self.kept = List[KeptRecord]()

    def __eq__(self, other: BarrierWaits) -> Bool:
        if self.unpassed != other.unpassed or len(self.kept) != len(other.kept):
            return False
        for i in range(len(self.kept)):
            if self.kept[i] != other.kept[i]:
                return False
        return True

    def __ne__(self, other: BarrierWaits) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`unpassed N, kept [...]`."""
        writer.write("unpassed ", self.unpassed, ", kept ", self.kept)


struct CopierCounts(Copyable, Equatable, Movable, Writable):
    """What the copier has done since it was made."""

    var created: UInt64
    """Records passed as `Passed.created`."""
    var same: UInt64
    """Records passed as `Passed.same`."""
    var cancelled: UInt64
    """Records passed as `Passed.cancelled`."""
    var deleted: UInt64
    """Records passed as `Passed.deleted`."""
    var lost: UInt64
    """Records passed as `Passed.lost`."""
    var dropped: UInt64
    """Records passed as `Passed.dropped`."""
    var fenced: UInt64
    """Records passed as `Passed.fenced`."""
    var failed_attempts: UInt64
    """Attempts that failed and are tried again."""
    var failures: List[UInt64]
    """Every attempt that failed, those kept for the operator included, by
    why: the place of a `CopyFailure` is its `index()`."""

    def __init__(out self):
        self.created = 0
        self.same = 0
        self.cancelled = 0
        self.deleted = 0
        self.lost = 0
        self.dropped = 0
        self.fenced = 0
        self.failed_attempts = 0
        self.failures = List[UInt64](length=COPY_FAILURES, fill=0)

    def count(mut self, how: Passed):
        """Counts a record that passed as `how`."""
        var kind = how.kind()
        if kind == 0:
            self.created += 1
        elif kind == 1:
            self.same += 1
        elif kind == 2:
            self.cancelled += 1
        elif kind == 3:
            self.deleted += 1
        elif kind == 4:
            self.lost += 1
        elif kind == 5:
            self.dropped += 1
        else:
            self.fenced += 1

    def failure_total(self) -> UInt64:
        """How many attempts failed, whatever the reason."""
        var total = UInt64(0)
        for i in range(len(self.failures)):
            total += self.failures[i]
        return total

    def __eq__(self, other: CopierCounts) -> Bool:
        return (
            self.created == other.created
            and self.same == other.same
            and self.cancelled == other.cancelled
            and self.deleted == other.deleted
            and self.lost == other.lost
            and self.dropped == other.dropped
            and self.fenced == other.fenced
            and self.failed_attempts == other.failed_attempts
            and self.failures == other.failures
        )

    def __ne__(self, other: CopierCounts) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """Every count."""
        writer.write(
            "created ", self.created, ", same ", self.same, ", cancelled ", self.cancelled, ", deleted ", self.deleted
        )
        writer.write(", lost ", self.lost, ", dropped ", self.dropped, ", fenced ", self.fenced)
        writer.write(", failed_attempts ", self.failed_attempts, ", failures ", self.failures)


struct CopierConfig(Copyable, Equatable, Movable, Writable):
    """The settings of a copier (docs/design/ack-levels.md section 14). A
    count below 1 is taken as 1, a wait is in milliseconds."""

    var copy_parallel: Int
    """How many copies may be in flight at once."""
    var retry_min_ms: UInt64
    """The wait before the first retry of a failed copy."""
    var retry_max_ms: UInt64
    """The longest wait between two attempts of one copy."""
    var max_records: Int
    """How many records that have not passed the copier holds."""

    def __init__(out self):
        """The defaults of the design: 16 copies, 1 s doubling to 60 s,
        1,000,000 records."""
        self.copy_parallel = 16
        self.retry_min_ms = 1000
        self.retry_max_ms = 60_000
        self.max_records = 1_000_000

    def __init__(out self, copy_parallel: Int, retry_min_ms: UInt64, retry_max_ms: UInt64, max_records: Int):
        self.copy_parallel = max(1, copy_parallel)
        self.retry_min_ms = retry_min_ms
        self.retry_max_ms = retry_max_ms
        self.max_records = max(1, max_records)

    def __eq__(self, other: CopierConfig) -> Bool:
        return (
            self.copy_parallel == other.copy_parallel
            and self.retry_min_ms == other.retry_min_ms
            and self.retry_max_ms == other.retry_max_ms
            and self.max_records == other.max_records
        )

    def __ne__(self, other: CopierConfig) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """Every setting."""
        writer.write(
            "copy_parallel ",
            self.copy_parallel,
            ", retry_min_ms ",
            self.retry_min_ms,
            ", retry_max_ms ",
            self.retry_max_ms,
            ", max_records ",
            self.max_records,
        )


struct CopierDropError(Copyable, Equatable, Movable, Writable):
    """Why a record was not dropped."""

    var _not_kept: Bool

    def __init__(out self, *, not_kept: Bool):
        self._not_kept = not_kept

    @staticmethod
    def not_held() -> CopierDropError:
        """The copier holds no record of this number that has not passed."""
        return CopierDropError(not_kept=False)

    @staticmethod
    def not_kept() -> CopierDropError:
        """The record has not passed, and is not kept."""
        return CopierDropError(not_kept=True)

    def is_not_kept(self) -> Bool:
        """Whether the record is held but not kept."""
        return self._not_kept

    def __eq__(self, other: CopierDropError) -> Bool:
        return self._not_kept == other._not_kept

    def __ne__(self, other: CopierDropError) -> Bool:
        return self._not_kept != other._not_kept

    def write_to[W: Writer](self, mut writer: W):
        """The Rust release's text."""
        if self._not_kept:
            writer.write("the record is not kept: only a kept record is dropped")
        else:
            writer.write("no record of that number that has not passed")


struct CopierCommitError(Copyable, Equatable, Movable, Writable):
    """Why a record was not taken."""

    var _full: Bool
    var seq: OutboxSeq
    """The record's number."""
    var key: String
    """The record's key."""
    var last: OutboxSeq
    """For `out_of_order`: the last number committed."""
    var max: Int
    """For `full`: `CopierConfig.max_records`."""

    def __init__(out self, *, full: Bool, seq: OutboxSeq, key: String, last: OutboxSeq, max: Int):
        self._full = full
        self.seq = seq
        self.key = key
        self.last = last
        self.max = max

    @staticmethod
    def out_of_order(seq: OutboxSeq, key: String, last: OutboxSeq) -> CopierCommitError:
        """Its number is not after the last record committed."""
        return CopierCommitError(full=False, seq=seq, key=key, last=last, max=0)

    @staticmethod
    def full(seq: OutboxSeq, key: String, max: Int) -> CopierCommitError:
        """The copier holds as many records as it may."""
        return CopierCommitError(full=True, seq=seq, key=key, last=OutboxSeq.ZERO, max=max)

    def is_full(self) -> Bool:
        """Whether this is `full`."""
        return self._full

    def __eq__(self, other: CopierCommitError) -> Bool:
        return (
            self._full == other._full
            and self.seq == other.seq
            and self.key == other.key
            and self.last == other.last
            and self.max == other.max
        )

    def __ne__(self, other: CopierCommitError) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The Rust release's text."""
        if self._full:
            writer.write(
                "the copier holds ", self.max, " records that have not passed; record ", self.seq, " of ", self.key, " is refused"
            )
        else:
            writer.write(
                "record ", self.seq, " of ", self.key, " is not after the last record committed, ", self.last
            )
