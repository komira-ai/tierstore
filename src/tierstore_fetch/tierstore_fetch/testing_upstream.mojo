# =============================================================================
# testing_upstream.mojo: the upstream of the engine's tests, scripted one part
# at a time.
#
# A port of `TestUpstream` of crates/tierstore-fetch/tests/support/mod.rs. The
# engine asks its caller to LOCATE and GET (action.mojo); the rig
# (testing_rig.mojo) answers from this upstream:
#
# - Objects are added with their location (`add`), whose bytes are those of
#   the pack id's ETag generation, or of the location's; every copy holds the
#   location's generation unless a test says a device holds another (`hold`). `remove` takes the object away: later parts get a
#   404 and LOCATE a definitive miss.
# - LOCATE answers the next scripted answer of the key (`script_locate`,
#   `script_locate_error`), else found with the object's location, else a
#   definitive miss. Every LOCATE is logged with its class.
# - A part first takes the next send steps scripted for its device
#   (`script_sends`: waiting, out, or held until a `TestGate` permit), then its
#   device's next script (`script`), else `Script.serve()`. Its request is
#   logged when it is answered, after its steps, as the Rust upstream logs it.
#   A part of an object that is gone fails with not-found before its script;
#   a `fail` script fails next; a script that needs the bytes fails with a
#   precondition failure when the device holds another generation than the
#   request's, and with a transport error when the range is outside the
#   object.
# - A part's answer is a `Part`: its failure, or its headers (generation and
#   signals) and the chunks of its body, whether a transport error follows
#   them, whether it ends, and the gate its body waits on.
# - Reports (`x-ts-report`) are logged.
#
# Everything is a handle: the test keeps a copy while the rig answers from
# another.
# =============================================================================

from std.memory import ArcPointer

from .ids import ByteRange, Class, Generation
from .testing_budget import Pack
from .upstream import DeviceRef, DriveSignals, GetRequest, Located, Location, Source, UpstreamError


# ---- Gates ----


struct TestGate(Copyable, Movable):
    """A count of permits a test adds and a held step or body takes, one
    each. Copies share the count."""

    var _permits: ArcPointer[Int]

    def __init__(out self):
        """A gate with no permits."""
        self._permits = ArcPointer[Int](0)

    def add(self, n: Int):
        """`n` more permits."""
        self._permits[] += n

    def permits(self) -> Int:
        """The permits not yet taken."""
        return self._permits[]

    def take(self) -> Bool:
        """Takes a permit if there is one; whether it did."""
        if self._permits[] == 0:
            return False
        self._permits[] -= 1
        return True

    def same(self, other: TestGate) -> Bool:
        """Whether both are the one gate."""
        return self._permits == other._permits


# ---- Scripts ----

comptime SCRIPT_SERVE = UInt8(0)
"""The bytes, in chunks of at most `chunk` bytes (0: one chunk)."""
comptime SCRIPT_NO_ANSWER = UInt8(1)
"""The headers never come."""
comptime SCRIPT_HANG = UInt8(2)
"""The headers come, and the body never yields a byte."""
comptime SCRIPT_STALL_AFTER = UInt8(3)
"""The first `after` bytes, then nothing more."""
comptime SCRIPT_FAIL = UInt8(4)
"""The request fails with `error`."""
comptime SCRIPT_TRUNCATE = UInt8(5)
"""The first `after` bytes, then a transport error."""
comptime SCRIPT_CORRUPT = UInt8(6)
"""The bytes with the byte at object offset `offset` flipped, in one
chunk."""
comptime SCRIPT_GATED = UInt8(7)
"""The bytes in one chunk, once a permit of `gate` is taken."""
comptime SCRIPT_LONG_BODY = UInt8(8)
"""The bytes and one zero byte more, in one chunk."""
comptime SCRIPT_SHORT_BODY = UInt8(9)
"""The bytes but the last, in one chunk, then the end of the body."""
comptime SCRIPT_OTHER_ETAG = UInt8(10)
"""The bytes in one chunk, under the headers of generation `generation`."""


struct Script(Copyable, Movable):
    """What a device does with one part (the `SCRIPT_*` kinds)."""

    var kind: UInt8
    var chunk: Int
    var signals: DriveSignals
    var after: Int
    var error: Optional[UpstreamError]
    var offset: UInt64
    var gate: Optional[TestGate]
    var generation: Generation

    def __init__(out self, kind: UInt8):
        self.kind = kind
        self.chunk = 0
        self.signals = DriveSignals.none()
        self.after = 0
        self.error = None
        self.offset = 0
        self.gate = None
        self.generation = Generation(0, 0)

    @staticmethod
    def serve(chunk: Int = 0, signals: DriveSignals = DriveSignals.none()) -> Script:
        """The bytes in chunks of at most `chunk` (0: one chunk), with
        `signals`."""
        var s = Script(SCRIPT_SERVE)
        s.chunk = chunk
        s.signals = signals
        return s^

    @staticmethod
    def no_answer() -> Script:
        """The headers never come (the request is still queued at the
        drive)."""
        return Script(SCRIPT_NO_ANSWER)

    @staticmethod
    def hang(signals: DriveSignals = DriveSignals.none()) -> Script:
        """The headers come with `signals`; the body never yields."""
        var s = Script(SCRIPT_HANG)
        s.signals = signals
        return s^

    @staticmethod
    def stall_after(after: Int) -> Script:
        """The first `after` bytes, then the body never yields again."""
        var s = Script(SCRIPT_STALL_AFTER)
        s.after = after
        return s^

    @staticmethod
    def fail(var error: UpstreamError) -> Script:
        """The request fails with `error`."""
        var s = Script(SCRIPT_FAIL)
        s.error = error^
        return s^

    @staticmethod
    def truncate(after: Int) -> Script:
        """The first `after` bytes, then a transport error."""
        var s = Script(SCRIPT_TRUNCATE)
        s.after = after
        return s^

    @staticmethod
    def corrupt(offset: UInt64) -> Script:
        """The bytes with the byte at object offset `offset` flipped."""
        var s = Script(SCRIPT_CORRUPT)
        s.offset = offset
        return s^

    @staticmethod
    def gated(gate: TestGate) -> Script:
        """The bytes, once the test adds a permit to `gate` (one per
        part)."""
        var s = Script(SCRIPT_GATED)
        s.gate = gate.copy()
        return s^

    @staticmethod
    def long_body() -> Script:
        """A body one byte longer than the part."""
        return Script(SCRIPT_LONG_BODY)

    @staticmethod
    def short_body() -> Script:
        """A body that ends one byte short of the part."""
        return Script(SCRIPT_SHORT_BODY)

    @staticmethod
    def other_etag(generation: Generation) -> Script:
        """The right bytes and status under the ETag of `generation`."""
        var s = Script(SCRIPT_OTHER_ETAG)
        s.generation = generation
        return s^


comptime SEND_WAITING = UInt8(0)
"""The request waits in this process (`get_waiting`)."""
comptime SEND_OUT = UInt8(1)
"""The request leaves now (`get_out`)."""
comptime SEND_HOLD = UInt8(2)
"""The upstream holds the request until a permit of the step's gate."""


@fieldwise_init
struct SendStep(Copyable, Movable):
    """What the upstream says of a part before its script (the `SEND_*`
    kinds)."""

    var kind: UInt8
    var gate: Optional[TestGate]

    @staticmethod
    def waiting() -> SendStep:
        """The request waits in this process."""
        return SendStep(SEND_WAITING, Optional[TestGate]())

    @staticmethod
    def out() -> SendStep:
        """The request leaves now."""
        return SendStep(SEND_OUT, Optional[TestGate]())

    @staticmethod
    def hold(gate: TestGate) -> SendStep:
        """The request is held until a permit of `gate`; counted in
        `holds()` when it begins."""
        return SendStep(SEND_HOLD, Optional[TestGate](gate.copy()))


# ---- A part's answer ----


struct Part(Copyable, Movable):
    """How a part is answered (module header): `failure` set, or no answer
    (`answers` false), or headers with `generation` and `signals` and the
    body `chunks`, after which `end_error` comes if set, else the body ends
    if `ends`, else nothing more comes. A body with a `gate` yields its
    first chunk only once a permit of it is taken."""

    var failure: Optional[UpstreamError]
    var answers: Bool
    var generation: Generation
    var signals: DriveSignals
    var chunks: List[List[UInt8]]
    var end_error: Optional[UpstreamError]
    var ends: Bool
    var gate: Optional[TestGate]

    def __init__(out self, generation: Generation):
        self.failure = None
        self.answers = True
        self.generation = generation
        self.signals = DriveSignals.none()
        self.chunks = List[List[UInt8]]()
        self.end_error = None
        self.ends = True
        self.gate = None

    @staticmethod
    def failed(var error: UpstreamError) -> Part:
        """A part that fails before its headers."""
        var p = Part(Generation(0, 0))
        p.failure = error^
        p.ends = False
        return p^

    @staticmethod
    def silent() -> Part:
        """A part whose headers never come."""
        var p = Part(Generation(0, 0))
        p.answers = False
        p.ends = False
        return p^


@fieldwise_init
struct Reported(Copyable, Movable):
    """A report the engine sent."""

    var key: String
    var source: Source
    var range: ByteRange
    var report: UInt8


@fieldwise_init
struct LocatedAs(Copyable, Equatable, Movable, Writable):
    """A LOCATE: its key and its class."""

    var key: String
    var class_: Class

    def __eq__(self, other: LocatedAs) -> Bool:
        return self.key == other.key and self.class_ == other.class_

    def __ne__(self, other: LocatedAs) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write("(", self.key, ", ", self.class_, ")")


@fieldwise_init
struct LocateAnswer(Copyable, Movable):
    """What a LOCATE answers: `located`, or `error` when it is set."""

    var located: Optional[Located]
    var error: Optional[UpstreamError]


# ---- The state ----


@fieldwise_init
struct _Held(Copyable, Movable):
    var device: DeviceRef
    var generation: Generation


@fieldwise_init
struct _Object(Copyable, Movable):
    var key: String
    var location: Location
    var generations: List[Generation]
    var bytes: List[List[UInt8]]
    var held: List[_Held]

    def generation_of(self, device: DeviceRef) -> Generation:
        for i in range(len(self.held)):
            if self.held[i].device == device:
                return self.held[i].generation
        return self.location.generation

    def bytes_of(self, g: Generation) -> Optional[List[UInt8]]:
        for i in range(len(self.generations)):
            if self.generations[i] == g:
                return self.bytes[i].copy()
        return None

    def keep(mut self, g: Generation, var bytes: List[UInt8]):
        for i in range(len(self.generations)):
            if self.generations[i] == g:
                self.bytes[i] = bytes^
                return
        self.generations.append(g)
        self.bytes.append(bytes^)


@fieldwise_init
struct _Queue[T: Copyable & Deinitable](Copyable, Movable):
    var device: DeviceRef
    var items: List[Self.T]


@fieldwise_init
struct _KeyAnswers(Copyable, Movable):
    var key: String
    var answers: List[LocateAnswer]


struct _UpState(Movable):
    var objects: List[_Object]
    var located: List[_KeyAnswers]
    var scripts: List[_Queue[Script]]
    var sends: List[_Queue[List[SendStep]]]
    var holds: Int
    var gets: List[GetRequest]
    var locates: List[String]
    var located_as: List[LocatedAs]
    var reports: List[Reported]

    def __init__(out self):
        self.objects = List[_Object]()
        self.located = List[_KeyAnswers]()
        self.scripts = List[_Queue[Script]]()
        self.sends = List[_Queue[List[SendStep]]]()
        self.holds = 0
        self.gets = List[GetRequest]()
        self.locates = List[String]()
        self.located_as = List[LocatedAs]()
        self.reports = List[Reported]()

    def find(self, key: String) -> Int:
        for i in range(len(self.objects)):
            if self.objects[i].key == key:
                return i
        return -1


def _transport(req: GetRequest, reason: String) -> UpstreamError:
    return UpstreamError.transport(req.key, req.source.device, reason)


struct TestUpstream(Copyable, Movable):
    """An upstream whose devices are scripted one part at a time; a device
    with no script serves (module header). Copies share the upstream."""

    var _s: ArcPointer[_UpState]

    def __init__(out self):
        self._s = ArcPointer[_UpState](_UpState())

    # ---- What a test sets ----

    def add(self, pack: Pack, var location: Location) raises:
        """Adds `pack` with `location`, unchanged; the pack's bytes are those
        of the pack id's ETag generation, or of the location's. A copy holds
        the location's generation unless `hold` says otherwise."""
        var g = location.generation
        if pack.spec.id.root.is_etag():
            g = Generation.from_bytes(pack.spec.id.root.bytes())
        var generations = List[Generation]()
        generations.append(g)
        var bytes = List[List[UInt8]]()
        bytes.append(pack.bytes())
        var o = _Object(pack.key(), location^, generations^, bytes^, List[_Held]())
        var at = self._s[].find(pack.key())
        if at >= 0:
            self._s[].objects[at] = o^
        else:
            self._s[].objects.append(o^)

    def set_location(self, key: String, var location: Location) raises:
        """The object of `key` is now at `location` (its bytes kept)."""
        var at = self._s[].find(key)
        if at < 0:
            raise Error(String("FetchError: no object `", key, "` was added"))
        self._s[].objects[at].location = location^

    def hold(self, key: String, device: DeviceRef, g: Generation, var bytes: List[UInt8]) raises:
        """`device` holds generation `g` of the object, whose bytes are
        `bytes`."""
        var at = self._s[].find(key)
        if at < 0:
            raise Error(String("FetchError: no object `", key, "` was added"))
        self._s[].objects[at].keep(g, bytes^)
        ref held = self._s[].objects[at].held
        for i in range(len(held)):
            if held[i].device == device:
                held[i].generation = g
                return
        held.append(_Held(device, g))

    def remove(self, key: String):
        """Removes the object: every later part answers 404 and LOCATE a
        definitive miss."""
        var at = self._s[].find(key)
        if at >= 0:
            _ = self._s[].objects.pop(at)

    def script(self, device: DeviceRef, var script: Script):
        """The next part on `device` without a script of its own does
        `script`."""
        ref queues = self._s[].scripts
        for i in range(len(queues)):
            if queues[i].device == device:
                queues[i].items.append(script^)
                return
        var items = List[Script]()
        items.append(script^)
        queues.append(_Queue[Script](device, items^))

    def script_sends(self, device: DeviceRef, var steps: List[SendStep]):
        """The next part sent to `device` takes `steps` first, then its
        script."""
        ref queues = self._s[].sends
        for i in range(len(queues)):
            if queues[i].device == device:
                queues[i].items.append(steps^)
                return
        var items = List[List[SendStep]]()
        items.append(steps^)
        queues.append(_Queue[List[SendStep]](device, items^))

    def script_locate(self, key: String, var located: Located):
        """The next LOCATE of `key` answers `located`."""
        self._push_locate(key, LocateAnswer(Optional[Located](located^), Optional[UpstreamError]()))

    def script_locate_error(self, key: String, var error: UpstreamError):
        """The next LOCATE of `key` fails with `error`."""
        self._push_locate(key, LocateAnswer(Optional[Located](), Optional[UpstreamError](error^)))

    def _push_locate(self, key: String, var answer: LocateAnswer):
        ref located = self._s[].located
        for i in range(len(located)):
            if located[i].key == key:
                located[i].answers.append(answer^)
                return
        var answers = List[LocateAnswer]()
        answers.append(answer^)
        located.append(_KeyAnswers(key, answers^))

    # ---- What a test reads ----

    def holds(self) -> Int:
        """The holds of `SendStep.hold` begun so far."""
        return self._s[].holds

    def gets(self) -> List[GetRequest]:
        """Every part answered so far, in order."""
        return self._s[].gets.copy()

    def locates(self) -> List[String]:
        """Every key located so far, in order."""
        return self._s[].locates.copy()

    def locate_classes(self) -> List[LocatedAs]:
        """Every key located so far with its class, in order."""
        return self._s[].located_as.copy()

    def reports(self) -> List[Reported]:
        """Every report so far, in order."""
        return self._s[].reports.copy()

    # ---- The rig's side ----

    def locate_as(self, key: String, class_: Class) -> LocateAnswer:
        """Answers a LOCATE of `key` asked as of `class_`, and logs it."""
        self._s[].located_as.append(LocatedAs(key, class_))
        self._s[].locates.append(key)
        ref located = self._s[].located
        for i in range(len(located)):
            if located[i].key == key and len(located[i].answers) > 0:
                return located[i].answers.pop(0)
        var at = self._s[].find(key)
        if at >= 0:
            return LocateAnswer(Optional[Located](Located.found(self._s[].objects[at].location.copy())), None)
        return LocateAnswer(Optional[Located](Located.definitive_miss()), None)

    def sends_of(self, device: DeviceRef) -> List[SendStep]:
        """The send steps of the next part sent to `device` (none scripted:
        no steps)."""
        ref queues = self._s[].sends
        for i in range(len(queues)):
            if queues[i].device == device and len(queues[i].items) > 0:
                return queues[i].items.pop(0)
        return List[SendStep]()

    def begin_hold(self):
        """Counts a hold that begins."""
        self._s[].holds += 1

    def answer(self, req: GetRequest) -> Part:
        """Logs `req` and answers it (module header)."""
        self._s[].gets.append(req.copy())
        var script = Script.serve()
        ref queues = self._s[].scripts
        for i in range(len(queues)):
            if queues[i].device == req.source.device and len(queues[i].items) > 0:
                script = queues[i].items.pop(0)
                break
        var at = self._s[].find(req.key)
        if at < 0:
            return Part.failed(UpstreamError.not_found(req.key, req.source.device))
        var g = self._s[].objects[at].generation_of(req.source.device)
        if script.kind == SCRIPT_FAIL:
            return Part.failed(script.error.value().copy())
        if script.kind == SCRIPT_NO_ANSWER:
            return Part.silent()
        if req.generation != g:
            return Part.failed(UpstreamError.precondition_failed(req.key, req.source.device, Optional[Generation](g)))
        var all = self._s[].objects[at].bytes_of(g).value().copy()
        var end = req.range.end()
        if not end or end.value() > UInt64(len(all)):
            return Part.failed(_transport(req, "range outside the object"))
        var bytes = List[UInt8](capacity=Int(req.range.len))
        for i in range(Int(req.range.offset), Int(end.value())):
            bytes.append(all[i])
        var part = Part(g)
        if script.kind == SCRIPT_SERVE:
            part.signals = script.signals
            var size = len(bytes) if script.chunk == 0 else script.chunk
            var i = 0
            while i < len(bytes):
                var j = min(i + size, len(bytes))
                part.chunks.append(_slice(bytes, i, j))
                i = j
        elif script.kind == SCRIPT_HANG:
            part.signals = script.signals
            part.ends = False
        elif script.kind == SCRIPT_STALL_AFTER:
            part.chunks.append(_slice(bytes, 0, min(script.after, len(bytes))))
            part.ends = False
        elif script.kind == SCRIPT_TRUNCATE:
            part.chunks.append(_slice(bytes, 0, min(script.after, len(bytes))))
            part.end_error = _transport(req, "stream ended early")
            part.ends = False
        elif script.kind == SCRIPT_LONG_BODY:
            bytes.append(0)
            part.chunks.append(bytes^)
        elif script.kind == SCRIPT_SHORT_BODY:
            _ = bytes.pop()
            part.chunks.append(bytes^)
        elif script.kind == SCRIPT_OTHER_ETAG:
            part.generation = script.generation
            part.chunks.append(bytes^)
        elif script.kind == SCRIPT_CORRUPT:
            var at_byte = Int(script.offset - req.range.offset)
            bytes[at_byte] = bytes[at_byte] ^ 0xFF
            part.chunks.append(bytes^)
        else:
            part.gate = script.gate.copy()
            part.chunks.append(bytes^)
        return part^

    def report(self, key: String, source: Source, range: ByteRange, report: UInt8):
        """Logs a report."""
        self._s[].reports.append(Reported(key, source.copy(), range, report))


def _slice(bytes: List[UInt8], start: Int, end: Int) -> List[UInt8]:
    var out = List[UInt8](capacity=end - start)
    for i in range(start, end):
        out.append(bytes[i])
    return out^
