//! The loopback ports of `${port:NAME}`, held for the programs of the example that bind them.
//!
//! A port picked by binding port 0 and letting the socket go is free again at once: another
//! program's bind of port 0, or a connection's source port, may take it before the example's
//! program (a compiler cache's server, say) binds it, and that program then fails with "address
//! in use". So the runner holds each number it picks, by a [`Lent`], until the run has ended.
//!
//! - Linux: a TCP socket bound to the wildcard address `0.0.0.0`, that never listens, holds the
//!   number. Linux counts any socket bound to a port as a conflict when it picks a port for a bind
//!   of port 0 or for a connection's source port, on every address of the host, so neither takes
//!   it. The socket sets `SO_REUSEADDR`, so a listener that binds the number with `SO_REUSEADDR`
//!   (as Rust's `std`, tokio and Go's listeners do) is let through beside it, as often as the
//!   program is started again. While nothing listens a connection to the port is refused, as the
//!   program's clients expect of a server that is not started yet.
//! - macOS: a socket bound there that does not listen drops a connection to its port without a
//!   reset, so a client waits out its whole timeout where it expects "refused". So the number is
//!   held on `127.0.0.1` by a socket connected to a peer socket of this process (a listener on a
//!   port of its own, whose accepted connection is kept): a connected socket is found only under
//!   its full address pair, so a connection from anyone else is refused, and the port stays owned
//!   (the kernel does not pick it for a bind of port 0 or a connection's source port). A listener
//!   that binds the number on `127.0.0.1` with `SO_REUSEADDR` is let through beside it.

use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::OwnedFd;

use rustix::net::{self, AddressFamily, SocketType};

/// A loopback port held for a program that binds it by itself (module docs), for as long as this
/// value lives.
#[derive(Debug)]
pub(crate) struct Lent {
    // Held for its lifetime only.
    _socket: OwnedFd,
    // The accepted end of the holder's connection, on macOS; kept so that it stays connected.
    _peer: Option<OwnedFd>,
    port: u16,
}

impl Lent {
    /// Holds a port the system picks.
    ///
    /// # Errors
    /// A socket call failed.
    pub(crate) fn new() -> std::io::Result<Self> {
        let (socket, peer) = holder()?;
        let port = local_port(&socket)?;
        Ok(Self {
            _socket: socket,
            _peer: peer,
            port,
        })
    }

    /// The port number.
    pub(crate) fn port(&self) -> u16 {
        self.port
    }
}

/// The socket that holds a port on Linux: bound to the wildcard address with `SO_REUSEADDR`, never
/// listening.
#[cfg(target_os = "linux")]
fn holder() -> std::io::Result<(OwnedFd, Option<OwnedFd>)> {
    let socket = net::socket(AddressFamily::INET, SocketType::STREAM, None)?;
    net::sockopt::set_socket_reuseaddr(&socket, true)?;
    net::bind(&socket, &SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))?;
    Ok((socket, None))
}

/// The socket that holds a port elsewhere: bound to `127.0.0.1` and connected to a peer socket of
/// this process, and the accepted end of that connection.
#[cfg(not(target_os = "linux"))]
fn holder() -> std::io::Result<(OwnedFd, Option<OwnedFd>)> {
    let loopback = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let socket = net::socket(AddressFamily::INET, SocketType::STREAM, None)?;
    net::bind(&socket, &loopback(0))?;
    // A listener on a port of its own, used for this one connection and then closed.
    let listener = net::socket(AddressFamily::INET, SocketType::STREAM, None)?;
    net::bind(&listener, &loopback(0))?;
    net::listen(&listener, 1)?;
    net::connect(&socket, &loopback(local_port(&listener)?))?;
    let peer = net::accept(&listener)?;
    Ok((socket, Some(peer)))
}

/// The port `socket` is bound to.
fn local_port(socket: &OwnedFd) -> std::io::Result<u16> {
    let bound = net::getsockname(socket)?;
    Ok(SocketAddr::try_from(bound)?.port())
}

#[cfg(test)]
#[path = "port_tests.rs"]
mod tests;
