# =============================================================================
# test_start.mojo: the start of a service (docs/design/mojo-tierstore.md,
# sections 3.2 to 3.5): a pool larger than the node's limit is refused before
# anything is mapped, started or bound; the lanes and pools take their sizes
# from the node file and the host, and none grows; an address that cannot be
# bound stops the start, named.
#
# The node of the pool cases sizes each pool as tierstore_config's
# test_memory_limit.mojo does: 16 concurrent reads of two 1 MiB pieces
# (32 MiB), 8 read buffers of the cache of 1 MiB (8 MiB) and 32 connections of
# 64 KiB (2 MiB): 44040192 bytes in all.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from async_rt.runtime.tcp_stream import TcpListener
from libc.anonymous_map import AnonymousMap
from tierstore_config import RunFlags

from tierstore_service import LaneSizes, Service, start_service
from tierstore_service.testing import HeldJob, RequestTask, connects, node_file, node_host, port_of, skipped_off_linux

comptime POOLS = "max_concurrent_reads = 16\nmax_connections = 32\n"
comptime CACHE = "read_buffers = 8\n"
comptime SUM = 44040192


def _refusal(file: String, cpus: Int, memory_bytes: UInt64) raises -> String:
    try:
        var service = start_service[RequestTask, HeldJob](file, node_host(file, cpus, memory_bytes), RunFlags.none())
        _ = service^
    except e:
        return String(e)
    return String("started")


def test_a_pool_larger_than_the_nodes_limit_is_refused_at_start() raises:
    """A limit one byte below the pools: the start is refused with the line
    giving the sum and the limit, and maps nothing. With the limit equal to
    the pools it starts, and maps the read pool. Catches a start that maps or
    binds before it checks, a check left to `--check-config` alone, and one
    that refuses the bound itself."""
    var before = AnonymousMap.mapped_bytes()
    var file = node_file("start-over", String(POOLS, "memory_limit = ", SUM - 1, "\n"), cache=CACHE)
    assert_equal(
        _refusal(file, 2, 64 << 30),
        String(
            "config file ", file, ": server.memory_limit: the memory pools add up to ",
            SUM, " bytes, more than the limit of ", SUM - 1, " bytes",
        ),
    )
    assert_equal(AnonymousMap.mapped_bytes(), before)
    var fits = node_file("start-fits", String(POOLS, "memory_limit = ", SUM, "\n"), cache=CACHE)
    var service = start_service[RequestTask, HeldJob](fits, node_host(fits), RunFlags.none())
    assert_equal(AnonymousMap.mapped_bytes(), before + 32 * (1 << 20))
    _ = service^
    assert_equal(AnonymousMap.mapped_bytes(), before)


def test_a_pool_larger_than_the_hosts_memory_is_refused_at_start() raises:
    """No limit in the file, and a host with one byte less memory than the
    pools: refused, and nothing mapped. Catches the host's memory not
    checked at start."""
    var before = AnonymousMap.mapped_bytes()
    var file = node_file("start-host", POOLS, cache=CACHE)
    assert_equal(
        _refusal(file, 2, SUM - 1),
        String(
            "config file ", file, ": server.memory_limit: the memory pools add up to ",
            SUM, " bytes, more than the ", SUM - 1, " bytes of memory this host has",
        ),
    )
    assert_equal(AnonymousMap.mapped_bytes(), before)


def test_the_lanes_and_pools_take_their_sizes_from_the_file_and_the_host() raises:
    """3 CPUs, `server.max_blocking_threads = 20`, 32 connections and 4
    reads: 3 workers, 20 threads and 1280 places for the I/O lane, 48 tasks,
    1348 registrations and 8 read buffers, written in one line, and the runtime
    runs 3 workers. Catches a lane sized by a constant, or by the machine
    rather than the CPUs the process may use."""
    var file = node_file("start-sizes", "max_blocking_threads = 20\nmax_connections = 32\nmax_concurrent_reads = 4\n")
    var service = start_service[RequestTask, HeldJob](file, node_host(file, cpus=3), RunFlags.none())
    var sizes = service.sizes()
    assert_true(sizes == LaneSizes(workers=3, io_threads=20, io_queue=1280, max_tasks=48, max_registrations=1348, read_buffers=8))
    assert_false(sizes != LaneSizes(workers=3, io_threads=20, io_queue=1280, max_tasks=48, max_registrations=1348, read_buffers=8))
    assert_equal(
        String(sizes),
        "lanes: workers=3 io_threads=20 io_queue=1280 tasks=48 registrations=1348 read_buffers=8 of 1048576 bytes",
    )
    assert_equal(len(service.metrics().workers), 3)
    assert_equal(len(service.notes()), 0)
    _ = service^


def test_the_io_lane_has_the_rust_releases_threads_when_the_file_gives_none() raises:
    """No `server.max_blocking_threads`: the lane has the Rust release's 64
    threads and 4096 places. Catches a lane sized apart from the key a
    Rust node's file already has."""
    var file = node_file("start-default-lane", "max_concurrent_reads = 1\n")
    var service = start_service[RequestTask, HeldJob](file, node_host(file), RunFlags.none())
    assert_equal(service.sizes().io_threads, 64)
    assert_equal(service.io_lane().threads(), 64)
    assert_equal(service.io_lane().queue(), 4096)
    _ = service^


def test_an_io_lane_above_its_upper_bound_is_refused_naming_its_bounds() raises:
    """`server.max_blocking_threads = 4097`, one past the Rust release's
    most: the start is refused with the file's path, the key and its bounds,
    16 and 4096, before anything is mapped or bound. Catches a lane sized
    past the bound the Rust release keeps."""
    var file = node_file("start-lane-high", "max_blocking_threads = 4097\nmax_concurrent_reads = 1\n")
    assert_equal(
        _refusal(file, 2, 64 << 30),
        String("config file ", file, ": server.max_blocking_threads: 4097 is not between 16 and 4096"),
    )


def test_the_read_pool_answers_none_when_each_buffer_is_out() raises:
    """1 read: a pool of 2 buffers, both lent; the third lease answers none
    and maps nothing more; one given back is lent again. Catches a pool that
    allocates past its size."""
    var file = node_file("start-pool", "max_concurrent_reads = 1\n")
    var service = start_service[RequestTask, HeldJob](file, node_host(file), RunFlags.none())
    var a = service.lease_read_buffer()
    var b = service.lease_read_buffer()
    assert_true(Bool(a))
    assert_true(Bool(b))
    var mapped = AnonymousMap.mapped_bytes()
    assert_false(Bool(service.lease_read_buffer()))
    assert_equal(AnonymousMap.mapped_bytes(), mapped)
    _ = a^
    assert_true(Bool(service.lease_read_buffer()))
    _ = b^
    _ = service^


def test_the_notes_of_the_load_are_kept() raises:
    """A key the read grant used is ignored with a note, kept for standard
    error. Catches the notes of the load dropped at start."""
    var file = node_file("start-notes", 'grant_max_lifetime = "1h"\nmax_concurrent_reads = 1\n')
    var service = start_service[RequestTask, HeldJob](file, node_host(file), RunFlags.none())
    var notes = service.notes()
    assert_equal(len(notes), 1)
    assert_equal(notes[0], "tierstore: server.grant_max_lifetime is ignored: the read grant was removed; use a presigned GET URL")
    _ = service^


def test_an_address_that_cannot_be_bound_stops_the_start_naming_it() raises:
    """The S3 front's port is held by another socket: the start is refused
    with `binding <address>: <why>`, and the pool it mapped is unmapped.
    Catches a start that runs without its front, or leaks what it made."""
    var holder = TcpListener.bind_loopback(UInt16(0), Int32(1))
    var port = holder.local_port()
    var before = AnonymousMap.mapped_bytes()
    var file = node_file("start-bind", "max_concurrent_reads = 1\n", addresses=String('["127.0.0.1:', port, '"]'))
    assert_equal(_refusal(file, 2, 64 << 30), String("binding 127.0.0.1:", port, ": bind() failed"))
    assert_equal(AnonymousMap.mapped_bytes(), before)
    _ = holder^


def test_the_loopback_socket_that_cannot_be_bound_is_named_as_such() raises:
    """The front is on 127.0.0.2 and the loopback socket of its port, which
    a cache node adds, is held: refused in the Rust release's words for the
    loopback socket. Catches the added socket left out, or named as if the
    file had asked for it."""
    if skipped_off_linux("test_the_loopback_socket_that_cannot_be_bound_is_named_as_such"):
        return
    var holder = TcpListener.bind_loopback(UInt16(0), Int32(1))
    var port = holder.local_port()
    var file = node_file("start-loop", "max_concurrent_reads = 1\n", addresses=String('["127.0.0.2:', port, '"]'))
    assert_equal(
        _refusal(file, 2, 64 << 30),
        String(
            "binding loopback 127.0.0.1:", port,
            ": bind() failed (a local cache is defined, so the S3 port is also served on loopback)",
        ),
    )
    _ = holder^


def test_the_front_listens_on_its_addresses_and_the_loopback_of_their_port() raises:
    """The front on 127.0.0.2:P: it listens there and on 127.0.0.1:P, in that
    order, with the port the file gave. Catches the loopback socket not
    bound, or bound first."""
    if skipped_off_linux("test_the_front_listens_on_its_addresses_and_the_loopback_of_their_port"):
        return
    var probe = TcpListener.bind_loopback(UInt16(0), Int32(1))
    var port = probe.local_port()
    _ = probe^
    var file = node_file("start-two", "max_concurrent_reads = 1\n", addresses=String('["127.0.0.2:', port, '"]'))
    var service = start_service[RequestTask, HeldJob](file, node_host(file), RunFlags.none())
    var addresses = service.addresses()
    assert_equal(len(addresses), 2)
    assert_equal(addresses[0], String("127.0.0.2:", port))
    assert_equal(addresses[1], String("127.0.0.1:", port))
    _ = service^


def test_a_file_the_checks_refuse_is_refused_at_start() raises:
    """A key file of another user: the start makes the checks of
    `--check-config` and is refused with their line. Catches a start that
    skips them."""
    var file = node_file("start-owner", "max_concurrent_reads = 1\n")
    var host = node_host(file)
    host.facts.euid = host.facts.euid + 1
    var message = String()
    try:
        _ = start_service[RequestTask, HeldJob](file, host, RunFlags.none())
    except e:
        message = String(e)
    var dir = String(file[byte = 0 : file.rfind("/").or_else(-1)])
    assert_equal(message, String("server.access_key_file ", dir, "/access.key: is not owned by the user the server runs as"))


def test_lent_sockets_stay_open_through_the_settle_until_they_are_closed() raises:
    """A front borrows the sockets (`lend_sockets`, one descriptor for the
    one address): the settle takes their addresses off and leaves them
    taking connections; `close_listeners` closes them, and a second call
    does nothing. The service keeps its file's settings. Catches: a settle
    that closes a socket under a front's thread, or sockets a front can
    never close."""
    var file = node_file("start-lent", 'max_concurrent_reads = 1\ndrain_lb_wait = "1s"\ndrain_deadline = "1m"\n')
    var service = start_service[RequestTask, HeldJob](file, node_host(file), RunFlags.none())
    assert_equal(service.settings().text("server.bucket"), "build-cas")
    var port = port_of(service.addresses()[0])
    var fds = service.lend_sockets()
    assert_equal(len(fds), 1)
    assert_true(fds[0] >= 0)
    service.begin_drain(0)
    # No request is in flight, so the drain ends at the settle itself.
    assert_true(Bool(service.drain_step(1_000 * 1_000_000)))
    assert_equal(len(service.addresses()), 0)
    assert_true(connects(port))
    service.close_listeners()
    assert_false(connects(port))
    service.close_listeners()
    _ = service^


def main() raises:
    test_a_pool_larger_than_the_nodes_limit_is_refused_at_start()
    test_a_pool_larger_than_the_hosts_memory_is_refused_at_start()
    test_the_lanes_and_pools_take_their_sizes_from_the_file_and_the_host()
    test_the_io_lane_has_the_rust_releases_threads_when_the_file_gives_none()
    test_an_io_lane_above_its_upper_bound_is_refused_naming_its_bounds()
    test_the_read_pool_answers_none_when_each_buffer_is_out()
    test_the_notes_of_the_load_are_kept()
    test_an_address_that_cannot_be_bound_stops_the_start_naming_it()
    test_the_loopback_socket_that_cannot_be_bound_is_named_as_such()
    test_the_front_listens_on_its_addresses_and_the_loopback_of_their_port()
    test_a_file_the_checks_refuse_is_refused_at_start()
    test_lent_sockets_stay_open_through_the_settle_until_they_are_closed()
