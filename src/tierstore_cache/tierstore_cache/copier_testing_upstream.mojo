# =============================================================================
# copier_testing_upstream.mojo: the upstream the copier's tests run it against,
# and the bodies its outbox gives back.
#
# The Rust tests copy to a `MemoryBackend` under a `FaultyBackend` (which
# counts the calls that reach it and fails the ones a test names) and a
# `GateBackend` (which holds a chosen call until the test releases it)
# (crates/tierstore/src/memory.rs, faulty.rs, gate.rs). `CopierUpstream` is the
# three, answering the calls the copier asks for (`CopyCall`) with the
# answers of the Rust backends, on a `CopierStore` (the bucket, which two
# nodes may share, as two copiers over one `MemoryBackend` do):
#
# - The bucket keeps each object's bytes and the generation it was written at,
#   and gives the tag a HEAD shows (the SHA-256 in hex). A create-only put of a
#   key held is `AlreadyExists`; a put under a tag is `NotFound` for no object
#   and `PreconditionFailed` for another tag; a put at a generation keeps it.
# - `replaces` is whether a plain put replaces the key (a store like Amazon S3,
#   the Rust tests' `Replacing`) or is refused with `AlreadyExists` (the
#   memory backend's own). `generations` is whether the store keeps a
#   generation and deletes on a tag; without it a put at a generation and a
#   delete on a tag are `Unsupported` (the Rust tests' `Plain`).
# - A call enters, in this order: the gates (a gate holds the first call that
#   matches its kind and key prefix, before the call is counted), the log (the
#   kind and key of every call that reached the store), the planned failures
#   (`fail_next`, `fail_next_with`, `fail_next_on`: a failed call never reads
#   its body), and then the call is done. A put reads its body from the
#   `CopierShelf`, hashes it through a `BodyCheck` as it goes and, if the body ends
#   with an error, answers `body_failed` and stores nothing. A body that
#   cannot be opened is `body_failed` before the call enters at all.
# =============================================================================

from std.memory import ArcPointer
from tstr_codec import TreeDigest

from .copier_actions import (
    CALL_DELETE,
    CALL_DELETE_IF_MATCH,
    CALL_HEAD,
    CALL_PUT,
    CALL_READ_COMPARE,
    COND_ABSENT,
    COND_NONE,
    COND_TAG,
    CopyAnswer,
    CopyCall,
    CopyHeadMeta,
)
from .copier_check import BodyCheck, CompareCheck
from .copier_error import (
    COPY_ERR_ALREADY_EXISTS,
    COPY_ERR_NOT_FOUND,
    COPY_ERR_PRECONDITION_FAILED,
    COPY_ERR_UNAVAILABLE,
    COPY_ERR_UNSUPPORTED,
    CopyError,
)
from .outbox_seq import OutboxSeq

comptime COPIER_OP_PUT = UInt8(0)
"""A put with no tag condition."""
comptime COPIER_OP_PUT_IF_MATCH = UInt8(1)
"""A put in place of the object with a tag."""
comptime COPIER_OP_GET = UInt8(2)
"""The read of an object."""
comptime COPIER_OP_HEAD = UInt8(3)
"""A HEAD."""
comptime COPIER_OP_DELETE = UInt8(4)
"""A delete."""
comptime COPIER_OP_DELETE_IF_MATCH = UInt8(5)
"""A delete on a tag."""


def copier_op_name(op: UInt8) -> String:
    """The Rust `Op` variant's name."""
    var names: List[String] = ["Put", "PutIfMatch", "Get", "Head", "Delete", "DeleteIfMatch"]
    return names[Int(op)]


def copier_text_bytes(text: String) -> List[UInt8]:
    """The bytes of `text`."""
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def _tag_of(bytes: List[UInt8]) -> String:
    return TreeDigest.of(Span(bytes)).hex()


def _op_of(call: CopyCall) -> UInt8:
    """The kind of call the Rust `FaultyBackend` tells apart."""
    if call.kind == CALL_PUT:
        return COPIER_OP_PUT_IF_MATCH if call.condition == COND_TAG else COPIER_OP_PUT
    if call.kind == CALL_HEAD:
        return COPIER_OP_HEAD
    if call.kind == CALL_DELETE:
        return COPIER_OP_DELETE
    if call.kind == CALL_DELETE_IF_MATCH:
        return COPIER_OP_DELETE_IF_MATCH
    return COPIER_OP_GET


def copier_failed_answer(call: CopyCall, var error: CopyError) -> CopyAnswer:
    """The answer to `call` that is the failure `error`."""
    if call.kind == CALL_HEAD:
        return CopyAnswer.head_failed(error^)
    if call.kind == CALL_PUT:
        return CopyAnswer.put_failed(error^)
    if call.kind == CALL_READ_COMPARE:
        return CopyAnswer.compare_failed(error^)
    return CopyAnswer.delete_failed(error^)


# ---- The bucket ----


struct _Object(Copyable, Movable):
    var key: String
    var bytes: List[UInt8]
    var generation: Optional[UInt64]

    def __init__(out self, key: String, var bytes: List[UInt8], generation: Optional[UInt64]):
        self.key = key
        self.bytes = bytes^
        self.generation = generation


struct _Objects(Movable):
    var held: List[_Object]

    def __init__(out self):
        self.held = List[_Object]()

    def find(self, key: String) -> Int:
        for i in range(len(self.held)):
            if self.held[i].key == key:
                return i
        return -1

    def store(mut self, key: String, var bytes: List[UInt8], generation: Optional[UInt64]):
        """Makes the object, replacing the key's."""
        var at = self.find(key)
        if at >= 0:
            _ = self.held.pop(at)
        self.held.append(_Object(key, bytes^, generation))


struct CopierStore(Copyable, Movable):
    """The bucket of the tests: its copies share one set of objects."""

    var _objects: ArcPointer[_Objects]

    def __init__(out self):
        self._objects = ArcPointer[_Objects](_Objects())

    def put(self, key: String, text: String):
        """Writes `text` under `key` as an object with no generation (the
        write of a client that sets none), replacing the key's."""
        self._objects[].store(key, copier_text_bytes(text), Optional[UInt64]())

    def seed(self, key: String, text: String, generation: UInt64):
        """Writes `text` under `key` as an object of `generation`."""
        self._objects[].store(key, copier_text_bytes(text), Optional[UInt64](generation))

    def remove(self, key: String):
        """Removes the object under `key`, if any."""
        var at = self._objects[].find(key)
        if at >= 0:
            _ = self._objects[].held.pop(at)

    def held(self, key: String) -> Bool:
        """Whether `key` has an object."""
        return self._objects[].find(key) >= 0

    def bytes_of(self, key: String) raises -> List[UInt8]:
        """The bytes under `key`; raises if there is no object."""
        var at = self._objects[].find(key)
        if at < 0:
            raise Error(String("CopierError: no object under ", key))
        return self._objects[].held[at].bytes.copy()

    def generation_of(self, key: String) raises -> Optional[UInt64]:
        """The generation the object under `key` was written at (none for
        one written without); raises if there is no object."""
        var at = self._objects[].find(key)
        if at < 0:
            raise Error(String("CopierError: no object under ", key))
        return self._objects[].held[at].generation


# ---- The bodies ----


@fieldwise_init
struct _Shelved(Copyable, Movable):
    var seq: OutboxSeq
    var open_error: Optional[CopyError]
    var chunks: List[List[UInt8]]
    var end_error: Optional[CopyError]


struct CopierShelf(Copyable, Movable):
    """What the outbox gives back for a record's body: bytes in two chunks,
    a read that fails at once, or bytes and then an error; or one body for
    every record (`fixed`)."""

    var _shelved: List[_Shelved]
    var _fixed: Optional[List[UInt8]]

    def __init__(out self):
        self._shelved = List[_Shelved]()
        self._fixed = Optional[List[UInt8]]()

    def body(mut self, seq: OutboxSeq, text: String):
        """The body of record `seq`: `text`, in two chunks."""
        var bytes = copier_text_bytes(text)
        var half = len(bytes) // 2
        var chunks = List[List[UInt8]]()
        chunks.append(List[UInt8](Span(bytes)[0:half]))
        chunks.append(List[UInt8](Span(bytes)[half : len(bytes)]))
        self._shelved.append(_Shelved(seq, Optional[CopyError](), chunks^, Optional[CopyError]()))

    def unreadable(mut self, seq: OutboxSeq, var error: CopyError):
        """The body of record `seq` cannot be opened: `error`."""
        self._shelved.append(_Shelved(seq, Optional[CopyError](error^), List[List[UInt8]](), Optional[CopyError]()))

    def breaks_after(mut self, seq: OutboxSeq, text: String, var error: CopyError):
        """The body of record `seq` is `text`, in one chunk, and then
        `error`."""
        var chunks = List[List[UInt8]]()
        chunks.append(copier_text_bytes(text))
        self._shelved.append(_Shelved(seq, Optional[CopyError](), chunks^, Optional[CopyError](error^)))

    def fixed(mut self, text: String):
        """The body of every record that has none of its own: `text`, in one
        chunk."""
        self._fixed = Optional[List[UInt8]](copier_text_bytes(text))

    def get(self, seq: OutboxSeq) raises -> _Shelved:
        """What the outbox gives back for record `seq`; raises if nothing was
        shelved for it."""
        for i in range(len(self._shelved)):
            if self._shelved[i].seq == seq:
                return self._shelved[i].copy()
        if Bool(self._fixed):
            var chunks = List[List[UInt8]]()
            chunks.append(self._fixed.value().copy())
            return _Shelved(seq, Optional[CopyError](), chunks^, Optional[CopyError]())
        raise Error(String("CopierError: no body shelved for ", seq))


# ---- The upstream ----


@fieldwise_init
struct _Logged(Copyable, Movable):
    var op: UInt8
    var key: String


@fieldwise_init
struct _Planned(Copyable, Movable):
    var op: UInt8
    var error: CopyError


@fieldwise_init
struct _Rule(Copyable, Movable):
    var op: UInt8
    var prefix: String
    var error: Optional[CopyError]


struct _Gate(Copyable, Movable):
    var op: UInt8
    var prefix: String
    var taken: Bool
    var parked: Bool
    var failure: Optional[CopyError]

    def __init__(out self, op: UInt8, prefix: String):
        self.op = op
        self.prefix = prefix
        self.taken = False
        self.parked = False
        self.failure = Optional[CopyError]()


struct CopierServed(Copyable, Movable):
    """What the upstream did with a call: it answered it, or a gate took it
    (`gate`) and it waits for the gate's release."""

    var parked: Bool
    var gate: Int
    var answer: CopyAnswer

    def __init__(out self, parked: Bool, gate: Int, var answer: CopyAnswer):
        self.parked = parked
        self.gate = gate
        self.answer = answer^


struct CopierUpstream(Movable):
    """The upstream of the copier's tests (module header)."""

    var store: CopierStore
    var replaces: Bool
    var generations: Bool
    var _log: List[_Logged]
    var _planned: List[_Planned]
    var _rules: List[_Rule]
    var _gates: List[_Gate]

    def __init__(out self, store: CopierStore, replaces: Bool = False, generations: Bool = True):
        """An upstream over `store`; `replaces` and `generations` as in the
        module header (a plain put refused on a held key, a store that keeps
        generations: the memory backend's own)."""
        self.store = store.copy()
        self.replaces = replaces
        self.generations = generations
        self._log = List[_Logged]()
        self._planned = List[_Planned]()
        self._rules = List[_Rule]()
        self._gates = List[_Gate]()

    # ---- The plan of failures ----

    def fail_next(mut self, op: UInt8, count: Int):
        """Fails the next `count` calls of kind `op` with `Unavailable`, in
        place of the failures planned for that kind before."""
        var kept = List[_Planned]()
        for i in range(len(self._planned)):
            if self._planned[i].op != op:
                kept.append(self._planned[i].copy())
        for _ in range(count):
            var text = String(copier_op_name(op), " failed on purpose")
            kept.append(_Planned(op, CopyError(COPY_ERR_UNAVAILABLE, text)))
        self._planned = kept^

    def fail_next_with(mut self, op: UInt8, error: CopyError):
        """Fails one more call of kind `op`, after those already planned to
        fail, with `error`."""
        self._planned.append(_Planned(op, error.copy()))

    def fail_next_on(mut self, op: UInt8, key_prefix: String, error: CopyError):
        """Fails the next call of kind `op` on a key that starts with
        `key_prefix` with `error`."""
        self._rules.append(_Rule(op, key_prefix, Optional[CopyError](error.copy())))

    # ---- What reached the store ----

    def call_count(self) -> Int:
        """How many calls reached the store, the failed ones included."""
        return len(self._log)

    def ops(self) -> List[UInt8]:
        """The kind of each call that reached the store, in order."""
        var out = List[UInt8]()
        for i in range(len(self._log)):
            out.append(self._log[i].op)
        return out^

    def ops_on(self, key: String) -> List[UInt8]:
        """The kind of each call on `key` that reached the store, in order."""
        var out = List[UInt8]()
        for i in range(len(self._log)):
            if self._log[i].key == key:
                out.append(self._log[i].op)
        return out^

    def calls(self, op: UInt8) -> Int:
        """How many calls of kind `op` reached the store."""
        var n = 0
        for i in range(len(self._log)):
            if self._log[i].op == op:
                n += 1
        return n

    def calls_on(self, op: UInt8, key: String) -> Int:
        """How many calls of kind `op` reached the store on exactly `key`."""
        var n = 0
        for i in range(len(self._log)):
            if self._log[i].op == op and self._log[i].key == key:
                n += 1
        return n

    # ---- The gates ----

    def gate(mut self, op: UInt8, key_prefix: String) -> Int:
        """Holds the next call of kind `op` on a key that starts with
        `key_prefix`, before it reaches the store, until it is released. The
        gate takes that one call only. Returns the gate's number."""
        self._gates.append(_Gate(op, key_prefix))
        return len(self._gates) - 1

    def gate_taken(self, gate: Int) -> Bool:
        """Whether the gate has taken its call (at every later time too)."""
        return self._gates[gate].taken

    def gate_parked(self, gate: Int) -> Bool:
        """Whether the gate holds its call now."""
        return self._gates[gate].parked

    def release(mut self, gate: Int) -> Bool:
        """Lets the held call go on as if it had never been held: whether a
        call was held."""
        if not self._gates[gate].parked:
            return False
        self._gates[gate].parked = False
        return True

    def release_with(mut self, gate: Int, error: CopyError) -> Bool:
        """Lets the held call go on with `error` as its answer instead of its
        own: the store never sees the call. Whether a call was held."""
        if not self._gates[gate].parked:
            return False
        self._gates[gate].parked = False
        self._gates[gate].failure = Optional[CopyError](error.copy())
        return True

    # ---- Serving ----

    def serve(mut self, call: CopyCall, shelf: CopierShelf) raises -> CopierServed:
        """Does `call`: a gate takes it (it is then `CopierServed.parked`), or it
        enters the store and is answered."""
        if call.kind == CALL_PUT:
            var shelved = shelf.get(call.seq)
            if Bool(shelved.open_error):
                return CopierServed(False, -1, CopyAnswer.body_failed(shelved.open_error.value().copy()))
        var op = _op_of(call)
        for i in range(len(self._gates)):
            var gate = self._gates[i].copy()
            if gate.op == op and not gate.taken and call.key.startswith(gate.prefix):
                self._gates[i].taken = True
                self._gates[i].parked = True
                return CopierServed(True, i, CopyAnswer.noticed())
        return self._enter(call, shelf, op)

    def resume(mut self, call: CopyCall, gate: Int, shelf: CopierShelf) raises -> CopierServed:
        """Does `call` that `gate` held, after its release."""
        var failure = self._gates[gate].failure.copy()
        if Bool(failure):
            return CopierServed(False, -1, copier_failed_answer(call, failure.value().copy()))
        return self._enter(call, shelf, _op_of(call))

    def _enter(mut self, call: CopyCall, shelf: CopierShelf, op: UInt8) raises -> CopierServed:
        self._log.append(_Logged(op, call.key))
        var injected = self._take_failure(op, call.key)
        if Bool(injected):
            return CopierServed(False, -1, copier_failed_answer(call, injected.value().copy()))
        return CopierServed(False, -1, self._do(call, shelf))

    def _take_failure(mut self, op: UInt8, key: String) -> Optional[CopyError]:
        """The failure planned for this call, if any: the first planned for
        its kind, else the first rule of its kind and key; each is used up
        by the call, so a matching rule is used up even when a planned
        failure is the one returned, as in Rust's `FaultyBackend::arrive`
        (crates/tierstore/src/faulty.rs)."""
        var injected = Optional[CopyError]()
        for i in range(len(self._planned)):
            if self._planned[i].op == op:
                injected = Optional[CopyError](self._planned[i].error.copy())
                _ = self._planned.pop(i)
                break
        var keyed = Optional[CopyError]()
        for i in range(len(self._rules)):
            if self._rules[i].op == op and key.startswith(self._rules[i].prefix) and Bool(self._rules[i].error):
                keyed = self._rules[i].error.copy()
                self._rules[i].error = Optional[CopyError]()
                break
        if Bool(injected):
            return injected^
        return keyed^

    def _do(self, call: CopyCall, shelf: CopierShelf) raises -> CopyAnswer:
        var key = call.key
        var at = self.store._objects[].find(key)
        if call.kind == CALL_HEAD:
            if at < 0:
                return CopyAnswer.head_failed(CopyError(COPY_ERR_NOT_FOUND, key))
            ref held = self.store._objects[].held[at]
            return CopyAnswer.head_found(CopyHeadMeta(UInt64(len(held.bytes)), _tag_of(held.bytes), held.generation))
        if call.kind == CALL_DELETE:
            self.store.remove(key)
            return CopyAnswer.delete_made()
        if call.kind == CALL_DELETE_IF_MATCH:
            if not self.generations:
                return CopyAnswer.delete_failed(
                    CopyError(COPY_ERR_UNSUPPORTED, "delete_if_match: this backend does not do it")
                )
            if at < 0:
                return CopyAnswer.delete_failed(CopyError(COPY_ERR_NOT_FOUND, key))
            if _tag_of(self.store._objects[].held[at].bytes) != call.tag:
                return CopyAnswer.delete_failed(CopyError(COPY_ERR_PRECONDITION_FAILED, key))
            self.store.remove(key)
            return CopyAnswer.delete_made()
        if call.kind == CALL_READ_COMPARE:
            return self._read(call, at)
        return self._put(call, shelf, at)

    def _read(self, call: CopyCall, at: Int) -> CopyAnswer:
        """The read of the object under `call.key`, compared with the
        record's length and SHA-256 in two chunks."""
        if at < 0:
            return CopyAnswer.compare_failed(CopyError(COPY_ERR_NOT_FOUND, call.key))
        var bytes = self.store._objects[].held[at].bytes.copy()
        var half = len(bytes) // 2
        var check = CompareCheck(call.len, call.sha256)
        if not check.take(Span(bytes)[0:half]):
            return CopyAnswer.compared(False)
        if not check.take(Span(bytes)[half : len(bytes)]):
            return CopyAnswer.compared(False)
        return CopyAnswer.compared(check.same())

    def _put(self, call: CopyCall, shelf: CopierShelf, at: Int) raises -> CopyAnswer:
        """The put of the record's body, read from the shelf through a
        `BodyCheck`."""
        var shelved = shelf.get(call.seq)
        var check = BodyCheck(call.key, call.len, call.sha256)
        var bytes = List[UInt8]()
        for i in range(len(shelved.chunks)):
            var bad = check.take(Span(shelved.chunks[i]))
            if Bool(bad):
                return CopyAnswer.body_failed(bad.value().copy())
            bytes.extend(Span(shelved.chunks[i]))
        if Bool(shelved.end_error):
            return CopyAnswer.body_failed(shelved.end_error.value().copy())
        var short = check.finish()
        if Bool(short):
            return CopyAnswer.body_failed(short.value().copy())
        var generation = Optional[UInt64](call.generation) if call.generation > 0 else Optional[UInt64]()
        var unsupported = CopyError(COPY_ERR_UNSUPPORTED, "put_stream_generation: this backend does not do it")
        if call.condition == COND_TAG:
            if not self.generations:
                return CopyAnswer.put_failed(unsupported^)
            if at < 0:
                return CopyAnswer.put_failed(CopyError(COPY_ERR_NOT_FOUND, call.key))
            if _tag_of(self.store._objects[].held[at].bytes) != call.tag:
                return CopyAnswer.put_failed(CopyError(COPY_ERR_PRECONDITION_FAILED, call.key))
        elif call.condition == COND_ABSENT:
            if call.generation > 0 and not self.generations:
                return CopyAnswer.put_failed(unsupported^)
            if at >= 0:
                return CopyAnswer.put_failed(CopyError(COPY_ERR_ALREADY_EXISTS, call.key))
        elif at >= 0 and not self.replaces:
            return CopyAnswer.put_failed(CopyError(COPY_ERR_ALREADY_EXISTS, call.key))
        self.store._objects[].store(call.key, bytes^, generation)
        return CopyAnswer.put_made()
