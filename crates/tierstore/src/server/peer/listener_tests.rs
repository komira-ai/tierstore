//! The socket of the peer channel: two sockets of one process hold one address.

use super::bind_shared;

/// Asserts that a second socket binds the address the first holds (`SO_REUSEPORT`), that port 0
/// gives a port, and that a socket bound to an address in use by a plain listener is refused.
#[tokio::test]
async fn two_sockets_hold_one_address_and_a_plain_listener_blocks_it() {
    let any = "127.0.0.1:0".parse().unwrap();
    let first = bind_shared(any, 8).unwrap();
    let at = first.local_addr().unwrap();
    assert_ne!(at.port(), 0);
    let second = bind_shared(at, 8).unwrap();
    assert_eq!(second.local_addr().unwrap(), at);

    let plain = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = plain.local_addr().unwrap();
    assert!(
        bind_shared(taken, 8).is_err(),
        "a listener without the option holds it"
    );
}

/// Asserts that an IPv6 address binds for IPv6 only, when the system has one.
#[tokio::test]
async fn an_ipv6_address_binds_for_ipv6_only() {
    let any = "[::1]:0".parse().unwrap();
    match bind_shared(any, 8) {
        Ok(listener) => assert!(listener.local_addr().unwrap().is_ipv6()),
        // A system with no IPv6 loopback refuses the socket; the case it is for is not there.
        Err(why) => assert!(
            matches!(
                why.kind(),
                std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
            ),
            "{why}"
        ),
    }
}
