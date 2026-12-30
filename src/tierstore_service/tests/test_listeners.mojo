# =============================================================================
# test_listeners.mojo: the sockets of the S3 front, as the Rust release binds
# them. The cases are those of crates/tierstore/src/server/listen_tests.rs,
# under the same names, that need no accept loop or HTTP front (those come
# with step T5): every socket takes a connection; the drain stops every one;
# a set that cannot be bound is named and releases what it bound; a cache
# node serves each port on loopback too; a socket takes connections with the
# backlog given. Then the cases of this release's own reader of addresses.
#
# Every socket is on a loopback address (or a wildcard dialed through
# loopback) with port 0, or with the port of a socket the test holds. A case
# that binds 127.0.0.2 runs on Linux only, and says so where it is skipped.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from async_rt.runtime.tcp_stream import TcpListener
from tierstore_config import RunFlags, load_checked

from tierstore_service import Drained, Listeners, bind_set, start_service
from tierstore_service.testing import (
    HeldJob,
    RequestTask,
    connects_to,
    node_file,
    node_host,
    port_of,
    skipped_off_linux,
)

comptime MS: UInt64 = 1_000_000
comptime ALIAS_BE: UInt32 = UInt32(127) | (UInt32(2) << 24)
"""127.0.0.2 in network byte order."""


def _l(text: String) -> List[String]:
    """The addresses of `text`, separated by spaces."""
    var out = List[String]()
    for part in text.split(" "):
        out.append(String(part))
    return out^


def _joined(list: List[String]) -> String:
    return ", ".join(list)


def _refusal(addresses: List[String]) -> String:
    try:
        var listeners = Listeners.bind(addresses, Int32(4))
        _ = listeners^
    except e:
        return String(e)
    return String("bound")


def _wanted() -> List[String]:
    """IPv4 loopback, the IPv4 wildcard and IPv6 loopback, each on port 0:
    three sockets of a cache node, as bind_set adds no loopback beside them."""
    return _l("127.0.0.1:0 0.0.0.0:0 [0:0:0:0:0:0:0:1]:0")


def test_every_listener_serves() raises:
    """Every socket of the set takes a connection, and there are as many as
    were asked for, each with the port the kernel gave; the two IPv4 sockets
    on ports of their own (an IPv6 socket may share a number with one of
    them). (That each answers `/healthz` comes with the S3 front, T5.)
    Catches a set that binds only its first address."""
    var listeners = Listeners.bind(_wanted(), Int32(16))
    var bound = listeners.addresses()
    assert_equal(len(bound), 3)
    assert_true(port_of(bound[0]) != port_of(bound[1]))
    for at in bound:
        assert_true(port_of(at) != 0)
        assert_true(connects_to(at), String(at, " takes no connection"))
    listeners.close()


def test_the_drain_stops_every_listener() raises:
    """A service on the three addresses: each takes a connection; once the
    drain has ended, none does, and the service has no socket open. Catches
    a drain that closes only the first listener."""
    var file = node_file(
        "ls-drain",
        'drain_lb_wait = "1s"\ndrain_deadline = "1m"\nmax_concurrent_reads = 1\n',
        addresses='["127.0.0.1:0", "0.0.0.0:0", "[::1]:0"]',
    )
    var service = start_service[RequestTask, HeldJob](file, node_host(file), RunFlags.none())
    var bound = service.addresses()
    assert_equal(len(bound), 3)
    for at in bound:
        assert_true(connects_to(at), String(at, " takes no connection"))
    service.begin_drain(0)
    var ended = service.drain_step(1_000 * MS)
    assert_equal(ended.value(), Drained(0))
    assert_equal(len(service.addresses()), 0)
    for at in bound:
        assert_false(connects_to(at), String(at, " still takes connections"))
    _ = service^


def test_the_sockets_bound_before_a_failed_bind_are_released() raises:
    """The set `[free, busy]` fails on `busy`, and then `free` (127.0.0.2 on
    the port the test holds on 127.0.0.1) can be bound again. Catches a
    failed set that leaves its first sockets open."""
    if skipped_off_linux("test_the_sockets_bound_before_a_failed_bind_are_released"):
        return
    var held = TcpListener.bind_loopback(UInt16(0), Int32(1))
    var port = held.local_port()
    var free = String("127.0.0.2:", port)
    var busy = String("127.0.0.1:", port)
    var addresses = List[String]()
    addresses.append(free)
    addresses.append(busy)
    assert_equal(_refusal(addresses), String("binding ", busy, ": bind() failed"))
    var again = TcpListener.bind(ALIAS_BE, port, Int32(1))
    assert_equal(again.local_port(), port)
    _ = again^
    _ = held^


def test_an_address_that_cannot_be_bound_is_named_and_fails_the_set() raises:
    """A set of the IPv4 wildcard and an address another socket holds is
    refused naming the held one; the reuse of addresses (SO_REUSEADDR) does
    not let a second socket take the address of a first. Catches a refusal
    that names another address, or a set that binds past it."""
    var held = TcpListener.bind_loopback(UInt16(0), Int32(1))
    var busy = String("127.0.0.1:", held.local_port())
    var addresses = _l("0.0.0.0:0")
    addresses.append(busy)
    assert_equal(_refusal(addresses), String("binding ", busy, ": bind() failed"))
    _ = held^


def test_a_local_cache_adds_loopback_on_each_distinct_port_after_the_configured_addresses() raises:
    """127.0.0.1 on each distinct port, once, after the configured addresses;
    an address of another host or family names only its port. Catches a
    loopback socket added twice, or left out."""
    assert_equal(_joined(bind_set(_l("192.0.2.10:9300"))), "192.0.2.10:9300, 127.0.0.1:9300")
    assert_equal(
        _joined(bind_set(_l("192.0.2.10:9300 192.0.2.11:9300 192.0.2.10:9301"))),
        "192.0.2.10:9300, 192.0.2.11:9300, 192.0.2.10:9301, 127.0.0.1:9300, 127.0.0.1:9301",
    )
    assert_equal(
        _joined(bind_set(_l("[2001:db8:0:0:0:0:0:1]:9300 [0:0:0:0:0:0:0:0]:9301"))),
        "[2001:db8:0:0:0:0:0:1]:9300, [0:0:0:0:0:0:0:0]:9301, 127.0.0.1:9300, 127.0.0.1:9301",
    )


def test_a_port_with_loopback_or_the_wildcard_gets_nothing_added() raises:
    """A port that has 127.0.0.1 or 0.0.0.0 already gets nothing added, so no
    address is bound twice; the other ports of the list still get loopback.
    Catches loopback added beside the wildcard (its bind would fail)."""
    assert_equal(_joined(bind_set(_l("127.0.0.1:9300 192.0.2.10:9300"))), "127.0.0.1:9300, 192.0.2.10:9300")
    assert_equal(
        _joined(bind_set(_l("0.0.0.0:9300 [0:0:0:0:0:0:0:0]:9300"))),
        "0.0.0.0:9300, [0:0:0:0:0:0:0:0]:9300",
    )
    assert_equal(
        _joined(bind_set(_l("0.0.0.0:9300 192.0.2.10:9301"))),
        "0.0.0.0:9300, 192.0.2.10:9301, 127.0.0.1:9301",
    )
    assert_equal(_joined(bind_set(_l("127.0.0.1:9000"))), "127.0.0.1:9000")
    assert_equal(_joined(bind_set(_l("0.0.0.0:9000"))), "0.0.0.0:9000")


def test_a_loopback_bind_error_names_loopback_the_port_and_the_reason() raises:
    """A front on 127.0.0.2:P whose loopback socket, 127.0.0.1:P, another
    socket holds: the error says loopback, the address with its port and the
    system's reason. Catches the added socket named as if the file had asked
    for it."""
    if skipped_off_linux("test_a_loopback_bind_error_names_loopback_the_port_and_the_reason"):
        return
    var held = TcpListener.bind_loopback(UInt16(0), Int32(1))
    var port = held.local_port()
    assert_equal(
        _refusal(_l(String("127.0.0.2:", port))),
        String(
            "binding loopback 127.0.0.1:", port,
            ": bind() failed (a local cache is defined, so the S3 port is also served on loopback)",
        ),
    )
    _ = held^


def test_a_socket_bound_with_a_backlog_takes_connections() raises:
    """A socket bound with a backlog of 1 takes a connection, each socket of
    a set bound with 11 is bound, and the backlog a file gives none of is the
    Rust release's 1024. (That the queue is the length given is the kernel's
    to keep.) Catches a backlog that makes no listening socket."""
    var one = Listeners.bind(_l("127.0.0.1:0"), Int32(1))
    assert_true(connects_to(one.addresses()[0]))
    var two = Listeners.bind(_l("127.0.0.1:0 127.0.0.1:0"), Int32(11))
    assert_equal(two.count(), 2)
    var file = node_file("ls-backlog", "max_concurrent_reads = 1\n")
    var loaded = load_checked(file, node_host(file).facts, RunFlags.none())
    assert_equal(loaded.settings.number("server.listen_backlog"), UInt64(1024))
    _ = one^
    _ = two^


def test_the_sockets_are_bound_in_order_and_closed_together() raises:
    """An IPv6 loopback front on port 0, and the IPv4 loopback socket the
    cache node adds: two sockets with the ports the kernel gave, in that
    order; closing closes both, and a second close does nothing. Catches a
    port 0 reported as 0, and an IPv6 address bound as IPv4."""
    var listeners = Listeners.bind(_l("[0:0:0:0:0:0:0:1]:0"), Int32(4))
    assert_equal(listeners.count(), 2)
    var addresses = listeners.addresses()
    assert_equal(len(addresses), 2)
    assert_equal(String(addresses[0][byte=0:18]), "[0:0:0:0:0:0:0:1]:")
    assert_equal(String(addresses[1][byte=0:10]), "127.0.0.1:")
    for address in addresses:
        assert_equal(address.endswith(":0"), False)
    listeners.close()
    assert_equal(listeners.count(), 0)
    assert_equal(len(listeners.addresses()), 0)
    listeners.close()
    assert_equal(listeners.count(), 0)


def test_a_text_that_is_no_socket_address_is_refused_naming_it() raises:
    """A name, three parts, a part past 255, a port past 65535 or of six
    digits, no port, and IPv6 groups that are too few or not hex. Catches a
    text bound as some other address."""
    var texts = _l(
        "localhost:80 1.2.3:80 256.0.0.1:80 127.0.0.1:65536 127.0.0.1:123456 127.0.0.1 "
        "[0:0:0:0:0:0:1]:80 [0:0:0:0:0:0:0:g]:80 0:0:0:0:0:0:0:1]:80"
    )
    assert_equal(len(texts), 9)
    for text in texts:
        assert_equal(_refusal(_l(text)), String("binding ", text, ": not a socket address"))


def test_an_ipv6_address_with_hex_groups_is_read_and_refused_at_bind() raises:
    """An address of the documentation prefix, whose groups have the hex
    digits a to f, is read as an address and refused by the kernel (no
    interface holds it), not refused as text. Catches hex groups read as
    no address."""
    assert_equal(
        _refusal(_l("[2001:db8:0:0:0:0:0:abcd]:0")),
        "binding [2001:db8:0:0:0:0:0:abcd]:0: bind() failed",
    )


def main() raises:
    test_every_listener_serves()
    test_the_drain_stops_every_listener()
    test_the_sockets_bound_before_a_failed_bind_are_released()
    test_an_address_that_cannot_be_bound_is_named_and_fails_the_set()
    test_a_local_cache_adds_loopback_on_each_distinct_port_after_the_configured_addresses()
    test_a_port_with_loopback_or_the_wildcard_gets_nothing_added()
    test_a_loopback_bind_error_names_loopback_the_port_and_the_reason()
    test_a_socket_bound_with_a_backlog_takes_connections()
    test_the_sockets_are_bound_in_order_and_closed_together()
    test_a_text_that_is_no_socket_address_is_refused_naming_it()
    test_an_ipv6_address_with_hex_groups_is_read_and_refused_at_bind()
