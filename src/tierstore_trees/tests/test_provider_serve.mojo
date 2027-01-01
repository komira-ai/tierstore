# =============================================================================
# test_provider_serve.mojo: the mount provider served on its Unix socket
# (provider_serve.mojo: `ProviderServer`, `ProviderGauges`), called over the
# real socket by the mount verbs' client (`UnixCalls`) and, for the older
# package name, by a gRPC client of its own.
#
# The socket is a short relative name in the scratch folder of the test, which
# the test enters (`_Entered`): a socket path is at most 107 bytes, and the
# scratch folder under $TEST_TMPDIR may be longer. The provider is over a
# MemoryStore with VirtualTicks as in test_mount_grpc.mojo. Nothing is timed:
# a test that waits for the serving thread waits for the gauge it names.
# =============================================================================

from std.collections import Optional
from std.memory import ArcPointer
from std.os import chdir, makedirs, remove
from std.os.path import exists
from std.pathlib import Path, cwd
from std.testing import assert_equal, assert_false, assert_true
from std.time import sleep

from async_rt.cancellation.token import CancellationToken
from async_rt.ops.waker_sink import NoopSink
from async_rt.reactor.reactor import BACKEND_EPOLL, BACKEND_KQUEUE, Reactor
from async_rt.runtime.runtime import PerCoreAsyncRuntime
from clock import now_unix_ms
from grpc import CallOptions, GrpcClient, ProtocolGrpcProto
from http_client import UnixConnector
from http_client.client import HttpClient, HttpClientConfig
from http_client.url import Url
from http_core.transport.grpc_emit import GRPC_KIND_UNARY
from http_core.transport.grpc_metadata import GrpcMetadata
from libc.at_calls import at_cwd, symlinkat
from libc.path_calls import lstat
from libc.unix_socket import unix_listen
from std.sys.info import CompilationTarget
from tierstore_cache import SharedTrees, TreeStore, TreesConfig
from tierstore_cache.tree_store_testing import AllHeld
from tierstore_trees.folder_tree import tree_from_folder
from tierstore_trees.memory_store import MemoryStore
from tierstore_trees.mount_grpc import UNIX_HOST, UNIX_PORT, UnixCalls
from tierstore_trees.mount_service import CODE_FAILED_PRECONDITION, FAULT_ANSWERED, FAULT_CLOSED, Fault
from tierstore_trees.mount_testing import unknown
from tierstore_trees.provider import MountProvider, ProviderSettings
from tierstore_trees.provider_front import ProviderFront
from tierstore_trees.provider_serve import ProviderGauges, ProviderServer, _Cell, _Dispatch
from tierstore_trees.provider_testing import START_MS, make_folder, path_of, place_of, source
from tierstore_trees.provider_wire import (
    LEGACY_PACKAGE,
    MODE_READ_ONLY,
    MountResponse,
    PrepareRequest,
    SERVICE,
    Source,
    SourceRequest,
)
from tierstore_trees.seams import VirtualTicks
from tierstore_trees.testing import scratch

comptime _SOCKET = "p.sock"
comptime _WAITS = 20_000
"""The most looks a test takes at a gauge, a millisecond apart, before it says
the serving thread did not get there (a guard against a hang, not a bound)."""

comptime Provider = MountProvider[MemoryStore, VirtualTicks]
comptime Served = ProviderServer[MemoryStore, VirtualTicks]
comptime _RT = PerCoreAsyncRuntime[NoopSink]


struct _Entered(Movable):
    """The working directory of the process moved to a scratch folder, and
    moved back at the end."""

    var home: String

    def __init__(out self, root: String) raises:
        self.home = String(cwd())
        chdir(root)

    def __del__(deinit self):
        try:
            chdir(self.home)
        except:
            pass  # the folder the test came from is gone; there is nowhere to go back to


struct _Made(Movable):
    """A provider over a store with one tree, in the scratch folder `root`:
    the tree's ref `key`, and a handle to the provider's tree store."""

    var root: String
    var key: String
    var trees: SharedTrees
    var provider: Optional[Provider]

    def __init__(out self, name: String, max_sources: Int = 16384) raises:
        self.root = scratch(name)
        var folder = String(self.root, "/folder")
        make_folder(folder)
        var tree = tree_from_folder(folder, "cas/")
        self.key = String("cas/l/", tree.id.hex())
        var store = MemoryStore()
        store.plant(self.key, tree.list.copy())
        store.plant(String("cas/l2/", tree.id.hex()), tree.manifest.copy())
        self.trees = SharedTrees(TreeStore.open(String(self.root, "/cache"), TreesConfig(), True, START_MS, AllHeld()))
        var settings = ProviderSettings.defaults()
        settings.max_sources = max_sources
        self.provider = Optional[Provider](
            Provider(store^, self.trees.copy(), VirtualTicks(START_MS), settings^)
        )

    def serve(mut self) raises -> Served:
        return Served.start(String(_SOCKET), self.provider.take())


def _wait_for_held(gauges: ProviderGauges, held: Int) -> Bool:
    """Waits until the serving thread reports `held` sources; whether it did."""
    for _ in range(_WAITS):
        if gauges.held() == held:
            return True
        sleep(0.001)
    return False


def _reactor() raises -> Reactor[NoopSink]:
    comptime if CompilationTarget.is_linux():
        return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_EPOLL)
    return Reactor[NoopSink](NoopSink(_placeholder=UInt8(0)), BACKEND_KQUEUE)


def _call_at(path: String, request: List[UInt8]) raises -> List[UInt8]:
    """One unary call of the gRPC `path` with the message `request` over the
    socket, with the client of the mount verbs' kind."""
    var config = HttpClientConfig.defaults()
    config.request_timeout_us = 30_000_000
    var http = HttpClient[UnixConnector](config=config, connector=UnixConnector(String(_SOCKET)))
    var url = Url.parse(String("http://", UNIX_HOST, ":", UNIX_PORT, "/"))
    var client = GrpcClient[UnixConnector](http^, url^, True)
    var reactor = _reactor()
    var token = CancellationToken.new()
    var now = Int(now_unix_ms()) * 1000
    var opts = CallOptions()
    opts.with_relative_deadline_us(now, 30_000_000)
    var result = client.unary_call[_RT, ProtocolGrpcProto](path, Span(request), opts, now, reactor, token)
    return result.message_bytes.copy()


def test_a_tree_is_prepared_mounted_and_released_over_the_socket() raises:
    """Prepare, Mount and Release of `tierstore.mount.v1` over the socket: the
    tree is placed, Mount answers the directory under the mount, and the
    release ends the placement. Catches a socket that does not speak h2c to the
    provider's front, or a call that does not reach the provider."""
    var made = _Made("serve_calls")
    var entered = _Entered(made.root)
    var trees = made.trees.copy()
    var server = made.serve()
    var calls = UnixCalls(String(_SOCKET))
    var src = source("run-1", 0).value().copy()
    calls.prepare(src, made.key)
    assert_equal(calls.mount(src), path_of("run-1", 0))
    assert_equal(len(trees.fs_paths(START_MS)), 1)
    assert_equal(trees.fs_paths(START_MS)[0], place_of("run-1", 0))
    calls.release(src)
    assert_equal(len(trees.fs_paths(START_MS)), 0)
    server^.stop()
    _ = entered^


def test_the_older_package_name_is_served_on_the_same_socket() raises:
    """The calls of `jobscheduler.provider.v1.MountProvider` are served as
    those of `tierstore.mount.v1` are: a Prepare and a Mount under the older
    name place the tree and answer its directory."""
    var made = _Made("serve_legacy")
    var entered = _Entered(made.root)
    var trees = made.trees.copy()
    var server = made.serve()
    var src = source("run-2", 1).value().copy()
    var base = String("/", LEGACY_PACKAGE, ".", SERVICE, "/")
    _ = _call_at(String(base, "Prepare"), PrepareRequest(Optional[Source](src.copy()), made.key, MODE_READ_ONLY, String()).encode())
    var answer = _call_at(String(base, "Mount"), SourceRequest(Optional[Source](src.copy())).encode())
    assert_equal(MountResponse.decode(Span(answer)).path, path_of("run-2", 1))
    assert_equal(trees.fs_paths(START_MS)[0], place_of("run-2", 1))
    server^.stop()
    _ = entered^


def test_a_refusal_of_the_provider_reaches_the_client_as_its_status() raises:
    """A Mount of a source prepared with a tree the store has no list of is
    answered FAILED_PRECONDITION (9) with the provider's reason, over the
    socket (the Prepare itself is taken: the list is read in the
    background)."""
    var made = _Made("serve_refused")
    var entered = _Entered(made.root)
    var server = made.serve()
    var calls = UnixCalls(String(_SOCKET))
    var fault = Optional[Fault]()
    calls.prepare(source("run-3", 0).value().copy(), String("cas/l/", unknown()))
    try:
        _ = calls.mount(source("run-3", 0).value().copy())
    except f:
        fault = Optional[Fault](f.copy())
    assert_true(Bool(fault))
    assert_equal(Int(fault.value().kind), Int(FAULT_ANSWERED))
    assert_true(fault.value().is_answered(CODE_FAILED_PRECONDITION))
    assert_equal(fault.value().why, String("no tree list at cas/l/", unknown()))
    server^.stop()
    _ = entered^


def test_a_prepare_with_no_mount_is_placed_in_the_background() raises:
    """A Prepare alone, with no Mount after it, places the tree: the serving
    thread runs the provider's work after its poll, and the gauges say the
    preparation is no longer waiting. Catches a server that runs the
    preparation only in a Mount."""
    var made = _Made("serve_background")
    var entered = _Entered(made.root)
    var trees = made.trees.copy()
    var server = made.serve()
    var gauges = server.gauges()
    var calls = UnixCalls(String(_SOCKET))
    calls.prepare(source("run-4", 0).value().copy(), made.key)
    assert_true(_wait_for_held(gauges, 1), "the serving thread did not report the source")
    assert_equal(gauges.preparing(), 0)
    assert_equal(len(trees.fs_paths(START_MS)), 1)
    assert_equal(trees.fs_paths(START_MS)[0], place_of("run-4", 0))
    server^.stop()
    _ = entered^


def test_the_gauges_move_with_prepare_and_release_and_hold_the_budget() raises:
    """The budget is the provider's `max_sources` from the start, the sources
    held are 1 after a Prepare and 0 after its Release, and a copy of the
    handle taken before reads the same figures."""
    var made = _Made("serve_gauges", 7)
    var entered = _Entered(made.root)
    var server = made.serve()
    var gauges = server.gauges()
    var early = gauges.copy()
    assert_equal(gauges.budget(), 7)
    assert_equal(gauges.held(), 0)
    assert_equal(gauges.preparing(), 0)
    var calls = UnixCalls(String(_SOCKET))
    var src = source("run-5", 0).value().copy()
    calls.prepare(src, made.key)
    assert_true(_wait_for_held(gauges, 1), "the serving thread did not report the source")
    assert_equal(early.held(), 1)
    calls.release(src)
    assert_true(_wait_for_held(gauges, 0), "the serving thread did not report the release")
    assert_equal(early.budget(), 7)
    server^.stop()
    _ = entered^


def test_the_socket_file_has_the_mode_0600() raises:
    """The socket file is readable and writable by its owner alone."""
    var made = _Made("serve_mode")
    var entered = _Entered(made.root)
    var server = made.serve()
    var found = lstat(String(_SOCKET))
    assert_true(Bool(found))
    assert_equal(found.value().mode, 0o600)
    server^.stop()
    _ = entered^


def test_a_stale_socket_file_is_replaced() raises:
    """A socket file that nothing listens on, left by an earlier run, is
    removed and the path serves the new provider."""
    var made = _Made("serve_stale")
    var entered = _Entered(made.root)
    var old = unix_listen(String(_SOCKET))
    _ = old^
    assert_true(exists(String(_SOCKET)))
    var server = made.serve()
    var calls = UnixCalls(String(_SOCKET))
    calls.prepare(source("run-6", 0).value().copy(), made.key)
    assert_equal(calls.mount(source("run-6", 0).value().copy()), path_of("run-6", 0))
    server^.stop()
    _ = entered^


def test_a_regular_file_at_the_path_is_refused_by_name_and_left() raises:
    """A regular file at the path is not a socket: the start is refused,
    saying what the file is, and the file and its bytes stay."""
    var made = _Made("serve_file")
    var entered = _Entered(made.root)
    Path(String(_SOCKET)).write_text("not a socket")
    var said = String()
    try:
        _ = made.serve()
    except e:
        said = String(e)
    assert_equal(said, String(_SOCKET, ": a regular file, not a socket: the provider will not replace it"))
    assert_equal(Path(String(_SOCKET)).read_text(), "not a socket")
    _ = entered^


def test_a_directory_at_the_path_is_refused_by_name_and_left() raises:
    """A directory at the path is refused, saying it is a directory."""
    var made = _Made("serve_dir")
    var entered = _Entered(made.root)
    makedirs(String(_SOCKET))
    var said = String()
    try:
        _ = made.serve()
    except e:
        said = String(e)
    assert_equal(said, String(_SOCKET, ": a directory, not a socket: the provider will not replace it"))
    assert_true(exists(String(_SOCKET)))
    _ = entered^


def test_stop_removes_the_socket_and_a_call_after_it_has_no_answer() raises:
    """After `stop` the socket file is gone, and a Prepare is a call whose
    socket cannot be connected to."""
    var made = _Made("serve_stop")
    var entered = _Entered(made.root)
    var server = made.serve()
    var calls = UnixCalls(String(_SOCKET))
    calls.prepare(source("run-7", 0).value().copy(), made.key)
    assert_true(exists(String(_SOCKET)))
    server^.stop()
    assert_false(exists(String(_SOCKET)))
    var fault = Optional[Fault]()
    try:
        calls.prepare(source("run-7", 1).value().copy(), made.key)
    except f:
        fault = Optional[Fault](f.copy())
    assert_true(Bool(fault))
    assert_equal(Int(fault.value().kind), Int(FAULT_CLOSED))
    _ = entered^


def test_stop_leaves_a_file_that_another_process_put_at_the_path() raises:
    """The socket file is removed only if the path still leads to the file the
    server made: a file put there since (by an instance that took the path
    over) stays."""
    var made = _Made("serve_taken")
    var entered = _Entered(made.root)
    var server = made.serve()
    remove(String(_SOCKET))
    Path(String(_SOCKET)).write_text("taken over")
    server^.stop()
    assert_equal(Path(String(_SOCKET)).read_text(), "taken over")
    _ = entered^


def test_a_negative_drain_deadline_is_refused() raises:
    """A drain deadline below 1 ms is refused at the start, and no socket is
    made."""
    var made = _Made("serve_deadline")
    var entered = _Entered(made.root)
    var said = String()
    try:
        _ = Served.start(String(_SOCKET), made.provider.take(), 0)
    except e:
        said = String(e)
    assert_equal(said, "drain_ms is 0: it is at least 1 (komira reads 0 as no deadline)")
    assert_false(exists(String(_SOCKET)))
    _ = entered^


def test_a_symbolic_link_at_the_path_is_refused_by_name_and_left() raises:
    """A symbolic link at the path is refused, saying it is a symbolic link,
    and the link stays. Catches: a link followed or removed as if it were a
    stale socket."""
    var made = _Made("serve_link")
    var entered = _Entered(made.root)
    symlinkat(String("nowhere"), at_cwd(), String(_SOCKET))
    var said = String()
    try:
        _ = made.serve()
    except e:
        said = String(e)
    assert_equal(said, String(_SOCKET, ": a symbolic link, not a socket: the provider will not replace it"))
    var found = lstat(String(_SOCKET))
    assert_true(Bool(found))
    _ = entered^


def test_the_dispatcher_serves_no_stream_and_names_every_path_unary() raises:
    """The server's dispatcher answers a streaming call UNIMPLEMENTED (12) and
    takes every path as a unary call. Catches: a dispatcher that hands a
    stream to the provider's front as if it served one."""
    var made = _Made("serve_dispatch")
    var front = ProviderFront[MemoryStore, VirtualTicks](made.provider.take())
    var dispatch = _Dispatch[MemoryStore, VirtualTicks](
        ArcPointer[_Cell[MemoryStore, VirtualTicks]](_Cell[MemoryStore, VirtualTicks](front^))
    )
    var path = String("/", SERVICE, "/Mount")
    assert_equal(dispatch.grpc_stream_kind(path), GRPC_KIND_UNARY)
    var stream = dispatch.dispatch_grpc_stream(
        path, String("application/grpc"), GRPC_KIND_UNARY, GrpcMetadata(), List[UInt8]()
    )
    assert_equal(stream.grpc_status, UInt8(12))


def main() raises:
    test_a_tree_is_prepared_mounted_and_released_over_the_socket()
    test_the_older_package_name_is_served_on_the_same_socket()
    test_a_refusal_of_the_provider_reaches_the_client_as_its_status()
    test_a_prepare_with_no_mount_is_placed_in_the_background()
    test_the_gauges_move_with_prepare_and_release_and_hold_the_budget()
    test_the_socket_file_has_the_mode_0600()
    test_a_stale_socket_file_is_replaced()
    test_a_regular_file_at_the_path_is_refused_by_name_and_left()
    test_a_directory_at_the_path_is_refused_by_name_and_left()
    test_stop_removes_the_socket_and_a_call_after_it_has_no_answer()
    test_stop_leaves_a_file_that_another_process_put_at_the_path()
    test_a_negative_drain_deadline_is_refused()
    test_a_symbolic_link_at_the_path_is_refused_by_name_and_left()
    test_the_dispatcher_serves_no_stream_and_names_every_path_unary()
    print("test_provider_serve: PASS")
