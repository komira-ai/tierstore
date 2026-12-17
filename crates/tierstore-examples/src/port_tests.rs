use std::net::{TcpListener, TcpStream};

use super::*;

/// The port `port` on `127.0.0.1`.
fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

/// Whether a bind of `addr` without `SO_REUSEADDR` is refused because its port is in use: what
/// another program's bind of a port it was given meets (the system's own pick of a port for a bind
/// of port 0 or a connection is stricter).
fn taken(addr: SocketAddr) -> bool {
    let socket = net::socket(AddressFamily::INET, SocketType::STREAM, None).unwrap();
    net::bind(&socket, &addr) == Err(rustix::io::Errno::ADDRINUSE)
}

/// Catches the old pick of a `${port:NAME}` (bind port 0, read the number, let the socket go
/// before the example's program starts), whose number another program could bind first: a lent
/// port is never 0, is held from another bind on the loopback, and a connection to it is refused
/// while nothing listens, as a client of a server not yet started expects.
#[test]
fn a_lent_port_is_held_from_other_binds_and_refuses_connections() {
    let lent = Lent::new().unwrap();
    assert_ne!(lent.port(), 0);
    assert!(taken(loopback(lent.port())), "another bind took the port");
    let refused = TcpStream::connect(loopback(lent.port())).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
}

/// Catches a lent port the example's program cannot bind, or one let go when that program stops:
/// a listener with `SO_REUSEADDR`, as `std`'s, binds it beside the holder and is connected to,
/// and the port is still held from other binds once the listener is closed.
#[test]
fn a_lent_port_is_bound_by_a_listener_and_held_after_it() {
    let lent = Lent::new().unwrap();
    let addr = loopback(lent.port());
    let listener = TcpListener::bind(addr).unwrap();
    TcpStream::connect(addr).unwrap();
    drop(listener);
    assert!(taken(addr), "the port was let go with the listener");
}

/// Catches two names given one number: ports lent at once differ.
#[test]
fn ports_lent_at_once_differ() {
    let (one, two) = (Lent::new().unwrap(), Lent::new().unwrap());
    assert_ne!(one.port(), two.port());
}
