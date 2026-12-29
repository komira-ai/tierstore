# =============================================================================
# test_listeners.mojo: the sockets of the S3 front, as the Rust release binds
# them (crates/tierstore/src/server/listen_tests.rs): a cache node serves its
# port on loopback too; the sockets are bound in order, with the port the
# kernel gives for port 0; closing them closes every one.
#
# Every socket is on a loopback address with port 0, or a port the test holds.
# =============================================================================

from std.testing import assert_equal

from tierstore_service import Listeners, bind_set


def _list(a: String, b: String = "", c: String = "") -> List[String]:
    var out = List[String]()
    for text in [a, b, c]:
        if text.byte_length() > 0:
            out.append(text)
    return out^


def _joined(list: List[String]) -> String:
    return ", ".join(list)


def _refusal(address: String) -> String:
    try:
        var listeners = Listeners.bind(_list(address), Int32(4))
        _ = listeners^
    except e:
        return String(e)
    return String("bound")


def test_a_cache_node_serves_each_port_on_loopback_too() raises:
    """127.0.0.1 on each configured port, once, after the configured
    addresses, unless the port has 127.0.0.1 or 0.0.0.0 already; an IPv6
    address's port too. Catches a loopback socket added twice, added beside
    the wildcard (the bind would fail), or left out."""
    assert_equal(_joined(bind_set(_list("10.0.0.5:9000"))), _joined(_list("10.0.0.5:9000", "127.0.0.1:9000")))
    assert_equal(_joined(bind_set(_list("127.0.0.1:9000"))), _joined(_list("127.0.0.1:9000")))
    assert_equal(_joined(bind_set(_list("0.0.0.0:9000"))), _joined(_list("0.0.0.0:9000")))
    var three = _list("10.0.0.5:9000", "10.0.0.6:9001", "10.0.0.7:9000")
    var expected = three.copy()
    expected.append("127.0.0.1:9000")
    expected.append("127.0.0.1:9001")
    assert_equal(_joined(bind_set(three)), _joined(expected))
    assert_equal(
        _joined(bind_set(_list("[0:0:0:0:0:0:0:1]:9000"))),
        _joined(_list("[0:0:0:0:0:0:0:1]:9000", "127.0.0.1:9000")),
    )


def test_the_sockets_are_bound_in_order_and_closed_together() raises:
    """An IPv6 loopback front on port 0, and the IPv4 loopback socket the
    cache node adds: two sockets with the ports the kernel gave, in that
    order; closing closes both, and a second close does nothing. Catches a
    port 0 reported as 0, and an IPv6 address bound as IPv4."""
    var listeners = Listeners.bind(_list("[0:0:0:0:0:0:0:1]:0"), Int32(4))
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
    var texts = String(
        "localhost:80 1.2.3:80 256.0.0.1:80 127.0.0.1:65536 127.0.0.1:123456 127.0.0.1 "
        "[0:0:0:0:0:0:1]:80 [0:0:0:0:0:0:0:g]:80 0:0:0:0:0:0:0:1]:80"
    ).split(" ")
    assert_equal(len(texts), 9)
    for text in texts:
        assert_equal(_refusal(String(text)), String("binding ", text, ": not a socket address"))


def test_an_ipv6_address_with_hex_groups_is_read_and_refused_at_bind() raises:
    """An address of the documentation prefix, whose groups have the hex
    digits a to f, is read as an address and refused by the kernel (no
    interface holds it), not refused as text. Catches hex groups read as
    no address."""
    assert_equal(
        _refusal("[2001:db8:0:0:0:0:0:abcd]:0"),
        "binding [2001:db8:0:0:0:0:0:abcd]:0: bind() failed",
    )


def main() raises:
    test_a_cache_node_serves_each_port_on_loopback_too()
    test_the_sockets_are_bound_in_order_and_closed_together()
    test_a_text_that_is_no_socket_address_is_refused_naming_it()
    test_an_ipv6_address_with_hex_groups_is_read_and_refused_at_bind()
