# =============================================================================
# shared.mojo: what the threads of the fill share.
#
# Four handles, each behind an `ArcPointer`, each with a lock of its own
# (`_Lock`, a pthread mutex, held for a few assignments, never across a call
# that waits) and, where one thread waits for another, a `_Signal` (a signal
# kept for the next wait, so a wake given before the wait is not lost).
# Flags a thread reads without its lock (done, stopping, cancelled, ...) are
# also kept as atomic `_Bit`s, and the methods the threads call across are
# `@no_inline`: the optimizer then cannot keep an old read of a plain field:
#
#   - `_Ask`: one call of a client, from its submission to its answer. The
#     client thread waits on the ask's signal; the engine thread answers it.
#     The first answer wins: a call that gave up (its time ran out) and an
#     answer that comes after are told apart by who finished it first.
#   - `_Shared`: the asks not yet answered, whether the service is stopping,
#     and the signal that wakes the engine thread.
#   - `_Worker`: the GETs one worker thread has been given, and its stop.
#   - `_GetLink`: one GET between its worker and the engine thread: what the
#     worker saw (the answer, a chunk of the body, the end, a failure) and
#     what the engine thread did (took the chunk, cancelled the GET). A chunk
#     is handed over whole, and the worker waits until the engine thread has
#     taken all of it before it reads on: one chunk in flight per GET, so a
#     slow engine slows the read of the body (the engine's back-pressure).
# =============================================================================

from std.builtin.swap import swap
from std.memory import ArcPointer, OwnedPointer
from std.memory.alloc import unsafe_alloc

from atomic_alias import AtomicI32
from std.ffi import external_call
from clock import Clock
from tierstore_fetch import Generation

from .error import FillError



# FFI-BOUNDARY: komira's `write(2)` (`komira_write_bytes`) to the descriptor
# -1, with a length of 0: it owns nothing, frees nothing, and keeps no
# pointer; the pointer to `t` is live for the call alone.
@no_inline
def _fence[T: AnyType](mut t: T):
    """Orders the fields of `t` against the lock calls around it. The
    methods of the structs below take `mut self`, which the optimizer reads
    as `self` being reached by no other pointer in the call: a store to a
    field before `unlock` may then be moved after it, and a load after `lock`
    before it, since the lock's calls get a pointer to the lock's own block
    and not to `self`. A call that is handed a pointer to `t` cannot be
    passed over so (it may read and write `t`), and this one, a `write` to a
    descriptor that is not open, does nothing else."""
    # SAFETY: the pointer is to `t`, live for the call; `komira_write_bytes` (komira's `write(2)`) to the
    # descriptor -1 fails with EBADF and reads no byte (the length is 0).
    _ = external_call["komira_write_bytes", Int](Int32(-1), Pointer(to=t), UInt64(0))


struct _Block(Movable):
    """64 bytes, 8-aligned: room for a `pthread_mutex_t` on Linux and macOS
    (40, 48 and 64 bytes)."""

    var words: SIMD[DType.uint64, 8]

    def __init__(out self):
        self.words = SIMD[DType.uint64, 8](0)


# FFI-BOUNDARY: libc's pthread mutex. `_Lock` owns the one block the mutex
# lives in (an `OwnedPointer[_Block]`, freed once, when the lock is destroyed,
# after `pthread_mutex_destroy`); libc is handed a pointer to that block for
# the length of each call and keeps none. Nothing outside this module sees
# the block or a pointer to it.
struct _Lock(Movable, Deinitable):
    """A mutual-exclusion lock, a pthread mutex. Its calls are libc calls,
    which the optimizer cannot move the plain fields they guard across
    (komira's `SpinMutex`, whose calls are atomic operations on a word,
    does not give that: a field read after its `lock` was seen as it was
    before)."""

    var _p: OwnedPointer[_Block]

    def __init__(out self):
        self._p = OwnedPointer(_Block())
        # SAFETY: the pointer is to the block `self._p` owns, which does not
        # move while the lock lives (moving the lock moves the owner, not
        # the block); `pthread_mutex_init` of a block of zeros with the
        # default attributes is what POSIX documents, and libc keeps no
        # pointer after it returns beyond the block itself.
        _ = external_call["pthread_mutex_init", Int32](Pointer(to=self._p[]), Int(0))

    def __del__(deinit self):
        # SAFETY: as in `__init__`; no thread holds or waits for a lock that
        # is destroyed (its users reach it through the handle that keeps it
        # alive).
        _ = external_call["pthread_mutex_destroy", Int32](Pointer(to=self._p[]))

    @no_inline
    def lock(mut self):
        """Blocks until the lock is taken by this call."""
        # SAFETY: as in `__init__`.
        _ = external_call["pthread_mutex_lock", Int32](Pointer(to=self._p[]))

    @no_inline
    def unlock(mut self):
        """Gives the lock back (the caller holds it)."""
        # SAFETY: as in `__init__`.
        _ = external_call["pthread_mutex_unlock", Int32](Pointer(to=self._p[]))


struct _Bit(Movable):
    """A flag one thread sets and others look at, an atomic word: the flags
    that a loop waits on are read through it, never through a plain field
    (a plain field read in a wait loop may be kept from the first look)."""

    # On the heap because `Atomic` is not movable (as komira's `SpinMutex`).
    var _word: OwnedPointer[AtomicI32]

    def __init__(out self):
        # SAFETY: `unsafe_alloc` returns storage for one `AtomicI32`; it is
        # initialised before the `OwnedPointer` takes ownership, and the
        # `OwnedPointer` frees it once, when this struct is destroyed.
        var raw = unsafe_alloc[AtomicI32](1)
        raw[] = AtomicI32(Int32(0))
        self._word = OwnedPointer[AtomicI32](unsafe_from_raw_pointer=raw)

    @no_inline
    def set(mut self, on: Bool):
        """Sets the flag to `on`."""
        self._word[].store(Int32(1) if on else Int32(0))

    @no_inline
    def get(mut self) -> Bool:
        """Whether the flag is set."""
        return self._word[].load() != Int32(0)

    @no_inline
    def put(mut self, v: Int):
        """Stores the word `v`."""
        self._word[].store(Int32(v))

    @no_inline
    def val(mut self) -> Int:
        """The word."""
        return Int(self._word[].load())

    @no_inline
    def claim(mut self) -> Bool:
        """Sets the flag if it is clear; whether this call set it (one of
        several callers gets true)."""
        var expected = Int32(0)
        return self._word[].compare_exchange(expected, Int32(1))

    @no_inline
    def take(mut self) -> Bool:
        """Clears the flag; whether it was set."""
        var expected = Int32(1)
        return self._word[].compare_exchange(expected, Int32(0))


struct _Signal(Movable):
    """A signal one thread gives (`notify`) and another waits for
    (`wait_until`), kept for the next wait when nobody waits. An atomic flag
    the waiter polls every 100 microseconds: the waits of this package run in
    slices of milliseconds, and the flag is read and written only with atomic
    operations (komira's `Condvar` keeps its flag in a plain field, which was
    seen stale across the wait it guards)."""

    var _bit: _Bit

    def __init__(out self):
        self._bit = _Bit()

    @no_inline
    def notify(mut self):
        """Gives the signal."""
        self._bit.set(True)

    @no_inline
    def _take(mut self) -> Bool:
        return self._bit.take()

    def wait_until[C: Clock](mut self, clock: C, deadline_ns: UInt64) -> Bool:
        """Waits until the signal is given (and takes it: true) or `clock`
        reads `deadline_ns` (false)."""
        while True:
            if self._take():
                return True
            if clock.now_ns() >= deadline_ns:
                return False
            _ = external_call["usleep", Int32](UInt32(100))


@fieldwise_init
struct _Given(Copyable, Movable):
    """What an ask was answered with, read in one look: `kind` is -1 for an
    answer with bytes, else the `FILL_*` kind of its failure."""

    var kind: Int
    var message: String
    var path: String
    var got: UInt64
    var object_size: UInt64


struct _Ask(Movable):
    """One call of a client (module header). Who answers it is settled by
    one atomic claim (`fin`), and the answer is told by one atomic word
    (`state`) that is stored after the answer's fields: a reader that sees
    the word sees the fields."""

    var lock: _Lock
    var cv: _Signal
    var id: UInt64
    var key: String
    var offset: UInt64
    var length: UInt64
    var cut: Bool
    """Whether a length past the end of the object is cut to it (else it is
    a failure)."""
    var claimed: _Bit
    """Set by the engine thread when it begins the ask."""
    var fin: _Bit
    """Set by the first answer."""
    var state: _Bit
    """0 while the ask waits, 1 for an answer with bytes, 2 + the `FILL_*`
    kind for a failure."""
    var message: String
    var path: String
    var got: UInt64
    """The bytes of the range the file holds, after the cut."""
    var object_size: UInt64

    def __init__(out self, id: UInt64, key: String, offset: UInt64, length: UInt64, cut: Bool):
        self.lock = _Lock()
        self.cv = _Signal()
        self.id = id
        self.key = key
        self.offset = offset
        self.length = length
        self.cut = cut
        self.claimed = _Bit()
        self.fin = _Bit()
        self.state = _Bit()
        self.message = String()
        self.path = String()
        self.got = 0
        self.object_size = 0

    @no_inline
    def finish_ok(mut self, path: String, got: UInt64, object_size: UInt64) -> Bool:
        """Answers the ask with its bytes' place; whether this answer was the
        first."""
        if not self.fin.claim():
            return False
        self.lock.lock()
        _fence(self)
        self.path = path
        self.got = got
        self.object_size = object_size
        _fence(self)
        self.lock.unlock()
        self.state.put(1)
        self.cv.notify()
        return True

    @no_inline
    def finish_failed(mut self, var failure: FillError) -> Bool:
        """Answers the ask with `failure`; whether this answer was the
        first."""
        if not self.fin.claim():
            return False
        self.lock.lock()
        _fence(self)
        self.message = failure.message.copy()
        _fence(self)
        self.lock.unlock()
        self.state.put(2 + Int(failure.kind))
        self.cv.notify()
        return True

    @no_inline
    def is_done(mut self) -> Bool:
        """Whether the ask has its answer."""
        return self.state.val() != 0

    @no_inline
    def begin(mut self) -> Bool:
        """Marks the ask taken by the engine thread; whether it was not
        taken before."""
        return self.claimed.claim()

    @no_inline
    def given(mut self) -> _Given:
        """The answer, whole (the ask is done)."""
        var state = self.state.val()
        self.lock.lock()
        _fence(self)
        var out = _Given(state - 2 if state >= 2 else -1, self.message.copy(), self.path.copy(), self.got, self.object_size)
        _fence(self)
        self.lock.unlock()
        return out^


struct _Shared(Movable):
    """The asks, the stop and the engine thread's signal (module header)."""

    var lock: _Lock
    var wake: _Signal
    var asks: List[ArcPointer[_Ask]]
    var stopping: Bool
    var stopping_bit: _Bit
    var next_ask: UInt64
    var forgotten: List[String]
    """Keys whose generation the node should learn again."""

    def __init__(out self):
        self.lock = _Lock()
        self.wake = _Signal()
        self.asks = List[ArcPointer[_Ask]]()
        self.stopping = False
        self.stopping_bit = _Bit()
        self.next_ask = 1
        self.forgotten = List[String]()

    @no_inline
    def forget(mut self, key: String):
        """Tells the engine thread to learn the generation of `key` again at
        its next ask (a range of it did not hash to the file's digest)."""
        self.lock.lock()
        _fence(self)
        self.forgotten.append(key)
        _fence(self)
        self.lock.unlock()
        self.wake.notify()

    @no_inline
    def take_forgotten(mut self) -> List[String]:
        """The keys to forget, and none left."""
        self.lock.lock()
        _fence(self)
        var out = self.forgotten.copy()
        self.forgotten.clear()
        _fence(self)
        self.lock.unlock()
        return out^

    @no_inline
    def submit(mut self, key: String, offset: UInt64, length: UInt64, cut: Bool) -> Optional[ArcPointer[_Ask]]:
        """Puts a new ask among the asks, and wakes the engine thread: none
        when the service is stopping."""
        self.lock.lock()
        _fence(self)
        if self.stopping:
            _fence(self)
            self.lock.unlock()
            return None
        var ask = ArcPointer[_Ask](_Ask(self.next_ask, key, offset, length, cut))
        self.next_ask += 1
        self.asks.append(ask.copy())
        _fence(self)
        self.lock.unlock()
        self.wake.notify()
        return Optional[ArcPointer[_Ask]](ask^)

    @no_inline
    def retire(mut self, id: UInt64):
        """Drops ask `id` from the asks."""
        self.lock.lock()
        _fence(self)
        for i in range(len(self.asks)):
            if self.asks[i][].id == id:
                _ = self.asks.pop(i)
                break
        _fence(self)
        self.lock.unlock()

    @no_inline
    def take_new(mut self) -> List[ArcPointer[_Ask]]:
        """The asks the engine thread has not begun, marked begun."""
        var out = List[ArcPointer[_Ask]]()
        self.lock.lock()
        _fence(self)
        for i in range(len(self.asks)):
            if self.asks[i][].begin():
                out.append(self.asks[i].copy())
        _fence(self)
        self.lock.unlock()
        return out^

    @no_inline
    def stop(mut self) -> List[ArcPointer[_Ask]]:
        """Marks the service stopping, and gives the asks not yet answered
        for the caller to answer."""
        self.lock.lock()
        _fence(self)
        self.stopping = True
        self.stopping_bit.set(True)
        var out = List[ArcPointer[_Ask]]()
        for i in range(len(self.asks)):
            out.append(self.asks[i].copy())
        _fence(self)
        self.lock.unlock()
        return out^

    @no_inline
    def is_stopping(mut self) -> Bool:
        """Whether the service is stopping."""
        return self.stopping_bit.get()


@fieldwise_init
struct _Failure(Copyable, Movable):
    """Why a GET failed, as the worker saw it: an `UPSTREAM_*` kind (the
    fetch engine's), the store's words, and the generation the object held
    when it was not the one asked for."""

    var kind: UInt8
    var reason: String
    var actual: Optional[Generation]


@fieldwise_init
struct _Seen(Copyable, Movable):
    """What a worker has shown of a GET since the engine thread last looked."""

    var answered: Bool
    var ended: Bool
    var failure: Optional[_Failure]


struct _GetLink(Movable):
    """One GET between its worker and the engine thread (module header)."""

    var lock: _Lock
    var cv: _Signal
    var answered: Bool
    var ended: Bool
    var failure: Optional[_Failure]
    var chunk: List[UInt8]
    var outstanding: Bool
    var cancelled: Bool
    var outstanding_bit: _Bit
    var cancelled_bit: _Bit

    def __init__(out self):
        self.lock = _Lock()
        self.cv = _Signal()
        self.answered = False
        self.ended = False
        self.failure = None
        self.chunk = List[UInt8]()
        self.outstanding = False
        self.cancelled = False
        self.outstanding_bit = _Bit()
        self.cancelled_bit = _Bit()

    @no_inline
    def hand(mut self, chunk: Span[UInt8, _]) -> Bool:
        """The worker's chunk of the body (the first one is the answer):
        false when the GET was cancelled, and the chunk is not kept."""
        self.lock.lock()
        _fence(self)
        var kept = not self.cancelled
        if kept:
            self.answered = True
            self.chunk = List[UInt8](capacity=len(chunk))
            self.chunk.extend(chunk)
            self.outstanding = True
            self.outstanding_bit.set(True)
        _fence(self)
        self.lock.unlock()
        return kept

    @no_inline
    def answer(mut self):
        """The worker's answer of a body with no chunk."""
        self.lock.lock()
        _fence(self)
        self.answered = True
        _fence(self)
        self.lock.unlock()

    @no_inline
    def end(mut self):
        """The worker read the body to its end."""
        self.lock.lock()
        _fence(self)
        self.ended = True
        _fence(self)
        self.lock.unlock()

    @no_inline
    def fail(mut self, var failure: _Failure):
        """The worker's GET failed (unless it was cancelled: nothing of a
        cancelled GET is told)."""
        self.lock.lock()
        _fence(self)
        if not self.cancelled:
            self.failure = Optional[_Failure](failure^)
        _fence(self)
        self.lock.unlock()

    @no_inline
    def cancel(mut self):
        """The engine thread cancels the GET: the worker stops at its next
        chunk."""
        self.lock.lock()
        _fence(self)
        self.cancelled = True
        self.cancelled_bit.set(True)
        _fence(self)
        self.lock.unlock()
        self.cv.notify()

    @no_inline
    def is_cancelled(mut self) -> Bool:
        """Whether the GET was cancelled."""
        return self.cancelled_bit.get()

    @no_inline
    def collect(mut self, mut pending: List[UInt8]) -> _Seen:
        """What the worker has shown; its chunk, when `pending` is empty,
        moves to `pending`."""
        self.lock.lock()
        _fence(self)
        if len(pending) == 0 and len(self.chunk) > 0:
            swap(pending, self.chunk)
        var seen = _Seen(self.answered, self.ended, self.failure.copy())
        _fence(self)
        self.lock.unlock()
        return seen^

    @no_inline
    def consumed(mut self):
        """The engine thread took all of the chunk: the worker reads on."""
        self.lock.lock()
        _fence(self)
        self.outstanding = False
        self.outstanding_bit.set(False)
        _fence(self)
        self.lock.unlock()
        self.cv.notify()

    @no_inline
    def is_taken(mut self) -> Bool:
        """Whether the worker may read on: the chunk it handed was taken, or
        the GET was cancelled."""
        return (not self.outstanding_bit.get()) or self.cancelled_bit.get()


@fieldwise_init
struct _Job(Copyable, Movable):
    """A GET given to a worker: the bytes `length` from `offset` of `key`,
    which should be of `generation`."""

    var id: UInt64
    var key: String
    var offset: UInt64
    var length: UInt64
    var generation: Generation
    var link: ArcPointer[_GetLink]


struct _Worker(Movable):
    """The inbox of one worker thread and its stop (module header)."""

    var lock: _Lock
    var cv: _Signal
    var inbox: List[_Job]
    var stopping: Bool
    var stopping_bit: _Bit

    def __init__(out self):
        self.lock = _Lock()
        self.cv = _Signal()
        self.inbox = List[_Job]()
        self.stopping = False
        self.stopping_bit = _Bit()

    @no_inline
    def push(mut self, var job: _Job):
        """Gives the worker a GET, and wakes it."""
        self.lock.lock()
        _fence(self)
        self.inbox.append(job^)
        _fence(self)
        self.lock.unlock()
        self.cv.notify()

    @no_inline
    def take(mut self) -> Optional[_Job]:
        """The oldest GET waiting, if any."""
        self.lock.lock()
        _fence(self)
        var job = Optional[_Job]()
        if len(self.inbox) > 0:
            job = Optional[_Job](self.inbox.pop(0))
        _fence(self)
        self.lock.unlock()
        return job^

    @no_inline
    def is_stopping(mut self) -> Bool:
        """Whether the worker was told to stop."""
        return self.stopping_bit.get()

    @no_inline
    def request_stop(mut self):
        """Tells the worker to stop once its inbox is empty, and wakes it."""
        self.lock.lock()
        _fence(self)
        self.stopping = True
        self.stopping_bit.set(True)
        _fence(self)
        self.lock.unlock()
        self.cv.notify()
