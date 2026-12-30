# =============================================================================
# test_front_start.mojo: the start of the S3 front over a started service
# (front.mojo), its refusals and notes, its threads to the end of a drain,
# and a request held in the handler (handler.mojo) holding the drain.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from aws_core import FixedClock
from containers.slab import Slab
from libc.at_calls import at_cwd, fchmodat
from objectstore import Path, SharedInMemoryConditionalStore
from tierstore_config import RunFlags
from tierstore_front import FrontCounts, front_threads, start_front
from tierstore_front.testing import (
    NOW,
    WRITES,
    Client,
    MemoryUpstream,
    fixture_build,
    memory_endpoint,
    memory_upstreams,
    status_of,
)
from tierstore_service import Drained, RequestGate, start_service
from tierstore_service.testing import HeldJob, RequestTask, connects, node_file, node_host, port_of, scratch
from tierstore_upstream import bytes_of

comptime MS: UInt64 = 1_000_000


def _start_refusal(name: String, server: String, cache: String, upstreams: Int) raises -> String:
    """What `start_front` raises for the node `name`, over `upstreams`
    in-memory upstreams; "started" when it starts."""
    var file = node_file(name, server, cache=cache)
    var host = node_host(file)
    var service = start_service[RequestTask, HeldJob](file, host, RunFlags.none())
    var said = String("started")
    try:
        var front = start_front(
            service,
            memory_upstreams(memory_endpoint(SharedInMemoryConditionalStore()), upstreams),
            FixedClock(NOW),
            host,
            fixture_build(),
        )
        _ = front^.stop(service)
    except e:
        said = String(e)
    service.close_listeners()
    return said^


def test_a_read_cache_node_is_refused_at_the_start_of_the_front() raises:
    """`local_cache.write_through = false`, given or left out (its
    default): the front's start is refused, naming the setting, and serves
    nothing. Catches: a read cache whose writes the front would pass
    through to its upstream."""
    var refusal = String(
        "local_cache.write_through = false: this release's S3 front passes every write through,"
        " and a read cache's refusal of writes comes with the cache"
    )
    assert_equal(_start_refusal("front-read-cache", "", "write_through = false\n", 1), refusal)
    assert_equal(_start_refusal("front-read-default", "", "", 1), refusal)


def test_a_front_of_fewer_threads_than_sockets_is_refused() raises:
    """No upstream for the one socket: the start is refused, naming both
    counts. Catches: a socket that no thread would serve."""
    assert_equal(
        _start_refusal("front-no-thread", "", WRITES, 0), "start_front: 0 upstreams for 1 sockets; one thread serves each socket"
    )


def test_the_keys_the_front_does_not_serve_are_named_in_its_notes() raises:
    """A node with a read-only key file: the front starts, its notes name
    `server.read_only_key_files`, and the read-only key is refused, while
    the access key is served. Catches: a key file of the node silently
    taken as the full key's, or silently dropped."""
    var dir = scratch("front-notes")
    var ro = String(dir, "/read-only.key")
    with open(ro, "w") as f:
        f.write("AKIDREADONLY\nfixture-secret-of-read-only\n")
    fchmodat(at_cwd(), ro, 0o600)
    var file = node_file("front-notes", String('read_only_key_files = ["', ro, '"]\n'), cache=WRITES)
    var host = node_host(file)
    var service = start_service[RequestTask, HeldJob](file, host, RunFlags.none())
    var port = port_of(service.addresses()[0])
    var front = start_front(
        service,
        memory_upstreams(memory_endpoint(SharedInMemoryConditionalStore()), 1),
        FixedClock(NOW),
        host,
        fixture_build(),
    )
    var notes = front.notes()
    assert_equal(len(notes), 1)
    assert_equal(
        notes[0], "tierstore: server.read_only_key_files is not served by this release's S3 front; its keys are refused"
    )
    assert_equal(status_of(Client(port).send("PUT", "/build-cas/data/a", body="a")), "200 OK")
    _ = front^.stop(service)


def test_the_front_runs_a_thread_for_each_worker_and_each_answers() raises:
    """On a host of two CPUs the front runs two threads on its one socket,
    and requests on new connections are answered, whichever thread takes
    them. Catches: a socket served by no thread, or threads that each serve
    a socket of their own and leave this one."""
    var mem = SharedInMemoryConditionalStore()
    var file = node_file("front-threads", cache=WRITES)
    var host = node_host(file, cpus=2)
    var service = start_service[RequestTask, HeldJob](file, host, RunFlags.none())
    var port = port_of(service.addresses()[0])
    assert_equal(front_threads(service), 2)
    var front = start_front(
        service, memory_upstreams(memory_endpoint(mem), front_threads(service)), FixedClock(NOW), host, fixture_build()
    )
    assert_equal(front.threads(), 2)
    var client = Client(port)
    for i in range(8):
        assert_equal(status_of(client.send("PUT", String("/build-cas/data/", i), body="x")), "200 OK")
    assert_equal(len(mem.list_with_delimiter(Path.parse("data/")).objects), 8)
    var counts = front^.stop(service)
    assert_equal(counts, FrontCounts(8, 0))


def test_the_front_ends_with_the_drain_and_closes_its_sockets() raises:
    """A front that answered a request, then the service's drain: before the
    settle it still answers and its socket takes connections; after it, its
    threads end once their connections have, `join` counts what they
    answered, and the kernel refuses a connect. Catches: a front that
    serves past the drain, or one that ends with its sockets open."""
    var mem = SharedInMemoryConditionalStore()
    var file = node_file("front-drain", 'drain_lb_wait = "1s"\ndrain_deadline = "1m"\n', cache=WRITES)
    var host = node_host(file)
    var service = start_service[RequestTask, HeldJob](file, host, RunFlags.none())
    var port = port_of(service.addresses()[0])
    var front = start_front(
        service, memory_upstreams(memory_endpoint(mem), 1), FixedClock(NOW), host, fixture_build()
    )
    var client = Client(port)
    assert_equal(status_of(client.send("PUT", "/build-cas/data/a", body="a")), "200 OK")
    service.begin_drain(0)
    assert_false(Bool(service.drain_step(999 * MS)))
    assert_equal(status_of(client.send("GET", "/build-cas/data/a")), "200 OK")
    # The settle: no request is in flight, so the service's drain ends with it.
    assert_true(Bool(service.drain_step(1_000 * MS)))
    assert_true(connects(port))  # lent: open until the front's threads end
    var counts = front^.join(service)
    assert_equal(counts, FrontCounts(2, 0))
    assert_false(connects(port))


# The most waits of `_until_in_flight`, each at most `_WAIT_NS`: a bound
# against a hang, never a measure of time.
comptime _WAITS = 3_000
comptime _WAIT_NS: Int64 = 10_000_000


def _until_in_flight(gate: RequestGate, want: Int) raises:
    """Waits until the gate counts `want` requests; raises if that never
    comes within `_WAITS` reads."""
    for _ in range(_WAITS):
        var seen = gate.in_flight()
        if seen == want:
            return
        gate.wait_for_an_end(seen, _WAIT_NS)
    raise Error(String("the gate never counted ", want, " requests; it counts ", gate.in_flight()))


def test_a_request_in_the_handler_holds_the_drain_until_it_is_answered() raises:
    """A PUT whose body has not all come yet is in the front's handler: the
    service's gate counts it, and the settle leaves the drain going on, not
    ended, while it is there. Once the rest of its body comes it is
    answered 200 and stored, the gate counts none, and the drain ends with
    none cut. Catches: a handler that does not count its request on the
    service's gate, which lets a drain end, and the process stop, under a
    request still being served."""
    var mem = SharedInMemoryConditionalStore()
    var file = node_file("front-held", 'drain_lb_wait = "1s"\ndrain_deadline = "1m"\n', cache=WRITES)
    var host = node_host(file)
    var service = start_service[RequestTask, HeldJob](file, host, RunFlags.none())
    var port = port_of(service.addresses()[0])
    var gate = service.gate()
    var front = start_front(
        service, memory_upstreams(memory_endpoint(mem), 1), FixedClock(NOW), host, fixture_build()
    )
    var client = Client(port)
    var request = client.wire("PUT", "/build-cas/data/held", body="abc")
    var held = client.begin(request, len(request) - 2)  # the head and the first byte of the body
    _until_in_flight(gate, 1)
    service.begin_drain(0)
    assert_false(Bool(service.drain_step(1_000 * MS)))  # the settle, with the request in the handler
    assert_false(Bool(service.drain_step(2_000 * MS)))
    assert_equal(gate.in_flight(), 1)
    var rest = List[UInt8]()
    rest.extend(Span(request)[len(request) - 2 :])
    assert_equal(status_of(held^.finish(rest)), "200 OK")
    _until_in_flight(gate, 0)
    var drained = service.drain_step(2_000 * MS)
    assert_true(Bool(drained))
    assert_equal(drained.value(), Drained(0))
    assert_equal(front^.join(service), FrontCounts(1, 0))
    assert_equal(String(unsafe_from_utf8=Span(mem.get(Path.parse("data/held")))), "abc")


def main() raises:
    test_a_read_cache_node_is_refused_at_the_start_of_the_front()
    test_a_front_of_fewer_threads_than_sockets_is_refused()
    test_the_keys_the_front_does_not_serve_are_named_in_its_notes()
    test_the_front_runs_a_thread_for_each_worker_and_each_answers()
    test_the_front_ends_with_the_drain_and_closes_its_sockets()
    test_a_request_in_the_handler_holds_the_drain_until_it_is_answered()
