//! Loopback ports for tests: ports nothing listens on, and ports a server is to bind
//! later, without the window between "probed free" and "bound" that a socket bound to
//! `127.0.0.1:0` and dropped leaves open.
//!
//! In that window another test binding `127.0.0.1:0`, or a connection's source port,
//! takes the number. A test that wants a dead port then reaches the thief (a TLS
//! server answering where "connection refused" was expected), and a server that is
//! to bind the number later fails with "Address already in use".
//!
//! - [`dead_addr`]: an address on which connecting is refused, for as long as the test
//!   binary runs.
//! - [`Reserved`]: a port held until the test is ready, and then turned into the
//!   listener (no second bind, so nothing can come between).
//! - [`Lent`]: a port for code that binds it by itself (a server given the address in
//!   its settings, a child process), as often as it likes: held from every bind of
//!   port 0 for as long as the value lives, and still bound by a listener that sets
//!   `SO_REUSEADDR`, as `std`, tokio, tierstore's own listeners and Go's do.
//!
//! A listener that is dropped is closed only once no child holds a copy of it: a child
//! another thread is starting holds every descriptor of the process from its `fork` to its
//! `exec`. So a test that binds an address again after it dropped the listener on it lets
//! the listener live under [`crate::forks::one_at_a_time`], under which
//! [`crate::reaped::spawn`] forks.
//!
//! # What holds a port and refuses
//!
//! - Linux: a TCP socket that is bound and not listening owns its port (a second
//!   `bind` fails with `EADDRINUSE`; neither this module nor `std` sets
//!   `SO_REUSEADDR` on the held one) and a connection attempt to it is answered with a
//!   reset: `connect` fails with "connection refused".
//! - macOS: that socket owns its port too, but a SYN that finds it is dropped without
//!   a reset (the socket is in the lookup tables in state CLOSED, and the stack drops
//!   segments for a CLOSED socket), so `connect` waits out its whole timeout and
//!   fails with "timed out". So the held socket is also connected, to a peer socket of
//!   this process (a listener on a port of its own, whose accepted connection is
//!   kept): a connected socket is found only under its full address pair, so a SYN
//!   from anyone else finds no socket, is answered with a reset, and the port stays
//!   owned: the kernel skips a port that is in use when it picks one (a bind of
//!   port 0, a connection's source port), and a bind without `SO_REUSEADDR` fails
//!   with `EADDRINUSE`. A bind of exactly that number *with* `SO_REUSEADDR` (what
//!   `std` does) succeeds on macOS, so a test that probes by hand uses [`is_taken`].
//!   (Connecting the socket to its own address, which would need no peer, is
//!   refused by macOS with `EINVAL`.) A connected socket cannot listen, so
//!   [`Reserved::listen`] binds the listener beside it, with `SO_REUSEADDR`, and only
//!   then drops it and its peer: the port is never free in between (on Linux the
//!   socket itself listens).
//!
//! # How a lent port is held
//!
//! - Linux: by a socket bound to the wildcard address `0.0.0.0` (and one on `[::]`, for
//!   IPv6 only), with `SO_REUSEADDR`, that never listens. A bind of port 0 and a
//!   connection's source port count any socket bound to a port as a conflict, so they
//!   skip it, on every address of the host; a bind of exactly that number with
//!   `SO_REUSEADDR`, on the wildcard or on any one address, is let through beside a
//!   socket with `SO_REUSEADDR` that does not listen, and may listen. Nothing listens
//!   on the holder, so a connection to the port while no listener is bound is refused.
//! - macOS: by the connected sockets of a [`Reserved`] (on `127.0.0.1` and `::1`), which
//!   a bind with `SO_REUSEADDR` passes, as said above.
//!
//! The tests below prove the behaviour on the platform they run on, macOS included.

use std::fmt::Display;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::os::fd::OwnedFd;
use std::sync::{Mutex, PoisonError};

use rustix::net::{self, AddressFamily, SocketType};

/// A loopback port held by a socket that owns it and refuses connections to it (bound
/// and not listening on Linux; also connected to a peer on macOS, see the module docs).
///
/// The IPv4 loopback port is held; the same port number on `::1` is held too when the
/// host has IPv6 loopback and the number is free there (best effort: a test that
/// dials `::1` with this number then gets "refused" as well).
#[derive(Debug)]
pub struct Reserved {
    v4: Held,
    // Held for its lifetime only.
    _v6: Option<Held>,
    port: u16,
}

impl Reserved {
    /// Holds a fresh port on `127.0.0.1` (and the same number on `::1` if possible).
    ///
    /// # Panics
    /// If the socket cannot be made or bound: a test cannot go on without a port.
    #[must_use]
    pub fn new() -> Self {
        let v4 = new_v4();
        let port = local_port(&v4.fd);
        let v6 = held_socket(SocketAddr::from((Ipv6Addr::LOCALHOST, port))).ok();
        Self { v4, _v6: v6, port }
    }

    /// The port number.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The held address on `127.0.0.1`.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, self.port))
    }

    /// Starts listening on the held socket itself: the port was never free between
    /// "refused" and "accepting".
    ///
    /// # Panics
    /// If `listen` fails.
    #[must_use]
    pub fn listen(self) -> TcpListener {
        #[cfg(target_os = "linux")]
        let fd = self.v4.fd;
        #[cfg(not(target_os = "linux"))]
        let fd = {
            // A connected socket cannot listen: the listener is bound beside it (a bind with
            // SO_REUSEADDR passes a connected owner), and only then are it and its peer
            // released, so the port is never free in between.
            let addr = self.addr();
            let fd = must(
                net::socket(AddressFamily::INET, SocketType::STREAM, None),
                "socket",
            );
            must(net::sockopt::set_socket_reuseaddr(&fd, true), "reuseaddr");
            must(net::bind(&fd, &addr), "bind the held port");
            drop(self.v4);
            fd
        };
        must(net::listen(&fd, 128), "listen");
        TcpListener::from(fd)
    }
}

/// The IPv4 half of a new [`Reserved`]: a free number on `127.0.0.1`, held.
fn new_v4() -> Held {
    must(
        held_socket(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))),
        "bind a loopback socket",
    )
}

impl Default for Reserved {
    fn default() -> Self {
        Self::new()
    }
}

/// A loopback port lent to code that binds it by itself: no bind of port 0 and no
/// connection's source port takes it while this value lives, and a listener that sets
/// `SO_REUSEADDR` binds it, as often as it is started again (see the module docs).
///
/// On Linux the number is held on every address of the host, so a server may bind it on
/// `127.0.0.1`, on another address of `127.0.0.0/8` or on the wildcard; the IPv6 side is
/// held too when the number is free there (best effort, as for [`Reserved`]). On macOS
/// it is held on `127.0.0.1` and, best effort, `::1`.
#[derive(Debug)]
pub struct Lent {
    // Held for its lifetime only.
    _v4: Held,
    _v6: Option<Held>,
    port: u16,
}

impl Lent {
    /// Holds a fresh port for code that will bind it by itself.
    ///
    /// # Panics
    /// If the socket cannot be made or bound: a test cannot go on without a port.
    #[must_use]
    pub fn new() -> Self {
        let v4 = must(
            lent_socket(SocketAddr::from((LENT_V4, 0))),
            "bind a lent port",
        );
        let port = local_port(&v4.fd);
        let v6 = lent_socket(SocketAddr::from((LENT_V6, port))).ok();
        Self {
            _v4: v4,
            _v6: v6,
            port,
        }
    }

    /// The port number.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The port on `127.0.0.1`.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, self.port))
    }
}

impl Default for Lent {
    fn default() -> Self {
        Self::new()
    }
}

/// The IPv4 address a lent port is held on: the wildcard, which every address of the host
/// conflicts with when the kernel picks a port.
#[cfg(target_os = "linux")]
const LENT_V4: Ipv4Addr = Ipv4Addr::UNSPECIFIED;

/// The IPv6 address a lent port is held on: the wildcard, for IPv6 only.
#[cfg(target_os = "linux")]
const LENT_V6: Ipv6Addr = Ipv6Addr::UNSPECIFIED;

/// The IPv4 address a lent port is held on: the one a [`Reserved`] holds.
#[cfg(not(target_os = "linux"))]
const LENT_V4: Ipv4Addr = Ipv4Addr::LOCALHOST;

/// The IPv6 address a lent port is held on: the one a [`Reserved`] holds.
#[cfg(not(target_os = "linux"))]
const LENT_V6: Ipv6Addr = Ipv6Addr::LOCALHOST;

/// The socket that holds a lent `addr` on Linux: bound with `SO_REUSEADDR` (and
/// `IPV6_V6ONLY` for IPv6, so the two families are held apart) and never listening.
#[cfg(target_os = "linux")]
fn lent_socket(addr: SocketAddr) -> rustix::io::Result<Held> {
    let family = if addr.is_ipv4() {
        AddressFamily::INET
    } else {
        AddressFamily::INET6
    };
    let fd = net::socket(family, SocketType::STREAM, None)?;
    net::sockopt::set_socket_reuseaddr(&fd, true)?;
    if addr.is_ipv6() {
        net::sockopt::set_ipv6_v6only(&fd, true)?;
    }
    net::bind(&fd, &addr)?;
    Ok(Held { fd, _peer: None })
}

/// The socket that holds a lent `addr` elsewhere: the connected one of a [`Reserved`].
#[cfg(not(target_os = "linux"))]
fn lent_socket(addr: SocketAddr) -> rustix::io::Result<Held> {
    connected_socket(addr)
}

/// A socket bound to `addr`, never listening and without `SO_REUSEADDR`.
fn bound_socket(addr: SocketAddr) -> rustix::io::Result<OwnedFd> {
    let family = if addr.is_ipv4() {
        AddressFamily::INET
    } else {
        AddressFamily::INET6
    };
    let fd = net::socket(family, SocketType::STREAM, None)?;
    net::bind(&fd, &addr)?;
    Ok(fd)
}

/// A held port: the socket that owns it and, on macOS, the accepted end of the
/// connection it was made with, kept open so that connection stays established.
#[derive(Debug)]
struct Held {
    fd: OwnedFd,
    _peer: Option<OwnedFd>,
}

/// A socket that owns `addr` and refuses connections to it on every platform: bound
/// and connected to a peer socket of this process (see the module docs for why macOS
/// needs that). The held port of a [`Reserved`] on macOS uses it; Linux tests it too.
#[cfg(any(not(target_os = "linux"), test))]
fn connected_socket(addr: SocketAddr) -> rustix::io::Result<Held> {
    let fd = bound_socket(addr)?;
    // A listener on a port of its own, used for this one connection and then closed.
    let listener = bound_socket(SocketAddr::new(addr.ip(), 0))?;
    net::listen(&listener, 1)?;
    net::connect(&fd, &SocketAddr::new(addr.ip(), local_port(&listener)))?;
    let peer = net::accept(&listener)?;
    Ok(Held {
        fd,
        _peer: Some(peer),
    })
}

/// The socket that holds `addr`: bound only, on Linux.
#[cfg(target_os = "linux")]
fn held_socket(addr: SocketAddr) -> rustix::io::Result<Held> {
    Ok(Held {
        fd: bound_socket(addr)?,
        _peer: None,
    })
}

/// The socket that holds `addr`: connected to a peer, elsewhere.
#[cfg(not(target_os = "linux"))]
fn held_socket(addr: SocketAddr) -> rustix::io::Result<Held> {
    connected_socket(addr)
}

/// The value of a socket call that fails only when the host has no socket to give. These
/// helpers are for tests, which stop with the call and the reason, as a failed assertion
/// does; the public functions that use it say so under `# Panics`.
fn must<T, E: Display>(done: Result<T, E>, what: &str) -> T {
    match done {
        Ok(value) => value,
        Err(error) => panic!("{what}: {error}"),
    }
}

fn local_port(fd: &OwnedFd) -> u16 {
    let addr = must(net::getsockname(fd), "getsockname");
    must(SocketAddr::try_from(addr), "an inet address").port()
}

/// Whether another socket cannot bind `addr` because its port is owned: the check the
/// tests of held ports make instead of binding by hand.
///
/// On Linux the other socket sets `SO_REUSEADDR`, as `std` does (the strictest thief).
/// On macOS a socket with `SO_REUSEADDR` can bind a port whose owner is a connected
/// socket (the owner of a [`Reserved`] there), so the check is a bind without it,
/// which fails with `EADDRINUSE`; what keeps the other binders away on macOS is that
/// the kernel does not give an owned port to a bind of port 0 or to a connection's
/// source port. A [`Lent`] port is not taken by this check on Linux: a bind with
/// `SO_REUSEADDR` is the one it lets through.
#[must_use]
pub fn is_taken(addr: SocketAddr) -> bool {
    cannot_bind(addr)
}

#[cfg(target_os = "linux")]
fn cannot_bind(addr: SocketAddr) -> bool {
    TcpListener::bind(addr).is_err()
}

#[cfg(not(target_os = "linux"))]
fn cannot_bind(addr: SocketAddr) -> bool {
    matches!(bound_socket(addr), Err(rustix::io::Errno::ADDRINUSE))
}

/// An address on `127.0.0.1` on which connecting is refused until the test binary
/// exits: its port is held by a socket kept in a process-wide list. See the module
/// docs for why that port is dead and cannot be taken.
///
/// # Panics
/// If no socket can be bound.
#[must_use]
pub fn dead_addr() -> SocketAddr {
    static HELD: Mutex<Vec<Reserved>> = Mutex::new(Vec::new());
    let held = Reserved::new();
    let addr = held.addr();
    HELD.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(held);
    addr
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reaped::spawn_after;
    use std::io::{self, Read as _, Write as _};
    use std::net::TcpStream;
    use std::process::Command;

    /// Catches a held port that can be taken (the old probe-and-drop helper: the
    /// thief binds `127.0.0.1:port` and the "dead" port answers), and a held port
    /// that accepts connections (a listening socket would). Both on the same socket.
    #[test]
    fn a_held_port_cannot_be_taken_and_refuses_connections() {
        let held = Reserved::new();
        assert!(is_taken(held.addr()), "a thief took the held port");
        let err = TcpStream::connect(held.addr()).expect_err("refused");
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionRefused, "{err}");
    }

    /// Catches a `listen` that rebinds (a window for a thief) or loses the port: the
    /// listener answers on the very address that was refused, and a thief that tried
    /// in between failed.
    #[test]
    fn a_held_port_becomes_the_listener_on_the_same_address() {
        let held = Reserved::new();
        let addr = held.addr();
        assert!(is_taken(addr), "a thief took the port");
        assert!(TcpStream::connect(addr).is_err());
        let listener = held.listen();
        assert_eq!(listener.local_addr().expect("addr"), addr);
        TcpStream::connect(addr).expect("accepted");
    }

    /// Asserts that a socket call that fails stops the test with the call's name and the
    /// reason, and that one that succeeds gives its value.
    #[test]
    #[should_panic(expected = "bind the held port: address in use")]
    fn a_failed_socket_call_panics_with_its_name_and_reason() {
        assert_eq!(must(Ok::<u8, String>(3), "fine"), 3);
        must(Err::<u8, _>("address in use"), "bind the held port");
    }

    /// Catches a `Default` that does not hold a port (the same as `new`): the default
    /// value owns a port nobody else can bind and that refuses connections.
    #[test]
    fn the_default_value_holds_a_port() {
        let held = Reserved::default();
        assert_ne!(held.port(), 0);
        assert!(is_taken(held.addr()), "a thief took it");
        let err = TcpStream::connect(held.addr()).expect_err("refused");
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionRefused, "{err}");
    }

    /// Catches `dead_addr` handing out a number it did not keep: it stays taken after
    /// the call returns, and two calls differ.
    #[test]
    fn a_dead_address_stays_dead_and_distinct() {
        let (a, b) = (dead_addr(), dead_addr());
        assert_ne!(a, b);
        for addr in [a, b] {
            assert!(is_taken(addr), "{addr} was taken");
            assert!(TcpStream::connect(addr).is_err(), "{addr} answered");
        }
    }

    /// Catches a connected holder (the macOS one, run here too) that can be taken or
    /// that does not refuse: same assertions as for the Linux holder.
    #[test]
    fn a_connected_socket_holds_its_port_and_refuses() {
        let held = connected_socket(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .expect("connect to a peer");
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, local_port(&held.fd)));
        assert!(is_taken(addr), "a thief took the port");
        let err = TcpStream::connect(addr).expect_err("refused");
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionRefused, "{err}");
        drop(held);
    }

    /// Whether a bind of `addr` without `SO_REUSEADDR` is refused because the port is in
    /// use: what a lent port must refuse (a bind with it is let through, by design).
    fn held_from_others(addr: SocketAddr) -> bool {
        matches!(bound_socket(addr), Err(rustix::io::Errno::ADDRINUSE))
    }

    /// Catches a lent port that the kernel could hand to another bind (a bind of the
    /// number without `SO_REUSEADDR`, which the kernel's own choice of a port is stricter
    /// than, fails while it is lent), one that answers while nothing listens, and one
    /// that a listener with `SO_REUSEADDR` cannot bind, or cannot bind again after the
    /// last one was closed: twice a listener binds it and is connected to, a second
    /// listener on it is refused, and once it is closed the port is still held. Each
    /// listener lives under the fork lock, so no child another test of this binary starts
    /// holds a copy of it once it is dropped (see the test below).
    #[test]
    fn a_lent_port_is_held_and_bound_again_by_each_listener() {
        let lent = Lent::new();
        let addr = lent.addr();
        assert_eq!(addr.port(), lent.port());
        assert!(held_from_others(addr), "a thief took the lent port");
        let err = TcpStream::connect(addr).expect_err("refused");
        assert_eq!(err.kind(), std::io::ErrorKind::ConnectionRefused, "{err}");
        for _ in 0..2 {
            crate::forks::one_at_a_time(|| {
                let listener = TcpListener::bind(addr).expect("a listener on the lent port");
                TcpStream::connect(addr).expect("queued for the listener");
                assert!(
                    TcpListener::bind(addr).is_err(),
                    "two listeners on one port"
                );
                drop(listener);
            });
            assert!(
                held_from_others(addr),
                "the port was let go with the listener"
            );
        }
    }

    /// The cause of a listener that is dropped and still bound: a child another thread is
    /// starting, held between `fork` and `exec` (its first step writes to one pipe and waits
    /// on another), holds a copy of every descriptor of the process, the listener's too, so
    /// the listener still listens after the test dropped it and a listener on its address is
    /// refused with "address in use", on Linux as on macOS. Hence the fork lock that a test
    /// which binds an address again holds while it lets its listener go.
    #[test]
    fn a_listener_a_child_holds_between_fork_and_exec_is_still_bound() {
        let lent = Lent::new();
        let listener = TcpListener::bind(lent.addr()).expect("a listener on the lent port");
        let (mut forked, forked_in_child) = io::pipe().expect("a pipe");
        let (go_in_child, mut go) = io::pipe().expect("a pipe");
        let first = move || {
            (&forked_in_child).write_all(b"f")?;
            (&go_in_child).read_exact(&mut [0])
        };
        // The thread that forks waits for the child too: on Linux the child dies with it.
        let starting = std::thread::spawn(move || {
            spawn_after(&mut Command::new("true"), 3, first).and_then(|mut child| child.wait())
        });
        forked
            .read_exact(&mut [0])
            .expect("the child is between fork and exec");
        drop(listener);
        let again = TcpListener::bind(lent.addr());
        go.write_all(b"g").expect("let the child go");
        let exited = starting.join().expect("the spawning thread");
        assert!(exited.expect("spawn and wait").success());
        let err = again.expect_err("the child's copy keeps the listener");
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse, "{err}");
    }

    /// Catches a lent port held on `127.0.0.1` alone (Linux, where all of
    /// `127.0.0.0/8` is the host's): it is held on another loopback address too, and
    /// listeners bind it there and on `127.0.0.1` at once.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_lent_port_is_held_on_every_loopback_address() {
        let lent = Lent::default();
        let beside = SocketAddr::from(([127, 0, 0, 2], lent.port()));
        assert!(
            held_from_others(beside),
            "a thief took the lent port beside loopback"
        );
        let there = TcpListener::bind(beside).expect("a listener beside loopback");
        let here = TcpListener::bind(lent.addr()).expect("and one on 127.0.0.1");
        TcpStream::connect(beside).expect("queued beside loopback");
        TcpStream::connect(lent.addr()).expect("queued on 127.0.0.1");
        drop((there, here));
    }

    /// Catches a lent port held on IPv4 alone, or held on IPv6 for both families (Linux):
    /// a bind of the number on `[::1]` without `SO_REUSEADDR` (which only an IPv6 holder
    /// conflicts with) is refused, and a listener with it binds `[::1]` on the number
    /// beside one on `0.0.0.0`. It needs IPv6
    /// loopback, which the hosts that run this crate's tests have (ci.yml's runners; the
    /// farm does not run them, see Cargo.toml).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_lent_port_is_held_on_ipv6_apart_from_ipv4() {
        let lent = Lent::new();
        let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, lent.port()));
        assert!(held_from_others(v6), "the lent port is not held on IPv6");
        let v4 = TcpListener::bind((Ipv4Addr::UNSPECIFIED, lent.port())).expect("IPv4");
        let one = TcpListener::bind(v6).expect("IPv6");
        drop((v4, one));
    }
}
