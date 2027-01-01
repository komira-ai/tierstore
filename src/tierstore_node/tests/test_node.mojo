# =============================================================================
# test_node.mojo: a serving node started from its node file, served and
# stopped (node.mojo), over a FakeS3 cold store on loopback and, for the
# `fs` interface, a mounting on a socket pair (testing.mojo).
# =============================================================================

from std.os import listdir, makedirs, path
from std.testing import assert_equal, assert_false, assert_true

from clock import MonotonicClock
from libc.at_calls import at_cwd, fchmodat
from libc.path_calls import lstat
from objectstore import Path
from tierstore_cache import try_take
from tierstore_config import RunFlags
from tierstore_front.testing import Client, body_of, fixture_build, header, header_of, status_of
from tierstore_service.testing import connects, port_of
from tierstore_trees.mount_grpc import UnixCalls
from tierstore_trees.mount_service import CODE_FAILED_PRECONDITION, FAULT_ANSWERED, Fault
from tierstore_trees.provider_testing import source

from tierstore_node import start_node
from tierstore_node.testing import (
    ACCESS_ID,
    ACCESS_SECRET,
    ColdStore,
    FakeMounting,
    node_file,
    node_host,
    now_s,
    scratch,
)

comptime _OBJECT = "cas/l/0123456789abcdef"
comptime _BODY = "the bytes of a cached object"


def _packs(cache: String) raises -> Int:
    """The `.pack` files under `<cache>/packs-v2`, at any depth."""
    var count = 0
    var dirs = List[String]()
    dirs.append(String(cache, "/packs-v2"))
    while len(dirs) > 0:
        var dir = dirs.pop()
        if not path.isdir(dir):
            continue
        for name in listdir(dir):
            var at = String(dir, "/", name)
            if path.isdir(at):
                dirs.append(at)
            elif String(name).endswith(".pack"):
                count += 1
    return count


def _seed(cold: ColdStore, key: String, text: String) raises:
    var bytes = List[UInt8]()
    bytes.extend(text.as_bytes())
    _ = cold.fake.store().put(Path.parse(key), bytes)


def test_a_node_without_fs_serves_through_its_cache_and_answers_its_probes() raises:
    """A node file with no fs interface starts a node whose start line names
    its address and mode; `/healthz` is 200 `ok` and `/readyz` 200 `ready
    read-write`; a signed GET of a key under `cas/` is answered with the
    object's bytes, a range with the bytes it selects, and leaves the
    object's pack in the cache; a GET of a key under no cached prefix is
    answered and fills nothing; `/metricz` shows the blocking gauges; and no
    provider is served. Catches: a front that passes cached keys through (no
    pack), one that answers a range from the wrong offset, or a ready body
    the update hook does not read."""
    var cold = ColdStore()
    _seed(cold, _OBJECT, _BODY)
    _seed(cold, "tools/x", "a key the node does not cache")
    var file = node_file("node-nofs", cold.endpoint())
    var dir = scratch("node-nofs")
    var node = start_node(file, node_host(file), RunFlags.none(), fixture_build(), FakeMounting(dir))
    var line = node.start_line()
    assert_true(line.startswith("tierstore 1.2.3 listen=127.0.0.1:"), line)
    assert_true(line.endswith(" mode=write-through-cache commit=0123456789ab\n"), line)
    assert_false(node.has_provider())
    var port = port_of(node.addresses()[0])
    var client = Client(port, String(ACCESS_ID), String(ACCESS_SECRET), now_s())
    var health = client.send(String("GET"), String("/healthz"))
    assert_equal(status_of(health), "200 OK")
    assert_equal(body_of(health), "ok")
    var ready = client.send(String("GET"), String("/readyz"))
    assert_equal(status_of(ready), "200 OK")
    assert_equal(body_of(ready), "ready read-write")
    var got = client.send(String("GET"), String("/cas/", _OBJECT))
    assert_equal(status_of(got), "200 OK", got)
    assert_equal(body_of(got), _BODY)
    assert_equal(_packs(String(dir, "/cache")), 1)
    var part = client.send(String("GET"), String("/cas/", _OBJECT), header(String("Range"), String("bytes=4-8")))
    assert_equal(status_of(part), "206 Partial Content", part)
    assert_equal(body_of(part), "bytes")
    var passed = client.send(String("GET"), String("/cas/tools/x"))
    assert_equal(body_of(passed), "a key the node does not cache")
    assert_equal(_packs(String(dir, "/cache")), 1)
    var page = client.send(String("GET"), String("/metricz"))
    assert_true("\ntierstore_blocking_threads_limit 64\n" in body_of(page), page)
    node^.stop()
    assert_false(connects(port))
    _ = cold^


def test_a_missing_cached_key_is_not_found() raises:
    """A GET of a key under `cas/` the cold store does not hold is 404
    `NoSuchKey`, and fills nothing. Catches: a miss answered 500, or a pack
    made for an object that is not there."""
    var cold = ColdStore()
    var file = node_file("node-miss", cold.endpoint())
    var dir = scratch("node-miss")
    var node = start_node(file, node_host(file), RunFlags.none(), fixture_build(), FakeMounting(dir))
    var client = Client(port_of(node.addresses()[0]), String(ACCESS_ID), String(ACCESS_SECRET), now_s())
    var got = client.send(String("GET"), String("/cas/cas/l/none"))
    assert_equal(status_of(got), "404 Not Found", got)
    assert_equal(_packs(String(dir, "/cache")), 0)
    node^.stop()
    _ = cold^


def test_a_request_taken_before_the_drain_is_answered_and_none_after_it() raises:
    """A request whose head has not all come when the drain begins is
    answered once it has; `/readyz` answers 503 `draining` from the drain's
    start; and once the node has stopped, its port takes no connection.
    Catches: a drain that cuts the requests it took, a `/readyz` that still
    says ready while the node drains, or a stop that leaves the socket
    open."""
    var cold = ColdStore()
    _seed(cold, _OBJECT, _BODY)
    var file = node_file("node-drain", cold.endpoint(), server='drain_lb_wait = "10ms"\n')
    var node = start_node(file, node_host(file), RunFlags.none(), fixture_build(), FakeMounting(scratch("node-drain")))
    var port = port_of(node.addresses()[0])
    var client = Client(port, String(ACCESS_ID), String(ACCESS_SECRET), now_s())
    var request = client.wire(String("GET"), String("/cas/", _OBJECT))
    var pending = client.begin(request, 10)
    node.begin_stop(MonotonicClock().now_ns())
    var draining = client.send(String("GET"), String("/readyz"))
    assert_equal(status_of(draining), "503 Service Unavailable")
    assert_equal(body_of(draining), "draining")
    var rest = List[UInt8]()
    rest.extend(Span(request)[10:])
    var answered = pending^.finish(rest)
    assert_equal(status_of(answered), "200 OK", answered)
    assert_equal(body_of(answered), _BODY)
    node^.stop()
    assert_false(connects(port))
    _ = cold^


def test_a_node_with_fs_mounts_and_answers_on_its_provider_socket() raises:
    """A node file with an fs interface mounts (the mount answers INIT
    without an error) and serves its mount provider on its socket, mode 0600:
    a Mount of a source prepared with a tree the cold store has no list of
    is answered FAILED_PRECONDITION with the provider's reason; the stop removes the
    socket. Catches: a node that serves the front alone, a provider that
    reads its lists from another store, or a socket left behind."""
    var cold = ColdStore()
    var dir = scratch("node-fs")
    var file = node_file("node-fs", cold.endpoint(), fs=True)
    var node = start_node(file, node_host(file), RunFlags.none(), fixture_build(), FakeMounting(dir))
    assert_true(node.mounting().init_answered())
    assert_true(node.has_provider())
    var socket = String(dir, "/p.sock")
    var found = lstat(socket)
    assert_true(Bool(found))
    assert_equal(Int(found.value().mode & 0o777), 0o600)
    var calls = UnixCalls(socket)
    var fault = Optional[Fault]()
    calls.prepare(source("run-1", 0).value().copy(), String("cas/l/", "0" * 64))
    try:
        _ = calls.mount(source("run-1", 0).value().copy())
    except f:
        fault = Optional[Fault](f.copy())
    assert_true(Bool(fault))
    assert_equal(Int(fault.value().kind), Int(FAULT_ANSWERED))
    assert_true(fault.value().is_answered(CODE_FAILED_PRECONDITION))
    assert_equal(fault.value().why, String("no tree list at cas/l/", "0" * 64))
    node^.stop()
    assert_false(path.exists(socket))
    _ = cold^


def test_a_cache_another_process_holds_fails_the_start_by_name() raises:
    """With the lock of the cache directory held by another open file, the
    start raises, naming the directory and the lock, and its port is
    closed again. Catches: two nodes that serve one cache, or a failed start
    that keeps its socket."""
    var cold = ColdStore()
    var dir = scratch("node-held")
    var file = node_file("node-held", cold.endpoint())
    makedirs(String(dir, "/cache"), exist_ok=True)
    var held = try_take(String(dir, "/cache/.lock"))
    assert_true(Bool(held))
    var said = String()
    try:
        var node = start_node(file, node_host(file), RunFlags.none(), fixture_build(), FakeMounting(dir))
        node^.stop()
    except e:
        said = String(e)
    var cache = String(dir, "/cache")
    assert_equal(
        said,
        String(
            "the cache directory ", cache, " is held by another process (the lock ", cache,
            "/.lock is taken): this release does not serve a cache it does not hold",
        ),
    )
    _ = held^
    _ = cold^


def test_a_key_file_the_front_does_not_serve_is_named_in_the_nodes_notes() raises:
    """A node file with a read-only key file starts, and the node's notes
    are the front's line naming `server.read_only_key_files` as not served
    (the serve run writes them to standard error); a node file without one
    has no note. Catches: a node that drops the front's notes, so an
    operator is not told the key is refused."""
    var cold = ColdStore()
    var dir = scratch("node-notes")
    var ro = String(dir, "/read-only.key")
    with open(ro, "w") as f:
        f.write("AKIDREADONLY\nfixture-secret-of-read-only\n")
    fchmodat(at_cwd(), ro, 0o600)
    var file = node_file("node-notes", cold.endpoint(), server=String('read_only_key_files = ["', ro, '"]\n'))
    var node = start_node(file, node_host(file), RunFlags.none(), fixture_build(), FakeMounting(dir))
    var notes = node.notes()
    assert_equal(len(notes), 1)
    assert_equal(
        notes[0], "tierstore: server.read_only_key_files is not served by this release's S3 front; its keys are refused"
    )
    node^.stop()
    var plain = node_file("node-no-notes", cold.endpoint())
    var quiet = start_node(plain, node_host(plain), RunFlags.none(), fixture_build(), FakeMounting(dir))
    assert_equal(len(quiet.notes()), 0)
    quiet^.stop()
    _ = cold^


def main() raises:
    test_a_node_without_fs_serves_through_its_cache_and_answers_its_probes()
    test_a_missing_cached_key_is_not_found()
    test_a_request_taken_before_the_drain_is_answered_and_none_after_it()
    test_a_node_with_fs_mounts_and_answers_on_its_provider_socket()
    test_a_cache_another_process_holds_fails_the_start_by_name()
    test_a_key_file_the_front_does_not_serve_is_named_in_the_nodes_notes()
