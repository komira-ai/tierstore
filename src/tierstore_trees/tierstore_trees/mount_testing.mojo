# =============================================================================
# mount_testing.mojo: what the tests of `tierstore mount` and `tierstore
# unmount` run on (the Rust release's crates/tierstore/src/server/verbs/
# mount_tests.rs and mount_scripted_tests.rs: `Fake`, `Steps`, `Served`,
# `Script`).
#
#   - `Fake` is a `Mounter` that keeps its binds in a table, and the calls
#     that changed them (`Bind <from> <at>`, `Unmount <at>`). It can refuse
#     every bind or every unmount with an error text, have every bind gone at
#     its n-th look at the mount table (an unmount from another shell), and
#     have the table unreadable at the n-th look. Its copies share the table.
#   - `ProviderCalls` is the real mount provider (provider.mojo, through
#     `ProviderFront`) as a `MountCalls`: each call is encoded with
#     provider_wire's messages, dispatched into `dispatch_grpc` in process,
#     and its answer and gRPC status decoded, so the answers the verb sees
#     are the real provider's, as the Rust tests see them over a socket.
#   - `ScriptedCalls` is a `MountCalls` whose answers a test scripts, call by
#     call (a call with none left is taken: `Prepare` and `Release` succeed,
#     `Mount` answers `SCRIPTED_DIR`), and which keeps the calls it was asked.
#   - `Steps` is `Waits` that never sleeps: it counts the looks at the path
#     (`WATCH_MS` waits) and the waits before the service is asked again
#     (`AGAIN_MS`) apart, runs what a test registered at the n-th one (a stop,
#     a release behind the mount's back, an unmount from another shell, an
#     observation of the link or of the service) and, once a stop was given,
#     answers every wait with it. A wait past `WAITS_MOST` of either kind
#     gives the stop and sets `exceeded`, so a mount its test never ends
#     fails the test instead of waiting at once, forever. Nothing here
#     reads a clock.
#   - `Served` is the real provider over a store with one tree, and an empty
#     directory to mount at; `mounting` runs a mount on the seams and says
#     what it gave (`Said`).
#
# Nothing but the tests and the README examples calls it.
# =============================================================================

from std.collections import Optional
from std.memory import ArcPointer
from std.os import makedirs

from connect import grpc_decode_unary, grpc_encode_unary
from http_core.transport.grpc_metadata import GrpcMetadata
from libc.path_calls import readlink
from tierstore_cache import TreeStore as NodeTrees, TreesConfig
from tierstore_cache.tree_store_testing import AllHeld

from .folder_tree import tree_from_folder
from .memory_store import MemoryStore
from .mount_node import MountNode, absolute, source_of
from .mount_service import CODE_UNAVAILABLE, Fault, MountCalls
from .mount_system import Mounter, Way
from .mount_verb import mount
from .mount_waits import AGAIN_MS, Waits
from .provider import MountProvider, ProviderSettings
from .provider_front import ProviderFront
from .provider_names import SourceId
from .provider_testing import MOUNT as PROVIDER_MOUNT, START_MS, make_folder
from .provider_wire import (
    MODE_READ_ONLY,
    MountResponse,
    PrepareRequest,
    Source,
    SourceRequest,
    method_path,
)
from .seams import LinesSpeaker, VirtualTicks
from .testing import scratch

comptime SCRIPTED_DIR = "/scripted/tree"
"""The directory a scripted `Mount` answers when its script has no answer."""

comptime WAITS_MOST = 10_000
"""The most waits of each kind a `Steps` takes."""

comptime GRPC = "application/grpc"


# ---- the fake mounter -------------------------------------------------------


@fieldwise_init
struct _Bound(Copyable, Movable):
    var at: String
    var from_dir: String


struct _Mounts(Movable):
    """What the fake mounter holds."""

    var bound: List[_Bound]
    var calls: List[String]
    var refuse_bind: Optional[String]
    var refuse_unmount: Optional[String]
    var looks: Int
    var gone_at: Int
    var unreadable_at: Int

    def __init__(out self):
        self.bound = List[_Bound]()
        self.calls = List[String]()
        self.refuse_bind = None
        self.refuse_unmount = None
        self.looks = 0
        self.gone_at = 0
        self.unreadable_at = 0

    def find(self, at: String) -> Int:
        for i in range(len(self.bound)):
            if self.bound[i].at == at:
                return i
        return -1


struct Fake(Mounter):
    """A mounter that keeps its binds in a table; its copies share it."""

    var _mounts: ArcPointer[_Mounts]

    def __init__(out self):
        self._mounts = ArcPointer(_Mounts())

    def __init__(out self, *, copy: Self):
        self._mounts = copy._mounts.copy()

    @staticmethod
    def refusing(error: String) -> Fake:
        """A mounter that refuses every bind with `error`."""
        var fake = Fake()
        fake._mounts[].refuse_bind = error
        return fake^

    @staticmethod
    def refusing_unmount(error: String) -> Fake:
        """A mounter that refuses every unmount with `error`."""
        var fake = Fake()
        fake._mounts[].refuse_unmount = error
        return fake^

    @staticmethod
    def gone_at(look: Int) -> Fake:
        """A mounter whose binds are all gone at its `look`-th look at the
        mount table (counted from 1)."""
        var fake = Fake()
        fake._mounts[].gone_at = look
        return fake^

    @staticmethod
    def unreadable_at(look: Int) -> Fake:
        """A mounter whose mount table cannot be read at its `look`-th look
        (`Input/output error (os error 5)`)."""
        var fake = Fake()
        fake._mounts[].unreadable_at = look
        return fake^

    def calls(self) -> List[String]:
        """The calls that changed the table, `Bind <from> <at>` and
        `Unmount <at>`."""
        return self._mounts[].calls.copy()

    def looks(self) -> Int:
        """How many looks at the mount table were taken."""
        return self._mounts[].looks

    def mounted_before(mut self, from_dir: String, at: String):
        """Mounts `from_dir` at `at`, as a mount made before the test's."""
        ref mounts = self._mounts[]
        var at_index = mounts.find(at)
        if at_index >= 0:
            mounts.bound[at_index].from_dir = from_dir
        else:
            mounts.bound.append(_Bound(at, from_dir))

    def way(self) -> Way:
        return Way.BIND

    def bind(mut self, from_dir: String, at: String) raises:
        ref mounts = self._mounts[]
        if mounts.refuse_bind:
            raise Error(mounts.refuse_bind.value())
        var at_index = mounts.find(at)
        if at_index >= 0:
            mounts.bound[at_index].from_dir = from_dir
        else:
            mounts.bound.append(_Bound(at, from_dir))
        mounts.calls.append(String("Bind ", from_dir, " ", at))

    def unmount(mut self, at: String) raises:
        ref mounts = self._mounts[]
        if mounts.refuse_unmount:
            raise Error(mounts.refuse_unmount.value())
        var at_index = mounts.find(at)
        if at_index < 0:
            # EINVAL, as umount(2) answers a path that is not a mount point.
            raise Error("Invalid argument (os error 22)")
        _ = mounts.bound.pop(at_index)
        mounts.calls.append(String("Unmount ", at))

    def mounted(mut self, at: String) raises -> Bool:
        ref mounts = self._mounts[]
        mounts.looks += 1
        if mounts.gone_at == mounts.looks:
            mounts.bound = List[_Bound]()
        if mounts.unreadable_at == mounts.looks:
            raise Error("Input/output error (os error 5)")
        return mounts.find(at) >= 0


# ---- the real provider as the service ---------------------------------------


struct ProviderCalls(MountCalls):
    """The real mount provider, called in process through its gRPC front."""

    var _front: ArcPointer[ProviderFront[MemoryStore, VirtualTicks]]
    var _socket: String
    var _log: ArcPointer[List[String]]

    def __init__(out self, var provider: MountProvider[MemoryStore, VirtualTicks], socket: String):
        self._front = ArcPointer(ProviderFront[MemoryStore, VirtualTicks](provider^))
        self._socket = socket
        self._log = ArcPointer(List[String]())

    def __init__(out self, *, copy: Self):
        self._front = copy._front.copy()
        self._socket = copy._socket
        self._log = copy._log.copy()

    def at(self, socket: String) -> Self:
        var other = self.copy()
        other._socket = socket
        return other^

    def socket(self) -> String:
        return self._socket

    def calls(self) -> List[String]:
        """The methods asked, in order."""
        return self._log[].copy()

    def plant(self, key: String, var bytes: List[UInt8]):
        """Puts the object `bytes` at `key` in the provider's store."""
        self._front[].provider.reader().plant(key, bytes^)

    def _ask(mut self, method: String, message: List[UInt8]) raises Fault -> List[UInt8]:
        """The message `method` answers `message` with, as the verb's wire
        would carry it: framed, dispatched, its status read."""
        self._log[].append(method)
        var answer = self._front[].dispatch_grpc(
            method_path(method), String(GRPC), GrpcMetadata(), grpc_encode_unary(Span(message))
        )
        if answer.grpc_status != 0:
            raise Fault.answered(Int(answer.grpc_status), answer.grpc_message)
        var out = List[UInt8]()
        try:
            out.extend(grpc_decode_unary(Span(answer.body)))
        except e:
            raise Fault.silent(method, String(e))
        return out^

    def prepare(mut self, source: Source, reference: String) raises Fault:
        var request = PrepareRequest(Optional[Source](source.copy()), reference, MODE_READ_ONLY, String())
        _ = self._ask("Prepare", request.encode())

    def mount(mut self, source: Source) raises Fault -> String:
        var answer = self._ask("Mount", SourceRequest(Optional[Source](source.copy())).encode())
        try:
            return MountResponse.decode(Span(answer)).path
        except e:
            raise Fault.silent("Mount", String(e))

    def release(mut self, source: Source) raises Fault:
        _ = self._ask("Release", SourceRequest(Optional[Source](source.copy())).encode())


# ---- a scripted service -----------------------------------------------------


@fieldwise_init
struct _Answer(Copyable, Movable):
    """One scripted answer: a success (with the directory of a `Mount`), or
    a fault."""

    var ok: Bool
    var dir: String
    var fault: Fault


struct _Script(Movable):
    var prepare: List[_Answer]
    var mount: List[_Answer]
    var release: List[_Answer]
    var prepared: Int
    var mounted: Int
    var released: Int
    var calls: List[String]

    def __init__(out self):
        self.prepare = List[_Answer]()
        self.mount = List[_Answer]()
        self.release = List[_Answer]()
        self.prepared = 0
        self.mounted = 0
        self.released = 0
        self.calls = List[String]()


def _ok(dir: String) -> _Answer:
    return _Answer(True, dir, Fault.answered(0, String()))


struct ScriptedCalls(MountCalls):
    """A mount service whose answers a test scripts; its copies share the
    script and the calls."""

    var _script: ArcPointer[_Script]
    var _socket: String

    def __init__(out self, socket: String):
        self._script = ArcPointer(_Script())
        self._socket = socket

    def __init__(out self, *, copy: Self):
        self._script = copy._script.copy()
        self._socket = copy._socket

    def then_prepare(self, code: Int, why: String):
        """The next `Prepare` not yet scripted answers the status `code`."""
        self._script[].prepare.append(_Answer(False, String(), Fault.answered(code, why)))

    def then_prepare_ok(self):
        """The next `Prepare` not yet scripted succeeds."""
        self._script[].prepare.append(_ok(String()))

    def then_mount(self, code: Int, why: String):
        """The next `Mount` not yet scripted answers the status `code`."""
        self._script[].mount.append(_Answer(False, String(), Fault.answered(code, why)))

    def then_mount_dir(self, dir: String):
        """The next `Mount` not yet scripted answers the directory `dir`."""
        self._script[].mount.append(_ok(dir))

    def then_release(self, code: Int, why: String):
        """The next `Release` not yet scripted answers the status `code`."""
        self._script[].release.append(_Answer(False, String(), Fault.answered(code, why)))

    def calls(self) -> List[String]:
        """The methods asked, in order."""
        return self._script[].calls.copy()

    def at(self, socket: String) -> Self:
        var other = self.copy()
        other._socket = socket
        return other^

    def socket(self) -> String:
        return self._socket

    def prepare(mut self, source: Source, reference: String) raises Fault:
        ref script = self._script[]
        script.calls.append("Prepare")
        if script.prepared >= len(script.prepare):
            return
        var answer = script.prepare[script.prepared].copy()
        script.prepared += 1
        if not answer.ok:
            raise answer.fault.copy()

    def mount(mut self, source: Source) raises Fault -> String:
        ref script = self._script[]
        script.calls.append("Mount")
        if script.mounted >= len(script.mount):
            return String(SCRIPTED_DIR)
        var answer = script.mount[script.mounted].copy()
        script.mounted += 1
        if not answer.ok:
            raise answer.fault.copy()
        return answer.dir.copy()

    def release(mut self, source: Source) raises Fault:
        ref script = self._script[]
        script.calls.append("Release")
        if script.released >= len(script.release):
            return
        var answer = script.release[script.released].copy()
        script.released += 1
        if not answer.ok:
            raise answer.fault.copy()


# ---- the waits of a test ----------------------------------------------------

comptime STEP_STOP = 0
"""Gives the stop."""

comptime STEP_RELEASE = 1
"""Releases the source through the service, behind the mount's back."""

comptime STEP_UNMOUNT = 2
"""Unmounts the path through the mounter, as another shell would."""

comptime STEP_NOT_PREPARED = 3
"""Notes what the service answers a `Mount` of the source: the status and
reason of its refusal, or `mounted <dir>`."""

comptime STEP_OBSERVE_LINK = 4
"""Notes where the path links to, or why it does not."""


@fieldwise_init
struct _Step(Copyable, Movable):
    var at: Int
    var again: Bool
    var kind: Int


struct _Waited(Movable):
    var looks: Int
    var agains: Int
    var plan: List[_Step]
    var stop: Bool
    var exceeded: Bool
    var notes: List[String]

    def __init__(out self):
        self.looks = 0
        self.agains = 0
        self.plan = List[_Step]()
        self.stop = False
        self.exceeded = False
        self.notes = List[String]()


struct Steps[S: MountCalls, M: Mounter](Waits):
    """Waits that never sleep, and run what a test registered at the n-th
    one. It acts through `service` and `mounter` (copies of the mount's, which
    share their state) on the source of `path`."""

    var _waited: ArcPointer[_Waited]
    var service: Self.S
    var mounter: Self.M
    var path: String
    var source: Source

    def __init__(out self, var service: Self.S, var mounter: Self.M, path: String):
        self._waited = ArcPointer(_Waited())
        self.service = service^
        self.mounter = mounter^
        self.path = path
        self.source = source_of(path)

    def __init__(out self, *, copy: Self):
        self._waited = copy._waited.copy()
        self.service = copy.service.copy()
        self.mounter = copy.mounter.copy()
        self.path = copy.path
        self.source = copy.source.copy()

    def at(self, look: Int, kind: Int):
        """Runs `kind` at the `look`-th look at the path (the `WATCH_MS`
        wait)."""
        self._waited[].plan.append(_Step(look, False, kind))

    def at_again(self, again: Int, kind: Int):
        """Runs `kind` at the `again`-th wait before the service is asked
        again (the `AGAIN_MS` wait)."""
        self._waited[].plan.append(_Step(again, True, kind))

    def stop_now(self):
        """Gives the stop at once, as a stop given before the mount starts."""
        self._waited[].stop = True

    def looks(self) -> Int:
        return self._waited[].looks

    def agains(self) -> Int:
        return self._waited[].agains

    def exceeded(self) -> Bool:
        """Whether a wait went past `WAITS_MOST` of its kind."""
        return self._waited[].exceeded

    def notes(self) -> List[String]:
        """What the observing steps noted, in order."""
        return self._waited[].notes.copy()

    def stopped(mut self) -> Bool:
        return self._waited[].stop

    def sleep_ms(mut self, ms: UInt64) -> Bool:
        var again = ms == AGAIN_MS
        if self._waited[].stop:
            return True
        var n: Int
        if again:
            self._waited[].agains += 1
            n = self._waited[].agains
        else:
            self._waited[].looks += 1
            n = self._waited[].looks
        if n > WAITS_MOST:
            self._waited[].exceeded = True
            self._waited[].stop = True
            return True
        for i in range(len(self._waited[].plan)):
            var step = self._waited[].plan[i].copy()
            if step.at == n and step.again == again:
                self._run(step.kind)
        return self._waited[].stop

    def _run(mut self, kind: Int):
        if kind == STEP_STOP:
            self._waited[].stop = True
        elif kind == STEP_RELEASE:
            try:
                self.service.release(self.source)
            except:
                self._waited[].notes.append("the release failed")
        elif kind == STEP_UNMOUNT:
            try:
                self.mounter.unmount(self.path)
            except e:
                self._waited[].notes.append(String("the unmount failed: ", e))
        elif kind == STEP_NOT_PREPARED:
            try:
                var dir = self.service.mount(self.source)
                self._waited[].notes.append(String("mounted ", dir))
            except fault:
                self._waited[].notes.append(String(fault.code, " ", fault.why))
        else:
            try:
                self._waited[].notes.append(String("links to ", readlink(self.path)))
            except e:
                self._waited[].notes.append(String("no link: ", e))


# ---- a mount run on the seams -----------------------------------------------


struct Said(Movable):
    """What a mount gave: why it failed (none when it ended well) and what it
    said on stderr, line by line."""

    var done: Optional[String]
    var err: List[String]

    def __init__(out self, var done: Optional[String], var err: List[String]):
        self.done = done^
        self.err = err^


def mounting[
    S: MountCalls, M: Mounter, W: Waits
](node: MountNode, id: String, path: String, service: S, mounter: M, waits: W) -> Said:
    """A mount of `id` at `path` on `node` with copies of `service`,
    `mounter` and `waits` (which share their state with the caller's)."""
    var speaker = LinesSpeaker()
    var done = Optional[String]()
    try:
        mount(node, id, path, service.copy(), mounter.copy(), waits.copy(), speaker.copy())
    except e:
        done = String(e)
    return Said(done^, speaker.err_lines())


def dir_of(at: String) -> String:
    """The directory the provider answers for the source of the path `at`:
    `<mountpoint>/mount-provider/<agent hex>/<run hex>/<index>`."""
    var source = source_of(at)
    return String(PROVIDER_MOUNT, "/", SourceId(source.agent.copy(), source.run.copy(), source.index, source.attempt).path())


def mounted_line(id: String, at: String) -> String:
    """The line a mount says once its bind is made."""
    return String(
        "tierstore mount: mounted ", id, " at ", at, " (read-only); stop with Ctrl-C or `tierstore unmount ", at, "`"
    )


def linked_line(id: String, at: String, dir: String) -> String:
    """The line a mount says once its link is made to `dir`."""
    return String(
        "tierstore mount: mounted ", id, " at ", at, " (read-only, a link to ", dir, "); stop with Ctrl-C or `tierstore unmount ", at, "`"
    )


def unknown() -> String:
    """The id of a tree no store has."""
    return String("0" * 64)


# ---- the real provider over one tree ----------------------------------------


struct Served(Movable):
    """The real provider over a store with one tree (the rig's folder), the
    path `at` of an empty directory to mount at (made absolute as the verb
    makes it), and the tree's `key` and `id`."""

    var root: String
    var calls: ProviderCalls
    var key: String
    var id: String
    var at: String

    def __init__(out self, name: String) raises:
        self.root = scratch(name)
        var folder = String(self.root, "/folder")
        make_folder(folder)
        var tree = tree_from_folder(folder, "cas/")
        self.id = tree.id.hex()
        self.key = String("cas/l/", self.id)
        var store = MemoryStore()
        store.plant(self.key, tree.list.copy())
        store.plant(String("cas/l2/", self.id), tree.manifest.copy())
        var trees = NodeTrees.open(String(self.root, "/cache"), TreesConfig(), True, START_MS, AllHeld())
        var provider = MountProvider[MemoryStore, VirtualTicks](
            store^, trees^, VirtualTicks(START_MS), ProviderSettings.defaults()
        )
        self.calls = ProviderCalls(provider^, String(self.root, "/provider.sock"))
        makedirs(String(self.root, "/mnt"), exist_ok=True)
        self.at = absolute(String(self.root, "/mnt"))

    def node(self, ttl_max_ms: UInt64) -> MountNode:
        """The node, whose placements last `ttl_max_ms`."""
        return MountNode(self.calls.socket(), ttl_max_ms, String("cas/"))

    def path(self, name: String) raises -> String:
        """The absolute path of `name` in the scratch folder."""
        return absolute(String(self.root, "/", name))

    def placed(self, at: String) raises -> String:
        """The source of the path `at` prepared with the store's tree and
        mounted: the directory the provider answers."""
        var source = source_of(at)
        var calls = self.calls.copy()
        try:
            calls.prepare(source, self.key)
            return calls.mount(source)
        except fault:
            raise Error(String("the tree was not placed: ", fault))

    def released(self, at: String) -> Optional[String]:
        """None when the source of the path `at` is released (its `Mount` is
        answered UNAVAILABLE, not prepared here); else what it answers."""
        var calls = self.calls.copy()
        try:
            var dir = calls.mount(source_of(at))
            return Optional[String](String("the source is held: ", dir))
        except fault:
            if fault.is_answered(CODE_UNAVAILABLE) and fault.why == "the source is not prepared here":
                return None
            return Optional[String](String(fault.code, " ", fault.why))


def lines_text(lines: List[String]) -> String:
    """`lines` as one text, a line each, for a test to compare whole."""
    return String("\n").join(lines)


def listed(*lines: String) -> List[String]:
    """The lines given, as a list."""
    var out = List[String]()
    for line in lines:
        out.append(String(line))
    return out^
