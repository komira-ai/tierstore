//! Loopback ports held for the programs the rig starts: a node whose S3 front is to listen on a
//! port the node file names, and the servers of a SeaweedFS.
//!
//! A number such a program binds by itself is picked by the rig before the program starts. A port
//! picked by binding port 0 and letting the socket go is free again at once: another program's
//! bind of port 0, or a connection's source port, may take it before the program binds it, and
//! the program then fails with "address in use". So the rig holds each number it picks, by a
//! [`Lent`], for as long as the programs that bind it run.
//!
//! A [`Lent`] port is held by a TCP socket bound to the wildcard address `0.0.0.0` that never
//! listens. Linux counts any socket bound to a port as a conflict when it picks a port for a
//! bind of port 0 or for a connection's source port, on every address of the host, so neither
//! takes it. The socket is bound without `SO_REUSEADDR`, so the bind fails while any other socket
//! holds the number (a lent port is the rig's alone), and then sets it: a listener that binds
//! that number with `SO_REUSEADDR` (as tierstore's own listeners, Rust's `std` and tokio, and
//! Go's do) is let through beside a socket with `SO_REUSEADDR` that does not listen, as often as
//! it is started again. While nothing listens a connection to the port is refused.

use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::OwnedFd;

use rustix::net::{self, AddressFamily, SocketType};

/// A loopback port held for a program that binds it by itself (module docs), for as long as
/// this value lives.
#[derive(Debug)]
pub(crate) struct Lent {
    // Held for its lifetime only.
    _socket: OwnedFd,
    port: u16,
}

impl Lent {
    /// Holds a port the system picks.
    ///
    /// # Errors
    /// The socket cannot be made or bound.
    pub(crate) fn new() -> Result<Self, String> {
        Self::at(0)
    }

    /// Holds the port `port` (a port the system picks, for 0).
    ///
    /// # Errors
    /// The socket cannot be made, or the port is held or used by another socket.
    pub(crate) fn at(port: u16) -> Result<Self, String> {
        let said = |why: rustix::io::Errno| format!("holding loopback port {port}: {why}");
        let socket = net::socket(AddressFamily::INET, SocketType::STREAM, None).map_err(said)?;
        net::bind(&socket, &SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))).map_err(said)?;
        net::sockopt::set_socket_reuseaddr(&socket, true).map_err(said)?;
        let bound = net::getsockname(&socket).map_err(said)?;
        let port = SocketAddr::try_from(bound).map_err(said)?.port();
        Ok(Self {
            _socket: socket,
            port,
        })
    }

    /// The port number.
    pub(crate) fn port(&self) -> u16 {
        self.port
    }
}

#[cfg(test)]
#[path = "port_tests.rs"]
mod tests;
