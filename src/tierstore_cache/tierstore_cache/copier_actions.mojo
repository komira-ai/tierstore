# =============================================================================
# copier_actions.mojo: what the copier asks its owner to do (`CopyCall`) and
# what the owner answers (`CopyAnswer`).
#
# The Rust copier is an async loop that calls its `Backend`, its `Bodies` and
# its `Claimed` itself (crates/tierstore/src/outbox_copier/copy.rs). The copier
# here does no I/O: each attempt asks for one call at a time, and the owner
# does it and gives the answer back under the record's number.
#
# The calls (`CALL_*`):
#   - `CALL_NOTICE`: tell the node that a record of the key at `generation`
#     is about to be sent (`Claimed::before_copy`). Answered by `noticed`.
#   - `CALL_HEAD`: HEAD of `key`, to the store of the fence's HEADs (`heads`)
#     or to the upstream. Answered by `head_found` or `head_failed`.
#   - `CALL_PUT`: read back the record's body, check it as it is read with a
#     `BodyCheck` of `key`, `len` and `sha256` (copier_check.mojo), and put it
#     under `condition` (`COND_*`; `tag` for `COND_TAG`) with `generation` as
#     the object's metadata when it is above 0. Answered by `put_made`,
#     `put_failed` (the upstream's answer, when the body was fine) or
#     `body_failed` (the body could not be opened or read, or failed its check:
#     the upstream's answer, if it gave one, is then not the copier's concern).
#   - `CALL_DELETE`: delete `key`. Answered by `delete_made` or `delete_failed`.
#   - `CALL_DELETE_IF_MATCH`: delete `key` only if its tag is `tag`. Answered
#     as `CALL_DELETE` is.
#   - `CALL_READ_COMPARE`: read the whole object under `key` and compare it
#     with `len` and `sha256` (a `CompareCheck`). Answered by `compared` or
#     `compare_failed`.
# =============================================================================

from tstr_codec import TreeDigest

from .copier_error import CopyError
from .outbox_seq import OutboxSeq

comptime CALL_NOTICE = UInt8(0)
"""Tell the node a record at a generation is about to be sent."""
comptime CALL_HEAD = UInt8(1)
"""HEAD of a key."""
comptime CALL_PUT = UInt8(2)
"""Put a record's body."""
comptime CALL_DELETE = UInt8(3)
"""Delete a key."""
comptime CALL_DELETE_IF_MATCH = UInt8(4)
"""Delete a key only if it has a tag."""
comptime CALL_READ_COMPARE = UInt8(5)
"""Read a key's object and compare it with a length and a SHA-256."""

comptime COND_NONE = UInt8(0)
"""A put with no condition: it replaces the key."""
comptime COND_ABSENT = UInt8(1)
"""A put only where the key has no object (`If-None-Match: *`)."""
comptime COND_TAG = UInt8(2)
"""A put only in place of the object with this tag (`If-Match`)."""


struct CopyCall(Copyable, Movable, Writable):
    """One call the copier asks for: its `kind` (`CALL_*`) and the fields of
    that kind; the others are zero or empty."""

    var kind: UInt8
    var seq: OutboxSeq
    """The record the call is for: the answer names it."""
    var key: String
    var generation: UInt64
    """`CALL_NOTICE`, `CALL_PUT`: the record's generation."""
    var heads: Bool
    """`CALL_HEAD`: whether it goes to the store of the fence's HEADs, not
    the upstream."""
    var len: UInt64
    """`CALL_PUT`, `CALL_READ_COMPARE`: the body's length."""
    var sha256: TreeDigest
    """`CALL_PUT`, `CALL_READ_COMPARE`: the body's SHA-256."""
    var condition: UInt8
    """`CALL_PUT`: `COND_*`."""
    var tag: String
    """`CALL_PUT` under `COND_TAG`, `CALL_DELETE_IF_MATCH`: the tag."""

    def __init__(out self, kind: UInt8, seq: OutboxSeq, key: String):
        """A call of `kind` for `seq` and `key`, every other field zero."""
        self.kind = kind
        self.seq = seq
        self.key = key
        self.generation = 0
        self.heads = False
        self.len = 0
        self.sha256 = TreeDigest()
        self.condition = COND_NONE
        self.tag = String()

    @staticmethod
    def notice(seq: OutboxSeq, key: String, generation: UInt64) -> CopyCall:
        """Tell the node `key` at `generation` is about to be sent."""
        var call = CopyCall(CALL_NOTICE, seq, key)
        call.generation = generation
        return call^

    @staticmethod
    def head(seq: OutboxSeq, key: String, heads: Bool) -> CopyCall:
        """HEAD `key`, to the heads store if `heads`."""
        var call = CopyCall(CALL_HEAD, seq, key)
        call.heads = heads
        return call^

    @staticmethod
    def put(
        seq: OutboxSeq,
        key: String,
        len: UInt64,
        sha256: TreeDigest,
        condition: UInt8,
        tag: String,
        generation: UInt64,
    ) -> CopyCall:
        """Put the body of `seq` under `condition`."""
        var call = CopyCall(CALL_PUT, seq, key)
        call.len = len
        call.sha256 = sha256
        call.condition = condition
        call.tag = tag
        call.generation = generation
        return call^

    @staticmethod
    def delete(seq: OutboxSeq, key: String) -> CopyCall:
        """Delete `key`."""
        return CopyCall(CALL_DELETE, seq, key)

    @staticmethod
    def delete_if_match(seq: OutboxSeq, key: String, tag: String) -> CopyCall:
        """Delete `key` if its tag is `tag`."""
        var call = CopyCall(CALL_DELETE_IF_MATCH, seq, key)
        call.tag = tag
        return call^

    @staticmethod
    def read_compare(seq: OutboxSeq, key: String, len: UInt64, sha256: TreeDigest) -> CopyCall:
        """Read `key`'s object and compare it with `len` and `sha256`."""
        var call = CopyCall(CALL_READ_COMPARE, seq, key)
        call.len = len
        call.sha256 = sha256
        return call^

    def write_to[W: Writer](self, mut writer: W):
        """The kind's name, the record and the key."""
        var names: List[String] = ["notice", "head", "put", "delete", "delete_if_match", "read_compare"]
        writer.write(names[Int(self.kind)], " ", self.seq, " ", self.key)


@fieldwise_init
struct CopyHeadMeta(Copyable, Movable):
    """What a HEAD showed of an object: its size, its content tag and the
    generation it was written at (none: written without one, which counts as
    0)."""

    var size: UInt64
    var tag: String
    var generation: Optional[UInt64]


comptime ANSWER_NOTICED = UInt8(0)
comptime ANSWER_HEAD_FOUND = UInt8(1)
comptime ANSWER_HEAD_FAILED = UInt8(2)
comptime ANSWER_PUT_MADE = UInt8(3)
comptime ANSWER_PUT_FAILED = UInt8(4)
comptime ANSWER_BODY_FAILED = UInt8(5)
comptime ANSWER_DELETE_MADE = UInt8(6)
comptime ANSWER_DELETE_FAILED = UInt8(7)
comptime ANSWER_COMPARED = UInt8(8)
comptime ANSWER_COMPARE_FAILED = UInt8(9)


struct CopyAnswer(Copyable, Movable, Writable):
    """The owner's answer to a call: its `kind` (`ANSWER_*`) and what it
    carries."""

    var kind: UInt8
    var error: CopyError
    """`head_failed`, `put_failed`, `body_failed`, `delete_failed`,
    `compare_failed`: the error."""
    var meta: CopyHeadMeta
    """`head_found`: what the HEAD showed."""
    var same: Bool
    """`compared`: whether the object is the record's bytes."""

    def __init__(out self, kind: UInt8):
        self.kind = kind
        self.error = CopyError(UInt8(0), String())
        self.meta = CopyHeadMeta(0, String(), Optional[UInt64]())
        self.same = False

    @staticmethod
    def noticed() -> CopyAnswer:
        """The node was told."""
        return CopyAnswer(ANSWER_NOTICED)

    @staticmethod
    def head_found(var meta: CopyHeadMeta) -> CopyAnswer:
        """The HEAD found an object."""
        var a = CopyAnswer(ANSWER_HEAD_FOUND)
        a.meta = meta^
        return a^

    @staticmethod
    def head_failed(var error: CopyError) -> CopyAnswer:
        """The HEAD failed (404 included)."""
        var a = CopyAnswer(ANSWER_HEAD_FAILED)
        a.error = error^
        return a^

    @staticmethod
    def put_made() -> CopyAnswer:
        """The put was made."""
        return CopyAnswer(ANSWER_PUT_MADE)

    @staticmethod
    def put_failed(var error: CopyError) -> CopyAnswer:
        """The upstream refused or failed the put."""
        var a = CopyAnswer(ANSWER_PUT_FAILED)
        a.error = error^
        return a^

    @staticmethod
    def body_failed(var error: CopyError) -> CopyAnswer:
        """The body could not be opened or read, or failed its check."""
        var a = CopyAnswer(ANSWER_BODY_FAILED)
        a.error = error^
        return a^

    @staticmethod
    def delete_made() -> CopyAnswer:
        """The delete was acknowledged."""
        return CopyAnswer(ANSWER_DELETE_MADE)

    @staticmethod
    def delete_failed(var error: CopyError) -> CopyAnswer:
        """The upstream refused or failed the delete."""
        var a = CopyAnswer(ANSWER_DELETE_FAILED)
        a.error = error^
        return a^

    @staticmethod
    def compared(same: Bool) -> CopyAnswer:
        """The object was read to its end (or to the first byte past the
        length): `same` if it is the record's length and SHA-256."""
        var a = CopyAnswer(ANSWER_COMPARED)
        a.same = same
        return a^

    @staticmethod
    def compare_failed(var error: CopyError) -> CopyAnswer:
        """The read failed (404 included)."""
        var a = CopyAnswer(ANSWER_COMPARE_FAILED)
        a.error = error^
        return a^

    def write_to[W: Writer](self, mut writer: W):
        """The kind's name, with the error where it carries one."""
        var names: List[String] = [
            "noticed",
            "head_found",
            "head_failed",
            "put_made",
            "put_failed",
            "body_failed",
            "delete_made",
            "delete_failed",
            "compared",
            "compare_failed",
        ]
        writer.write(names[Int(self.kind)])
        var carries_error = (
            self.kind == ANSWER_HEAD_FAILED
            or self.kind == ANSWER_PUT_FAILED
            or self.kind == ANSWER_BODY_FAILED
            or self.kind == ANSWER_DELETE_FAILED
            or self.kind == ANSWER_COMPARE_FAILED
        )
        if carries_error:
            writer.write(" ", self.error)
