use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};

use super::*;

/// The port `port` on `127.0.0.1`.
fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, port))
}

/// Whether a bind of `addr` without `SO_REUSEADDR` is refused because its port is in use: what
/// another program's bind of a port it was given, or the system's pick of a port for a bind of
/// port 0 or a connection, which is stricter, meets.
fn taken(addr: SocketAddr) -> bool {
    let socket = net::socket(AddressFamily::INET, SocketType::STREAM, None).unwrap();
    net::bind(&socket, &addr) == Err(rustix::io::Errno::ADDRINUSE)
}

/// Catches the old pick of a port (bind port 0, read the number, let the socket go), whose number
/// another program could bind before the node or the SeaweedFS did: a lent port is never 0, is
/// held on the loopback and on the wildcard address, and a connection to it is refused while
/// nothing listens on it.
#[test]
fn a_lent_port_is_held_from_other_binds_and_refuses_connections() {
    let lent = Lent::new().unwrap();
    assert_ne!(lent.port(), 0);
    assert!(taken(loopback(lent.port())), "another bind took the port");
    assert!(
        taken(SocketAddr::from((Ipv4Addr::UNSPECIFIED, lent.port()))),
        "another bind of the wildcard took the port"
    );
    let refused = TcpStream::connect(loopback(lent.port())).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
}

/// Catches a lent port the program it is lent to cannot bind, or one let go when that program
/// stops: a listener with `SO_REUSEADDR`, as `std`'s, binds it beside the holder and is connected
/// to, and the port is still held from other binds once the listener is closed. (The listener is
/// not bound a second time here: a child another test of this binary is starting may hold a copy
/// of the first one between its `fork` and its `exec`.)
#[test]
fn a_lent_port_is_bound_by_a_listener_and_held_after_it() {
    let lent = Lent::new().unwrap();
    let addr = loopback(lent.port());
    let listener = TcpListener::bind(addr).unwrap();
    TcpStream::connect(addr).unwrap();
    assert!(
        TcpListener::bind(addr).is_err(),
        "two listeners on one port"
    );
    drop(listener);
    assert!(taken(addr), "the port was let go with the listener");
}

/// Catches a port lent twice, to two programs that would then both bind it: a port held by a lent
/// port, or bound by a listener, is not lent again, and the error names the port.
#[test]
fn a_held_port_is_not_lent_again() {
    let lent = Lent::new().unwrap();
    let port = lent.port();
    let again = Lent::at(port).unwrap_err();
    assert_eq!(
        again,
        format!("holding loopback port {port}: Address already in use (os error 98)")
    );
    let bound = TcpListener::bind(loopback(0)).unwrap();
    let busy = bound.local_addr().unwrap().port();
    assert!(Lent::at(busy).is_err(), "a port a listener has was lent");
}
