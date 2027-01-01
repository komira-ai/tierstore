# =============================================================================
# provider_serve.mojo: the mount provider served on its Unix socket, from a
# thread of its own (the Rust release's crates/tierstore/src/server/provider/
# socket.rs and listener.rs, which bind the provider's socket and serve it).
#
# `ProviderServer.start` takes the socket's path and a `MountProvider`:
#
#   - A file of an earlier run at the path is removed first, but only a socket
#     (or a file of a kind this release cannot tell from one): a regular file,
#     a directory or a symbolic link at the path is refused by name, and left.
#   - The socket is bound and given the mode 0600, as the Rust release gives it
#     when the node names no client group (`params.client_group`, which this
#     release does not read yet, so the mode 0660 and the group are not ported).
#   - It is served as gRPC over HTTP/2 with prior knowledge on the cleartext
#     socket (`ProviderFront`: the names `tierstore.mount.v1` and
#     `jobscheduler.provider.v1`), by komira's `HttpServer`, on a thread named
#     `provider`. The server is made over the descriptor of the listener
#     (`TcpListener.from_listening_fd`, which does not own it: komira's accept
#     and its reads and writes are plain socket calls and do not care for the
#     address family), because komira's `UnixSocketHttpServer` serves no gRPC.
#   - The thread polls for at most `POLL_US` at a time and, after each poll,
#     runs the preparations the provider holds (`MountProvider.work`), so a
#     Prepare with no Mount placed its tree in the background; then it sets the
#     gauges.
#
# `ProviderGauges` is the handle to three live figures (the sources preparing,
# the sources held and the budget) that any thread reads at once, with no lock:
# each is an atomic word the serving thread sets after each poll, so `/metricz`
# reads them from its own thread.
#
# `stop` ends the server: it stops taking connections, lets the calls that run
# finish for at most the drain deadline given at start (a connection still open
# then is cut), joins the thread and removes the socket file, if the path still
# leads to the file this server made. A call after it finds no socket.
#
# The provider runs on the one thread (provider.mojo): komira's server calls
# the dispatcher in turn. The provider's front is held in a cell shared by the
# server's dispatcher and the thread's loop, which touch it one after the other
# on that thread alone.
# =============================================================================

from std.collections import Optional
from std.memory import ArcPointer
from std.os import remove
from std.time import sleep

import log as log
from log import ArgStr

from async_rt.runtime.named_thread import NamedThread, ThreadBody
from async_rt.runtime.tcp_stream import TcpListener
from async_rt.runtime.unix_stream import UnixListener
from atomic_alias import AtomicI64
from clock import MonotonicClock
from http_core.tls.s2n_shim import TlsConfig
from http_core.transport.grpc_metadata import GrpcMetadata
from http_core.transport.grpc_emit import GrpcDispatch, GrpcResponse, GrpcStreamDispatch, GrpcStreamResponse
from http_server.routing import Router
from http_server.server import HttpServer, HttpServerConfig
from libc.at_calls import at_cwd, fchmodat
from libc.path_calls import FileKind, lstat

from .provider import MountProvider
from .provider_front import ProviderFront
from .seams import Ticks
from .store import ObjectReader

comptime POLL_US = Int32(20_000)
"""The longest the serving thread waits in one poll, so it sees a stop within
it."""

comptime DEFAULT_DRAIN_MS = 5_000
"""How long `stop` lets the running calls finish, when `start` is not told."""

comptime SOCKET_MODE = 0o600
"""The mode of the socket file."""

comptime _BACKLOG = 128
comptime _NS_PER_MS: UInt64 = 1_000_000
comptime _FAILED_POLL_PAUSE_S = 0.02


struct _Words(Movable):
    var preparing: AtomicI64
    var held: AtomicI64
    var budget: AtomicI64

    def __init__(out self):
        self.preparing = AtomicI64(Int64(0))
        self.held = AtomicI64(Int64(0))
        self.budget = AtomicI64(Int64(0))


struct ProviderGauges(Copyable, ImplicitlyCopyable, Movable):
    """The live figures of a served provider (the module header), shared by
    every copy of the handle and readable from any thread. Each starts at 0;
    `ProviderServer.start` sets the budget, and the serving thread the other
    two after each poll."""

    var _words: ArcPointer[_Words]

    def __init__(out self):
        self._words = ArcPointer[_Words](_Words())

    def preparing(self) -> Int:
        """The held sources whose preparation is still to run."""
        return Int(self._words[].preparing.load())

    def held(self) -> Int:
        """The sources the provider holds."""
        return Int(self._words[].held.load())

    def budget(self) -> Int:
        """The most sources the provider holds at once (`max_sources`)."""
        return Int(self._words[].budget.load())

    def _set(self, preparing: Int, held: Int):
        # The count of preparations goes first: a reader that sees the sources
        # held of one poll sees the preparations of that poll or a later one.
        self._words[].preparing.store(Int64(preparing))
        self._words[].held.store(Int64(held))

    def _set_budget(self, budget: Int):
        self._words[].budget.store(Int64(budget))


struct _Cell[R: ObjectReader, T: Ticks](Movable):
    """The front of the provider, held once for the server's dispatcher and
    the loop."""

    var front: ProviderFront[Self.R, Self.T]

    def __init__(out self, var front: ProviderFront[Self.R, Self.T]):
        self.front = front^


struct _Dispatch[R: ObjectReader, T: Ticks](GrpcDispatch, GrpcStreamDispatch):
    """What the server dispatches calls to: the cell's front."""

    var cell: ArcPointer[_Cell[Self.R, Self.T]]

    def __init__(out self, cell: ArcPointer[_Cell[Self.R, Self.T]]):
        self.cell = cell.copy()

    def dispatch_grpc(
        mut self, path: String, content_type: String, metadata: GrpcMetadata, request_body: List[UInt8]
    ) -> GrpcResponse:
        return self.cell[].front.dispatch_grpc(path, content_type, metadata, request_body)

    def dispatch_grpc_stream(
        mut self, path: String, content_type: String, kind: UInt8, metadata: GrpcMetadata, request_body: List[UInt8]
    ) -> GrpcStreamResponse:
        return self.cell[].front.dispatch_grpc_stream(path, content_type, kind, metadata, request_body)

    def grpc_stream_kind(self, path: String) -> UInt8:
        return self.cell[].front.grpc_stream_kind(path)


struct _Stop(Movable):
    var word: AtomicI64

    def __init__(out self):
        self.word = AtomicI64(Int64(0))


struct _ServeLoop[R: ObjectReader, T: Ticks](ThreadBody):
    """The serving thread: polls the server, runs the provider's work and sets
    the gauges, until a stop, then drains (the module header)."""

    var server: HttpServer[_Dispatch[Self.R, Self.T], MonotonicClock]
    var cell: ArcPointer[_Cell[Self.R, Self.T]]
    var stop: ArcPointer[_Stop]
    var gauges: ProviderGauges

    def __init__(
        out self,
        var server: HttpServer[_Dispatch[Self.R, Self.T], MonotonicClock],
        cell: ArcPointer[_Cell[Self.R, Self.T]],
        stop: ArcPointer[_Stop],
        gauges: ProviderGauges,
    ):
        self.server = server^
        self.cell = cell.copy()
        self.stop = stop.copy()
        self.gauges = gauges.copy()

    def run(mut self) raises:
        var draining = False
        while True:
            if not draining and self.stop[].word.load() != Int64(0):
                self.server.begin_drain()
                draining = True
            if draining and self.server.is_drained():
                break
            try:
                _ = self.server.serve_one_iteration(POLL_US)
            except e:
                # The rest of the poll's events are served on the next call; the
                # pause keeps a reactor that fails on every call from taking the
                # core.
                log.warn["tierstore: provider: poll: {}", "tierstore_trees"](ArgStr(String(e)))
                sleep(_FAILED_POLL_PAUSE_S)
            _ = self.cell[].front.provider.work()
            self.gauges._set(self.cell[].front.provider.waiting(), self.cell[].front.provider.held())


def _clear_stale(socket: String) raises:
    """Removes the file of an earlier run at `socket`; refuses a file that is
    not a socket, by name, and leaves it."""
    var found = lstat(socket)
    if not found:
        return
    var kind = found.value().kind
    var named = String()
    if kind == FileKind.REGULAR:
        named = "a regular file"
    elif kind == FileKind.DIRECTORY:
        named = "a directory"
    elif kind == FileKind.SYMLINK:
        named = "a symbolic link"
    if named.byte_length() > 0:
        raise Error(String(socket, ": ", named, ", not a socket: the provider will not replace it"))
    remove(socket)


@fieldwise_init
struct _Identity(Copyable, ImplicitlyCopyable, Movable):
    """The device and inode of a file: what a path leads to."""

    var device: Int
    var inode: Int


def _identity_of(path: String) raises -> _Identity:
    var found = lstat(path)
    if not found:
        raise Error(String(path, ": the socket just bound is gone"))
    return _Identity(found.value().device, found.value().inode)


def _remove_if_ours(path: String, made: Optional[_Identity]):
    """Removes `path` if it still leads to the file `made` names; a path that
    leads to another file (another process's socket) is left."""
    if not made:
        return
    try:
        var found = lstat(path)
        if found and found.value().device == made.value().device and found.value().inode == made.value().inode:
            remove(path)
    except:
        pass  # the file is gone or cannot be read; there is none of ours to remove


struct ProviderServer[R: ObjectReader, T: Ticks](Movable):
    """A mount provider served on its Unix socket (the module header)."""

    var _socket: String
    var _device: Int
    var _inode: Int
    var _stop: ArcPointer[_Stop]
    var _gauges: ProviderGauges
    var _listener: UnixListener
    var _thread: NamedThread[_ServeLoop[Self.R, Self.T]]

    def __init__(
        out self,
        socket: String,
        device: Int,
        inode: Int,
        stop: ArcPointer[_Stop],
        gauges: ProviderGauges,
        var listener: UnixListener,
        var thread: NamedThread[_ServeLoop[Self.R, Self.T]],
    ):
        self._socket = socket
        self._device = device
        self._inode = inode
        self._stop = stop.copy()
        self._gauges = gauges.copy()
        self._listener = listener^
        self._thread = thread^

    @staticmethod
    def start(
        socket: String, var provider: MountProvider[Self.R, Self.T], drain_ms: Int = DEFAULT_DRAIN_MS
    ) raises -> ProviderServer[Self.R, Self.T]:
        """Serves `provider` on a new socket at `socket`, as the module header
        tells. `drain_ms` is how long `stop` lets the running calls finish.
        Raises, with nothing served and no file made, when a file that is not
        a socket is at `socket`, when the path is empty or too long for a
        socket address, or when it cannot be bound or served."""
        if drain_ms < 1:
            raise Error(String("drain_ms is ", drain_ms, ": it is at least 1 (komira reads 0 as no deadline)"))
        _clear_stale(socket)
        var gauges = ProviderGauges()
        gauges._set_budget(provider.budget())
        gauges._set(provider.waiting(), provider.held())
        var listener = UnixListener.bind(socket, _BACKLOG)
        var made = Optional[_Identity]()
        try:
            made = Optional[_Identity](_identity_of(socket))
            fchmodat(at_cwd(), socket, SOCKET_MODE)
            var config = HttpServerConfig.default_ephemeral()
            config.h2_prior_knowledge = True
            config.limits.drain_timeout_ns = UInt64(drain_ms) * _NS_PER_MS
            var cell = ArcPointer[_Cell[Self.R, Self.T]](_Cell[Self.R, Self.T](ProviderFront[Self.R, Self.T](provider^)))
            var server = HttpServer[_Dispatch[Self.R, Self.T], MonotonicClock](
                config,
                Router(),
                TcpListener.from_listening_fd(listener.fd(), False),
                Optional[TlsConfig](),
                _Dispatch[Self.R, Self.T](cell),
                MonotonicClock(),
            )
            var stop = ArcPointer[_Stop](_Stop())
            var loop = _ServeLoop[Self.R, Self.T](server^, cell, stop, gauges)
            var thread = NamedThread[_ServeLoop[Self.R, Self.T]](String("provider"), loop^)
            return ProviderServer[Self.R, Self.T](
                socket, made.value().device, made.value().inode, stop, gauges, listener^, thread^
            )
        except e:
            # Nothing is served: the file this call made goes, and the
            # listener closes as it drops.
            _remove_if_ours(socket, made)
            raise e^

    def gauges(self) -> ProviderGauges:
        """The live figures of the served provider: a handle that any thread
        reads."""
        return self._gauges.copy()

    def socket(self) -> String:
        """The path of the socket."""
        return self._socket

    def stop(var self) raises:
        """Stops taking connections, lets the running calls finish (for at
        most the drain deadline given at start), joins the thread and removes
        the socket file, if the path still leads to the file this server
        made. Raises what the thread raised, after the file is removed."""
        _ = self._stop[].word.fetch_add(Int64(1))
        var failure = Optional[String]()
        try:
            var loop = self._thread.join()
            _ = loop^
        except e:
            failure = Optional[String](String(e))
        _remove_if_ours(self._socket, Optional[_Identity](_Identity(self._device, self._inode)))
        if failure:
            raise Error(failure.value())
