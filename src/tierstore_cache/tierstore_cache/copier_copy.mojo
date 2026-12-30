# =============================================================================
# copier_copy.mojo: one attempt of one record's copy, and what its answers mean.
#
# A port of crates/tierstore/src/outbox_copier/copy.rs (docs/design/
# ack-levels.md 7.2 and 7.4; for a record that carries a generation, docs/
# design/write-behind-ownership.md 5.1 and 5.2) as a state machine that does no
# I/O. `CopyAttempt` holds the one call it waits for (`call`), and takes the
# owner's answer to it (`answer`); the answer moves it to its next call or to
# its end (`end`), which is one of `AttemptEnd`'s three: the record passed, it
# is tried again, or it is kept.
#
# What an attempt sends, as the Rust one does:
#   - A record with a generation above 0 first has the owner tell the node
#     (`CALL_NOTICE`), if the copier was told to (`Copier.set_claimed`).
#   - A delete at generation 0 is a delete; a NotFound passes it.
#   - A create-only put, and a plain put at generation 0, is one put; a
#     create-only put's "exists" is followed by a HEAD of the key and, when
#     the size is the record's, a read of the object (`found`).
#   - A delete or a plain put at a generation is up to `COPIER_ROUNDS` rounds of a
#     HEAD (to the heads store if the copier was told to) and a write: a
#     generation above the record's passes it as fenced with nothing sent; a
#     write is sent only in place of the object the HEAD showed (or, for a put,
#     in place of none); an answer that says the key changed starts another
#     round.
# =============================================================================

from .copier_actions import (
    ANSWER_BODY_FAILED,
    ANSWER_COMPARED,
    ANSWER_COMPARE_FAILED,
    ANSWER_DELETE_FAILED,
    ANSWER_DELETE_MADE,
    ANSWER_HEAD_FAILED,
    ANSWER_HEAD_FOUND,
    ANSWER_NOTICED,
    ANSWER_PUT_FAILED,
    ANSWER_PUT_MADE,
    COND_ABSENT,
    COND_NONE,
    COND_TAG,
    CopyAnswer,
    CopyCall,
)
from .copier_error import (
    COPY_ERR_ALREADY_EXISTS,
    COPY_ERR_CONFLICT,
    COPY_ERR_NOT_FOUND,
    COPY_ERR_PRECONDITION_FAILED,
    CopyError,
)
from .copier_values import CopyRecord, KeptWhy, Passed
from .outbox_seq import OutboxSeq

comptime COPIER_ROUNDS = 8
"""How many times an attempt of a record with a generation sends HEAD and then
its write, when the answer to the write says the key changed since the HEAD."""

comptime _P_NOTICE = UInt8(0)
comptime _P_HEAD = UInt8(1)
comptime _P_PUT_ROUND = UInt8(2)
comptime _P_DELETE_ROUND = UInt8(3)
comptime _P_PUT = UInt8(4)
comptime _P_DELETE = UInt8(5)
comptime _P_FOUND_HEAD = UInt8(6)
comptime _P_FOUND_READ = UInt8(7)
comptime _P_DONE = UInt8(8)


struct AttemptEnd(Copyable, Equatable, Movable, Writable):
    """How an attempt ended: the record passed, it failed for a reason that
    can pass (the record is tried again), or it is kept for the operator."""

    var _kind: UInt8
    var how: Passed
    """`passed`: how."""
    var error: CopyError
    """`retry`: the failure."""
    var why: KeptWhy
    """`kept`: why."""

    def __init__(out self, kind: UInt8, how: Passed, var error: CopyError, var why: KeptWhy):
        self._kind = kind
        self.how = how
        self.error = error^
        self.why = why^

    @staticmethod
    def passed(how: Passed) -> AttemptEnd:
        """The record no longer needs copying."""
        return AttemptEnd(UInt8(0), how, CopyError(UInt8(0), String()), KeptWhy.conflict())

    @staticmethod
    def retry(var error: CopyError) -> AttemptEnd:
        """It failed for a reason that can pass: the record is tried again."""
        return AttemptEnd(UInt8(1), Passed.created(), error^, KeptWhy.conflict())

    @staticmethod
    def kept(var why: KeptWhy) -> AttemptEnd:
        """It is kept for the operator."""
        return AttemptEnd(UInt8(2), Passed.created(), CopyError(UInt8(0), String()), why^)

    def is_passed(self) -> Bool:
        """Whether the record passed."""
        return self._kind == 0

    def is_retry(self) -> Bool:
        """Whether the record is tried again."""
        return self._kind == 1

    def is_kept(self) -> Bool:
        """Whether the record is kept."""
        return self._kind == 2

    def __eq__(self, other: AttemptEnd) -> Bool:
        if self._kind != other._kind:
            return False
        if self._kind == 0:
            return self.how == other.how
        if self._kind == 1:
            return self.error == other.error
        return self.why == other.why

    def __ne__(self, other: AttemptEnd) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`Passed(how)`, `Retry(error)` or `Kept(why)`."""
        if self._kind == 0:
            writer.write("Passed(", self.how, ")")
        elif self._kind == 1:
            writer.write("Retry(", self.error, ")")
        else:
            writer.write("Kept(", self.why, ")")


def copier_refused_or_retried(var error: CopyError) -> AttemptEnd:
    """The end of a failed put or delete: tried again when the failure can
    pass (unavailable, busy, a 409, a full store, a 404), kept when the answer
    will not change (docs/design/ack-levels.md 7.2). `COPY_ERR_OTHER` is what
    a store gives for an answer it has no name for (a 400 or another 4xx, a
    501, an answer it cannot read), so it is kept; the answers that can pass
    (408, 429, a 5xx, a dropped connection) are `COPY_ERR_UNAVAILABLE`."""
    if error.can_pass():
        return AttemptEnd.retry(error^)
    return AttemptEnd.kept(KeptWhy.refused(error^))


def _changed(error: CopyError) -> Bool:
    """Whether the answer to a conditional write or delete says that the key
    changed since the HEAD: another tag (412), no object (404) or a delete
    under way (409)."""
    return (
        error.kind == COPY_ERR_PRECONDITION_FAILED
        or error.kind == COPY_ERR_NOT_FOUND
        or error.kind == COPY_ERR_CONFLICT
    )


def _accepts(kind: UInt8, phase: UInt8) -> Bool:
    """Whether an answer of `kind` is one the attempt in `phase` waits for."""
    if kind == ANSWER_NOTICED:
        return phase == _P_NOTICE
    if kind == ANSWER_HEAD_FOUND or kind == ANSWER_HEAD_FAILED:
        return phase == _P_HEAD or phase == _P_FOUND_HEAD
    if kind == ANSWER_PUT_MADE or kind == ANSWER_PUT_FAILED or kind == ANSWER_BODY_FAILED:
        return phase == _P_PUT or phase == _P_PUT_ROUND
    if kind == ANSWER_DELETE_MADE or kind == ANSWER_DELETE_FAILED:
        return phase == _P_DELETE or phase == _P_DELETE_ROUND
    return phase == _P_FOUND_READ


struct CopyAttempt(Copyable, Movable):
    """One attempt of one record's copy (module header)."""

    var _record: CopyRecord
    var _heads: Bool
    var _phase: UInt8
    var _round: Int
    var _call: Optional[CopyCall]
    var _end: Optional[AttemptEnd]

    def __init__(out self, var record: CopyRecord, claimed: Bool, heads: Bool):
        """An attempt of `record`: it tells the node first if `claimed` and
        the record has a generation, and sends the HEAD of its fence to the
        heads store if `heads`."""
        self._record = record^
        self._heads = heads
        self._phase = _P_NOTICE
        self._round = 0
        self._call = Optional[CopyCall]()
        self._end = Optional[AttemptEnd]()
        if self._record.generation > 0 and claimed:
            self._call = Optional[CopyCall](
                CopyCall.notice(self._record.seq, self._record.key, self._record.generation)
            )
        else:
            self._route()

    def seq(self) -> OutboxSeq:
        """The record's number."""
        return self._record.seq

    def call(self) -> Optional[CopyCall]:
        """The call the attempt waits for the answer to, if it has not
        ended."""
        return self._call.copy()

    def end(self) -> Optional[AttemptEnd]:
        """How the attempt ended, once it has."""
        return self._end.copy()

    def answer(mut self, answer: CopyAnswer) -> Bool:
        """Takes the owner's answer to the call: whether it was one the
        attempt waits for (an answer of another kind, or after the attempt
        ended, changes nothing)."""
        if Bool(self._end) or not _accepts(answer.kind, self._phase):
            return False
        var kind = answer.kind
        if kind == ANSWER_NOTICED:
            self._route()
        elif kind == ANSWER_HEAD_FOUND:
            self._head_found(answer.meta.size, answer.meta.tag, answer.meta.generation)
        elif kind == ANSWER_HEAD_FAILED:
            self._head_failed(answer.error)
        elif kind == ANSWER_PUT_MADE:
            self._finish(AttemptEnd.passed(Passed.created()))
        elif kind == ANSWER_PUT_FAILED:
            self._put_failed(answer.error)
        elif kind == ANSWER_BODY_FAILED:
            self._finish(AttemptEnd.kept(KeptWhy.read_back(answer.error.copy())))
        elif kind == ANSWER_DELETE_MADE:
            self._finish(AttemptEnd.passed(Passed.deleted()))
        elif kind == ANSWER_DELETE_FAILED:
            self._delete_failed(answer.error)
        elif kind == ANSWER_COMPARED:
            if answer.same:
                self._finish(AttemptEnd.passed(Passed.same()))
            else:
                self._finish(AttemptEnd.kept(KeptWhy.conflict()))
        else:
            self._compare_failed(answer.error)
        return True

    def _finish(mut self, var end: AttemptEnd):
        self._phase = _P_DONE
        self._call = Optional[CopyCall]()
        self._end = Optional[AttemptEnd](end^)

    def _ask(mut self, phase: UInt8, var call: CopyCall):
        self._phase = phase
        self._call = Optional[CopyCall](call^)

    def _route(mut self):
        """The first call of the record's copy."""
        var record = self._record.copy()
        if record.is_delete():
            if record.generation > 0:
                self._next_round()
            else:
                self._ask(_P_DELETE, CopyCall.delete(record.seq, record.key))
            return
        var put = record.action.put_record()
        if not put.mode.is_create() and record.generation > 0:
            self._next_round()
        else:
            var condition = COND_ABSENT if put.mode.is_create() else COND_NONE
            self._ask(
                _P_PUT,
                CopyCall.put(record.seq, record.key, put.len, put.sha256, condition, String(), record.generation),
            )

    def _next_round(mut self):
        """Starts a round of a record with a generation: a HEAD of its key,
        or the end of the attempt when `COPIER_ROUNDS` rounds did not settle."""
        if self._round >= COPIER_ROUNDS:
            var text = String(self._record.key, " changed in each of ", COPIER_ROUNDS, " rounds of writing it")
            self._finish(AttemptEnd.retry(CopyError(COPY_ERR_CONFLICT, text)))
            return
        self._round += 1
        self._ask(_P_HEAD, CopyCall.head(self._record.seq, self._record.key, self._heads))

    def _send_round(mut self, tag: Optional[String]):
        """The write of a plain put's round: in place of the object the HEAD
        showed, or of none."""
        var record = self._record.copy()
        var put = record.action.put_record()
        var condition = COND_TAG if Bool(tag) else COND_ABSENT
        self._ask(
            _P_PUT_ROUND,
            CopyCall.put(
                record.seq, record.key, put.len, put.sha256, condition, tag.value() if Bool(tag) else String(), record.generation
            ),
        )

    def _head_found(mut self, size: UInt64, tag: String, generation: Optional[UInt64]):
        if self._phase == _P_FOUND_HEAD:
            var put = self._record.action.put_record()
            if size != put.len:
                self._finish(AttemptEnd.kept(KeptWhy.conflict()))
            else:
                self._ask(
                    _P_FOUND_READ, CopyCall.read_compare(self._record.seq, self._record.key, put.len, put.sha256)
                )
            return
        var held = generation.value() if Bool(generation) else UInt64(0)
        if held > self._record.generation:
            self._finish(AttemptEnd.passed(Passed.fenced(held)))
        elif self._record.is_delete():
            self._ask(_P_DELETE_ROUND, CopyCall.delete_if_match(self._record.seq, self._record.key, tag))
        else:
            self._send_round(Optional[String](tag))

    def _head_failed(mut self, error: CopyError):
        if self._phase == _P_HEAD and error.kind == COPY_ERR_NOT_FOUND:
            if self._record.is_delete():
                self._finish(AttemptEnd.passed(Passed.deleted()))
            else:
                self._send_round(Optional[String]())
        else:
            self._finish(AttemptEnd.retry(error.copy()))

    def _put_failed(mut self, error: CopyError):
        if self._phase == _P_PUT_ROUND:
            if _changed(error) or error.kind == COPY_ERR_ALREADY_EXISTS:
                self._next_round()
            else:
                self._finish(copier_refused_or_retried(error.copy()))
            return
        var put = self._record.action.put_record()
        if error.kind == COPY_ERR_ALREADY_EXISTS and put.mode.is_create():
            self._ask(_P_FOUND_HEAD, CopyCall.head(self._record.seq, self._record.key, False))
        else:
            self._finish(copier_refused_or_retried(error.copy()))

    def _delete_failed(mut self, error: CopyError):
        if self._phase == _P_DELETE_ROUND:
            if _changed(error):
                self._next_round()
            else:
                self._finish(copier_refused_or_retried(error.copy()))
        elif error.kind == COPY_ERR_NOT_FOUND:
            self._finish(AttemptEnd.passed(Passed.deleted()))
        else:
            self._finish(copier_refused_or_retried(error.copy()))

    def _compare_failed(mut self, error: CopyError):
        """A read of an object that is gone by the time it is read (a delete
        came between the HEAD and the read) is a conflict: a retry gets the
        true answer."""
        if error.kind == COPY_ERR_NOT_FOUND:
            self._finish(AttemptEnd.retry(CopyError(COPY_ERR_CONFLICT, self._record.key)))
        else:
            self._finish(AttemptEnd.retry(error.copy()))
