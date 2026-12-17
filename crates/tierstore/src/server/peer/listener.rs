//! The socket of the peer channel: bound so that two processes of one node can hold it at once.
//!
//! At a hand-over the process that takes the cache lock binds the address while the one before
//! still holds it, so the socket is made with `SO_REUSEADDR`, as every listener of this server
//! is, and with `SO_REUSEPORT`, which lets a second socket of the same user bind the same
//! address. The process that does not own the outbox answers `503` ([`super::serve`]), and closes
//! its socket when its outbox ends.

use std::io;
use std::net::SocketAddr;

use rustix::io::{FdFlags, fcntl_setfd};
use rustix::net::{AddressFamily, SocketType, bind as bind_socket, listen, socket, sockopt};
use tokio::net::TcpListener;

/// A listener on `addr` with `SO_REUSEADDR` and `SO_REUSEPORT`, non-blocking and closed on exec,
/// which must be made inside the runtime. An IPv6 address is bound for IPv6 only.
///
/// # Errors
/// The address cannot be bound.
pub(super) fn bind_shared(addr: SocketAddr, backlog: i32) -> io::Result<TcpListener> {
    let family = match addr {
        SocketAddr::V4(_) => AddressFamily::INET,
        SocketAddr::V6(_) => AddressFamily::INET6,
    };
    // The close-on-exec flag is set after the socket is made, not by the call that makes it: that
    // call takes the flag on Linux only, and this code is built for macOS as well.
    let socket = socket(family, SocketType::STREAM, None)?;
    fcntl_setfd(&socket, FdFlags::CLOEXEC)?;
    sockopt::set_socket_reuseaddr(&socket, true)?;
    sockopt::set_socket_reuseport(&socket, true)?;
    if addr.is_ipv6() {
        sockopt::set_ipv6_v6only(&socket, true)?;
    }
    bind_socket(&socket, &addr)?;
    listen(&socket, backlog)?;
    let listener = std::net::TcpListener::from(socket);
    listener.set_nonblocking(true)?;
    TcpListener::from_std(listener)
}

#[cfg(test)]
#[path = "listener_tests.rs"]
mod tests;
