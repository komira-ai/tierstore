# =============================================================================
# upstream.mojo: the store tierstore reads from and writes to, over the
# endpoints of one logical store.
#
# `Upstream[S, C]` holds the endpoints (one `RefinedStore` each: the front
# doors of one bucket, docs/design/multi-endpoint-store.md), sized when it is
# made, and a clock. It ports three behaviours of the Rust release's
# crates/objstore-s3:
#
# FAILOVER (failover.rs, health.rs). Each request goes to the next endpoint
# in turn (health.mojo). A send that never reached the store (`NOT_SENT`) is
# sent again to the next endpoint; so is a read or a HEAD whose endpoint
# stalled and was then set aside; any other failure ends the request at once
# with its error. A request is sent again only if it took no byte of its body
# and gave no byte to its sink (bodies.mojo), and at most
# `endpoint_attempts` times in all; the last failure is the error. An answer
# of any status puts its endpoint back in turn and begins a pass over the
# failed aborts (cleanup.mojo); a stall or a failed connect sets it aside
# unless it is the last in turn. An endpoint whose time aside is up is probed
# (one HEAD of `PROBE_KEY`, whose answer of any status counts) by the next
# `run_pending`.
#
# CUT-PUT REPAIR (cut_put.rs). A write of at most `single_put_max` bytes is
# one PUT carrying its token and naming `Content-Type: application/octet-stream`
# (`OBJECT_TYPE`), as the Rust release's PUT does. A PUT that got no answer (it stalled, its
# connection went, or its body failed) is followed, once
# `cut_put_look_after_ns` has passed, by the look at its key; a PUT that never
# reached the store is not. A create-only PUT is preceded by the repair of a
# key the upstream has a record of.
#
# ABORT CLEAN-UP (multipart.rs, cleanup.rs). A longer write is a multipart
# upload; one that fails hands the abort of its upload over and raises its own
# error. An abort that fails is kept and sent again when the store next
# answers.
#
# PASS-THROUGH (the S3 front, step T5). `list_page`, `delete`,
# `copy_object` and a client's own multipart upload (`create_upload`,
# `upload_part`, `complete_upload`, `abort_upload`) are sent as the verbs
# above are, by the same failover: a listing is a read (a GET), sent again
# after a stall as `head` is; the others are sent again only when they never
# reached the store, as the Rust release's store sends every request but a
# GET or a HEAD (crates/objstore-s3/src/s3/mod.rs, `send`). A client's upload
# is the client's: its failure is the client's to abort, as S3 leaves it.
#
# The work after a failed write (the looks, the aborts, the passes over the
# failed aborts) and the probes never run inside the request that caused
# them: `run_pending` runs what is due, so a caller is never held by them.
# Everything is bounded when the upstream is made: the endpoints, the tasks
# (`CLEANUPS_AT_ONCE`), the record of cut PUTs (`CUTS_KEPT`) and the failed
# aborts (`FAILED_ABORTS_KEPT`).
#
# Every error this file raises itself starts with `UpstreamError:` or is a
# `StoreError`; a store's error is raised unchanged.
# =============================================================================

from clock import Clock
from containers.slab import Slab
from objectstore import (
    ChunkSink,
    ChunkSource,
    CompletedPart,
    ContentType,
    GetRange,
    ListCursor,
    ListPage,
    ObjectMeta,
    Path,
    PutOptions,
    RefinedStore,
    STORE_ERR_NOT_FOUND,
    STORE_ERR_PRECONDITION,
    StoreError,
    UploadId,
    UserMetadata,
    WritePrecondition,
)

from .bodies import _BodyWindow, _CountedSink
from .cleanup import (
    CLEANUPS_AT_ONCE,
    CLEANUP_DEADLINE_NS,
    FAILED_ABORTS_KEPT,
    Cleanups,
    FailedAborts,
    Upload,
    jitter_permille,
)
from .cut_put import (
    LOOK_ABSENT,
    LOOK_FAILED,
    LOOK_LEFT,
    LOOK_NOTHING,
    LOOK_REMOVED,
    OBJECT_TYPE,
    TOKEN_META,
    Cut,
    CutPuts,
    CutRecord,
    Seen,
    judge,
    write_token,
)
from .fate import FATE_ANSWERED, FATE_CUT, FATE_STALLED, FATE_UNSENT, fate_of
from .health import Health

comptime PROBE_KEY = ".tierstore-probe"
"""The key a probe of an endpoint asks a HEAD of; any answer counts."""
comptime ENDPOINT_ATTEMPTS = 3
"""How many times a request is sent at most, to the endpoints in turn."""
comptime MIN_PART_BYTES = Int64(5 << 20)
"""The smallest part S3 takes, except the last: 5 MiB."""
comptime MAX_PART_BYTES = Int64(5 << 30)
"""The largest part S3 takes: 5 GiB, the limit of one PUT."""
comptime MAX_PARTS = Int64(10_000)
"""The most parts one object may have."""
comptime PART_BYTES = Int64(16 << 20)
"""The part size of any object that fits in `MAX_PARTS` of them."""
comptime SINGLE_PUT_MAX = MAX_PART_BYTES
"""The longest object written with one PUT."""
comptime CHUNK_BYTES = 1 << 20
"""The pieces a body is read and a read is given in."""
comptime CUT_PUT_LOOK_AFTER_NS = UInt64(1_000_000_000)
"""How long after a PUT that got no answer its key is looked at."""
comptime PROBE_HOLD_NS = UInt64(62_000_000_000)
"""How long an endpoint stays aside, at most, while its probe is due: a
request timeout (60 s) and the first time aside (2 s)."""

comptime _MIB = Int64(1 << 20)
comptime _TASK_LOOK = UInt8(0)
comptime _TASK_ABORT = UInt8(1)
comptime _TASK_PASS = UInt8(2)


def part_size_of(length: Int64, base: Int64) -> Optional[Int64]:
    """The part size of an object of `length` bytes on an upstream whose part
    size is `base` (kept between `MIN_PART_BYTES` and `MAX_PART_BYTES`): `base`,
    or for an object too large for `MAX_PARTS` parts of it, the least whole
    number of MiB that fits it in `MAX_PARTS` parts. None when even
    `MAX_PART_BYTES` parts do not."""
    # The least part that fits `length` in `MAX_PARTS` parts, without the
    # overflow of `length + MAX_PARTS - 1` near `Int64.MAX`.
    var per_part = (length - 1) // MAX_PARTS + 1
    var least = (per_part + _MIB - 1) // _MIB * _MIB
    var size = max(least, min(max(base, MIN_PART_BYTES), MAX_PART_BYTES))
    if size > MAX_PART_BYTES:
        return Optional[Int64]()
    return Optional[Int64](size)


@fieldwise_init
struct UpstreamTuning(Copyable, Movable):
    """The settings of an upstream. `UpstreamTuning(seed)` gives the
    defaults."""

    var endpoint_attempts: Int
    """How many times a request is sent at most; at least 1."""
    var single_put_max: Int64
    """The longest object written with one PUT; a longer one is a multipart
    upload. At most `SINGLE_PUT_MAX` (a larger value is taken as that)."""
    var part_bytes: Int64
    """The part size of a multipart upload, kept between `MIN_PART_BYTES` and
    `MAX_PART_BYTES`."""
    var chunk_bytes: Int
    """The pieces a body is read and a read is given in; at least 1."""
    var cut_put_look_after_ns: UInt64
    """How long after a PUT that got no answer its key is looked at."""
    var probe_hold_ns: UInt64
    """How long an endpoint stays aside, at most, while its probe is due."""
    var seed: UInt64
    """What the times aside, the waits between passes and the write tokens are
    drawn from: a number of the process, so that two upstreams differ."""

    def __init__(out self, seed: UInt64):
        self.endpoint_attempts = ENDPOINT_ATTEMPTS
        self.single_put_max = SINGLE_PUT_MAX
        self.part_bytes = PART_BYTES
        self.chunk_bytes = CHUNK_BYTES
        self.cut_put_look_after_ns = CUT_PUT_LOOK_AFTER_NS
        self.probe_hold_ns = PROBE_HOLD_NS
        self.seed = seed


@fieldwise_init
struct _Task(Copyable, Movable):
    var kind: UInt8
    var cut: Cut
    var upload: Upload
    var due_ns: UInt64


struct Upstream[S: RefinedStore, C: Clock](Movable):
    """The endpoints of one logical store, and the work after failed writes
    (module header)."""

    var _endpoints: Slab[Self.S]
    var _clock: Self.C
    var _tuning: UpstreamTuning
    var _health: Health
    var _probe_path: Path
    # The endpoints whose probe is due: at most one entry per endpoint.
    var _probes: List[Int]
    var _cuts: CutRecord
    var _cut_puts: CutPuts
    var _aborts: FailedAborts
    # The tasks queued; with `_running`, at most `CLEANUPS_AT_ONCE`.
    var _tasks: List[_Task]
    var _running: Int
    var _looks_skipped: UInt64
    var _writes: UInt64
    var _passes: UInt64

    def __init__(out self, var endpoints: Slab[Self.S], var clock: Self.C, tuning: UpstreamTuning) raises:
        """An upstream over `endpoints` (at least one), in their order, on
        `clock`. Refuses no endpoint, `endpoint_attempts` below 1 and
        `chunk_bytes` below 1."""
        if tuning.endpoint_attempts < 1:
            raise Error(String("UpstreamError: endpoint_attempts is ", tuning.endpoint_attempts, "; at least 1"))
        if tuning.chunk_bytes < 1:
            raise Error(String("UpstreamError: chunk_bytes is ", tuning.chunk_bytes, "; at least 1"))
        self._health = Health(len(endpoints), tuning.seed, tuning.probe_hold_ns)
        self._tuning = tuning.copy()
        self._tuning.single_put_max = min(max(tuning.single_put_max, Int64(0)), SINGLE_PUT_MAX)
        self._tuning.part_bytes = min(max(tuning.part_bytes, MIN_PART_BYTES), MAX_PART_BYTES)
        self._endpoints = endpoints^
        self._clock = clock^
        self._probe_path = Path.parse(PROBE_KEY)
        self._probes = List[Int](capacity=len(self._health))
        self._cuts = CutRecord()
        self._cut_puts = CutPuts()
        self._aborts = FailedAborts(FAILED_ABORTS_KEPT)
        self._tasks = List[_Task](capacity=CLEANUPS_AT_ONCE)
        self._running = 0
        self._looks_skipped = 0
        self._writes = 0
        self._passes = 0

    # ---- What the upstream says of itself ----

    def set_aside(self) -> List[Bool]:
        """For each endpoint, in the order given, whether it is set aside now.
        The last endpoint in turn is never set aside."""
        return self._health.aside()

    def cut_puts(self) -> CutPuts:
        """What the looks after single PUTs that got no answer did so far."""
        return self._cut_puts.copy()

    def cleanups(self) -> Cleanups:
        """What the work after failed writes did and holds so far."""
        return Cleanups(self._looks_skipped, UInt64(len(self._aborts)), self._aborts.dropped)

    def pending(self) -> Int:
        """The tasks queued and the probes due, which `run_pending` runs once
        they are due."""
        return len(self._tasks) + len(self._probes)

    # ---- Reads ----

    def head(mut self, path: Path) raises -> ObjectMeta:
        """The meta of the object `path`, from the next endpoint in turn;
        sent again on to the next after an endpoint that did not answer
        (module header). Raises the store's error."""
        var sends = 1
        while True:
            var index = self._pick()
            try:
                var meta = self._endpoints[index].head(path)
                self._answered(index)
                return meta^
            except e:
                if not self._again(index, String(e), sends, True, True):
                    raise e^
            sends += 1

    def get_stream[K: ChunkSink](
        mut self, path: Path, byte_range: Optional[GetRange], mut sink: K
    ) raises -> ObjectMeta:
        """The bytes `byte_range` selects of the object `path` (all for none),
        given to `sink` in pieces of `chunk_bytes`, and the meta of the object
        read; sent again as `head` is while the sink has had no byte."""
        var counted = _CountedSink(Pointer(to=sink))
        var sends = 1
        while True:
            var index = self._pick()
            try:
                var meta = self._endpoints[index].get_stream(path, byte_range, self._tuning.chunk_bytes, counted)
                self._answered(index)
                return meta^
            except e:
                if not self._again(index, String(e), sends, True, counted.given == 0):
                    raise e^
            sends += 1

    def delete_if_match(mut self, path: Path, etag: String) raises:
        """Deletes the object `path` if its entity tag is `etag`. Sent again
        only after a send that never reached the store."""
        var sends = 1
        while True:
            var index = self._pick()
            try:
                self._endpoints[index].delete_if_match(path, etag)
                self._answered(index)
                return
            except e:
                if not self._again(index, String(e), sends, False, True):
                    raise e^
            sends += 1

    def list_page(mut self, prefix: Path, start: Optional[ListCursor], max_keys: Int) raises -> ListPage:
        """One page of the keys under `prefix`, at most `max_keys`, after
        `start` (from the first for none); sent again as `head` is."""
        var sends = 1
        while True:
            var index = self._pick()
            try:
                var page = self._endpoints[index].list_page(prefix, start, max_keys)
                self._answered(index)
                return page^
            except e:
                if not self._again(index, String(e), sends, True, True):
                    raise e^
            sends += 1

    def delete(mut self, path: Path) raises:
        """Deletes the object `path`; a key with no object is no error. Sent
        again only after a send that never reached the store."""
        var sends = 1
        while True:
            var index = self._pick()
            try:
                self._endpoints[index].delete(path)
                self._answered(index)
                return
            except e:
                if not self._again(index, String(e), sends, False, True):
                    raise e^
            sends += 1

    def copy_object(mut self, source: Path, source_etag: String, dest: Path) raises -> ObjectMeta:
        """Copies the object `source` to `dest` in the store, on the
        condition that `source` has the entity tag `source_etag` when it is
        not empty, and gives the meta of the copy. Sent again only after a
        send that never reached the store."""
        var sends = 1
        while True:
            var index = self._pick()
            try:
                var meta = self._endpoints[index].copy_object(source, source_etag, dest)
                self._answered(index)
                return meta^
            except e:
                if not self._again(index, String(e), sends, False, True):
                    raise e^
            sends += 1

    # ---- Writes ----

    def write[B: ChunkSource](
        mut self, path: Path, length: Int64, precond: WritePrecondition, mut body: B
    ) raises -> ObjectMeta:
        """Writes the object `path` of `length` bytes read from `body`, under
        `precond`, and gives its meta: one PUT up to `single_put_max` bytes,
        a multipart upload past it (module header). A body that ends short of
        `length` or goes on past it raises, and the write keeps nothing of it.
        Raises `MALFORMED` for a negative length, `TOO_LARGE` for one no
        multipart upload holds, and the store's or the body's error."""
        if length < 0:
            raise StoreError.malformed(String("write of ", path.raw(), ": a length of ", length)).to_error()
        if length <= self._tuning.single_put_max:
            return self._put_single(path, length, precond, body)
        return self._put_multipart(path, length, precond, body)

    def _next_token(mut self) -> String:
        var token = write_token(self._tuning.seed, self._writes)
        self._writes += 1
        return token^

    def _put_single[B: ChunkSource](
        mut self, path: Path, length: Int64, precond: WritePrecondition, mut body: B
    ) raises -> ObjectMeta:
        var token = self._next_token()
        var opts = _token_options(token, Optional[ContentType](ContentType(OBJECT_TYPE)))
        if precond.is_create():
            self._repair_before_create(path)
        var window = _BodyWindow(Pointer(to=body), length, True)
        var sends = 1
        while True:
            var index = self._pick()
            try:
                var meta = self._endpoints[index].put_stream(path, precond, self._tuning.chunk_bytes, window, opts)
                self._answered(index)
                return meta^
            except e:
                var message = String(e)
                if not self._again(index, message, sends, False, window.taken == 0):
                    var fate = fate_of(message)
                    if fate == FATE_STALLED or fate == FATE_CUT:
                        self._look_after_cut(path, length, token)
                    raise e^
            sends += 1

    def _put_multipart[B: ChunkSource](
        mut self, path: Path, length: Int64, precond: WritePrecondition, mut body: B
    ) raises -> ObjectMeta:
        var part = part_size_of(length, self._tuning.part_bytes)
        if not part:
            raise StoreError.too_large(
                String("write of ", path.raw(), ": ", length, " bytes do not fit in ", MAX_PARTS, " parts")
            ).to_error()
        var part_bytes = part.value()
        var opts = _token_options(self._next_token())
        var upload = self.create_upload(path, opts)
        try:
            var parts = List[CompletedPart]()
            var number = 1
            var left = length
            while left > 0:
                var n = min(part_bytes, left)
                var window = _BodyWindow(Pointer(to=body), n, left == n)
                var etag = self._upload_part(path, upload, number, window)
                parts.append(CompletedPart(number, etag))
                left -= n
                number += 1
            var meta = self.complete_upload(path, upload, parts, precond)
            return meta^
        except e:
            self._hand_abort(path, upload.text)
            raise e^

    def create_upload(mut self, path: Path, opts: PutOptions) raises -> UploadId:
        """Begins a multipart upload of `path` with `opts` and gives its id.
        Sent again only after a send that never reached the store."""
        var sends = 1
        while True:
            var index = self._pick()
            try:
                var upload = self._endpoints[index].create_upload(path, opts)
                self._answered(index)
                return upload^
            except e:
                if not self._again(index, String(e), sends, False, True):
                    raise e^
            sends += 1

    def upload_part[B: ChunkSource](
        mut self, path: Path, upload: UploadId, number: Int, length: Int64, mut body: B
    ) raises -> String:
        """Sends part `number` of `upload`, the `length` bytes of `body`, and
        gives its entity tag. A body that ends short of `length` or goes on
        past it raises, and the part is not stored. Sent again only after a
        send that took no byte of the body and never reached the store.
        Raises `MALFORMED` for a negative length."""
        if length < 0:
            raise StoreError.malformed(String("part ", number, " of ", path.raw(), ": a length of ", length)).to_error()
        var window = _BodyWindow(Pointer(to=body), length, True)
        return self._upload_part(path, upload, number, window)

    def _upload_part[B: ChunkSource, o: MutOrigin](
        mut self, path: Path, upload: UploadId, number: Int, mut window: _BodyWindow[B, o]
    ) raises -> String:
        var sends = 1
        while True:
            var index = self._pick()
            try:
                var etag = self._endpoints[index].upload_part(path, upload, number, self._tuning.chunk_bytes, window)
                self._answered(index)
                return etag^
            except e:
                if not self._again(index, String(e), sends, False, window.taken == 0):
                    raise e^
            sends += 1

    def complete_upload(
        mut self, path: Path, upload: UploadId, parts: List[CompletedPart], precond: WritePrecondition
    ) raises -> ObjectMeta:
        """Joins `parts` of `upload` into the object `path`, under
        `precond`, and gives its meta. Sent again only after a send that
        never reached the store."""
        var sends = 1
        while True:
            var index = self._pick()
            try:
                var meta = self._endpoints[index].complete_upload(path, upload, parts, precond)
                self._answered(index)
                return meta^
            except e:
                if not self._again(index, String(e), sends, False, True):
                    raise e^
            sends += 1

    def abort_upload(mut self, path: Path, upload: UploadId) raises:
        """Aborts `upload` of `path`. Sent again only after a send that
        never reached the store; the store's error, an upload it does not
        hold among them, is raised."""
        var sends = 1
        while True:
            var index = self._pick()
            try:
                self._endpoints[index].abort_upload(path, upload)
                self._answered(index)
                return
            except e:
                if not self._again(index, String(e), sends, False, True):
                    raise e^
            sends += 1

    # ---- Failover ----

    def _pick(mut self) -> Int:
        """The endpoint for the next send; an endpoint whose time aside is up
        is noted for its probe."""
        var picked = self._health.pick(self._clock.now_ns())
        for i in range(len(picked.probes)):
            var noted = False
            for j in range(len(self._probes)):
                noted = noted or self._probes[j] == picked.probes[i]
            if not noted:
                self._probes.append(picked.probes[i])
        return picked.index

    def _answered(mut self, index: Int):
        """Endpoint `index` answered a request: it is in turn, and a pass over
        the failed aborts begins if one is due."""
        _ = self._health.answered(index)
        if not self._aborts.begin(self._clock.now_ns()):
            return
        if not self._place_free():
            self._aborts.passing = False
            return
        self._tasks.append(_Task(_TASK_PASS, self._no_cut(), self._no_upload(), UInt64(0)))

    def _again(mut self, index: Int, message: String, sends: Int, idempotent: Bool, untouched: Bool) -> Bool:
        """Whether a request whose send to endpoint `index` raised `message`
        is sent again; marks the endpoint as the failure says."""
        var fate = fate_of(message)
        if fate == FATE_ANSWERED:
            self._answered(index)
            return False
        if fate != FATE_UNSENT and fate != FATE_STALLED:
            return False
        var aside = self._health.failed(index, self._clock.now_ns()).aside()
        var again = untouched and (fate == FATE_UNSENT or (idempotent and aside))
        return again and sends < self._tuning.endpoint_attempts

    # ---- The work after failed writes ----

    def _place_free(self) -> Bool:
        return len(self._tasks) + self._running < CLEANUPS_AT_ONCE

    def _look_after_cut(mut self, path: Path, length: Int64, token: String):
        """The PUT of `length` bytes to `path` that carried `token` got no
        answer: keep its record, and queue the look at its key, or count it
        skipped when every place is taken."""
        var cut = Cut(path, length, token)
        self._cuts.remember(cut.copy())
        if not self._place_free():
            self._looks_skipped += 1
            return
        var due = self._clock.now_ns() + self._tuning.cut_put_look_after_ns
        self._tasks.append(_Task(_TASK_LOOK, cut^, self._no_upload(), due))

    def _hand_abort(mut self, path: Path, id: String):
        """Queue the abort of upload `id` of `path`, or keep it on the list of
        failed aborts when every place is taken."""
        var upload = Upload(path, id, UInt32(0))
        if not self._place_free():
            self._aborts.keep(upload^)
            return
        self._tasks.append(_Task(_TASK_ABORT, self._no_cut(), upload^, UInt64(0)))

    def _no_cut(self) -> Cut:
        """The cut of a task that is no look."""
        return Cut(self._probe_path, Int64(0), String())

    def _no_upload(self) -> Upload:
        """The upload of a task that is no abort."""
        return Upload(self._probe_path, String(), UInt32(0))

    def run_pending(mut self) -> Int:
        """Runs the probes due and the tasks due (every abort and pass, and
        each look whose wait is over), and gives how many ran. A task one of
        them queues waits for the next call."""
        var ran = 0
        var probes = self._probes.copy()
        self._probes = List[Int](capacity=len(self._health))
        for i in range(len(probes)):
            self._probe(probes[i])
            ran += 1
        var now = self._clock.now_ns()
        var due = List[_Task]()
        var waiting = List[_Task](capacity=CLEANUPS_AT_ONCE)
        for i in range(len(self._tasks)):
            if self._tasks[i].kind != _TASK_LOOK or self._tasks[i].due_ns <= now:
                due.append(self._tasks[i].copy())
            else:
                waiting.append(self._tasks[i].copy())
        self._tasks = waiting^
        self._running = len(due)
        for i in range(len(due)):
            if due[i].kind == _TASK_LOOK:
                self._look_task(due[i].cut)
            elif due[i].kind == _TASK_ABORT:
                var upload = due[i].upload.copy()
                if not self._abort_once(upload):
                    self._aborts.keep(upload^)
            else:
                self._pass_task()
            self._running -= 1
            ran += 1
        return ran

    def _probe(mut self, index: Int):
        """One HEAD of `PROBE_KEY` on endpoint `index`: an answer of any status
        puts it back in turn, none sets it aside for longer."""
        var answered = True
        try:
            _ = self._endpoints[index].head(self._probe_path)
        except e:
            answered = fate_of(String(e)) == FATE_ANSWERED
        if answered:
            _ = self._health.answered(index)
        else:
            _ = self._health.probe_failed(index, self._clock.now_ns())

    def _look_task(mut self, cut: Cut):
        """The look after a cut PUT, ended as a failure at its deadline, and
        counted. A look that settled the key drops the record of the PUT; one
        that found no object, or failed, keeps it."""
        var until = self._clock.now_ns() + CLEANUP_DEADLINE_NS
        var outcome = self._look(cut, until)
        if outcome != LOOK_ABSENT and outcome != LOOK_FAILED:
            self._cuts.forget(cut)
        self._count(outcome)

    def _look(mut self, cut: Cut, until: UInt64) -> UInt8:
        var seen = Optional[Seen]()
        try:
            seen = self._head_written(cut.key)
        except:
            return LOOK_FAILED
        var look = judge(seen, cut.length, cut.token)
        if not look.remove:
            return look.outcome
        if self._clock.now_ns() >= until:
            return LOOK_FAILED
        return self._delete_on(cut.key, look.remove.value())

    def _repair_before_create(mut self, path: Path):
        """The repair before a create-only single PUT of `path`: if the
        upstream has a record of PUTs to the key that got no answer, one HEAD
        of the key, and the DELETE on its entity tag of the object of the
        wrong length one of them left. Nothing it finds stops the PUT. The
        records of a key it could not look at, or whose object it could not
        delete, are kept for the next create-only PUT."""
        var cuts = self._cuts.take(path)
        if len(cuts) == 0:
            return
        var seen = Optional[Seen]()
        try:
            seen = self._head_written(path)
        except:
            self._count(LOOK_FAILED)
            self._cuts.restore(cuts^)
            return
        for i in range(len(cuts)):
            var look = judge(seen, cuts[i].length, cuts[i].token)
            if look.remove:
                var outcome = self._delete_on(path, look.remove.value())
                self._count(outcome)
                if outcome == LOOK_FAILED:
                    self._cuts.restore(cuts^)
                return

    def _head_written(mut self, path: Path) raises -> Optional[Seen]:
        """One HEAD of `path` (with failover): none for no object."""
        try:
            var meta = self.head(path)
            var size = Optional[Int64]()
            if meta.size >= 0:
                size = Optional[Int64](meta.size)
            var etag = Optional[String]()
            if meta.etag.byte_length() > 0:
                etag = Optional[String](meta.etag)
            return Optional[Seen](Seen(size, etag, meta.user_metadata.get(TOKEN_META)))
        except e:
            if StoreError.kind_of(String(e)) == STORE_ERR_NOT_FOUND:
                return Optional[Seen]()
            raise e^

    def _delete_on(mut self, path: Path, etag: String) -> UInt8:
        """The DELETE of the PUT's own object on `etag`: gone (not found) or
        written over (precondition) since the HEAD is no removal and no
        failure either."""
        try:
            self.delete_if_match(path, etag)
            return LOOK_REMOVED
        except e:
            var kind = StoreError.kind_of(String(e))
            if kind == STORE_ERR_NOT_FOUND or kind == STORE_ERR_PRECONDITION:
                return LOOK_NOTHING
            return LOOK_FAILED

    def _count(mut self, outcome: UInt8):
        if outcome == LOOK_REMOVED:
            self._cut_puts.removed += 1
        elif outcome == LOOK_LEFT:
            self._cut_puts.left += 1
        elif outcome == LOOK_FAILED:
            self._cut_puts.failed += 1

    def _abort_once(mut self, mut upload: Upload) -> Bool:
        """Sends the abort of `upload` once, its try counted: whether it is
        done (aborted, or gone already)."""
        upload.tries += 1
        try:
            self.abort_upload(upload.key, UploadId(upload.id))
            return True
        except e:
            return StoreError.kind_of(String(e)) == STORE_ERR_NOT_FOUND

    def _pass_task(mut self):
        """A pass over the failed aborts: oldest first, stopping at the first
        that fails or at the pass's deadline (that upload back on the list)."""
        var until = self._clock.now_ns() + CLEANUP_DEADLINE_NS
        var failed = Optional[Upload]()
        while len(self._aborts.list) > 0:
            var upload = self._aborts.list.pop(0)
            if self._clock.now_ns() >= until:
                failed = Optional[Upload](upload^)
                break
            if not self._abort_once(upload):
                failed = Optional[Upload](upload^)
                break
        self._passes += 1
        var jitter = jitter_permille(self._tuning.seed, self._passes)
        self._aborts.end(self._clock.now_ns(), failed^, jitter)


def _token_options(token: String, var content_type: Optional[ContentType] = None) raises -> PutOptions:
    """The options of a write that names itself by `token`, naming
    `content_type` when it is set."""
    var meta = UserMetadata()
    meta.set(TOKEN_META, token)
    return PutOptions(user_metadata=meta^, content_type=content_type^)
