//! The socket of the provider: gRPC over HTTP/2 on a Unix socket, mode 0600, or 0660 and of the
//! group `params.client_group` (see [`socket`](super::socket)). Which process of a hand-over
//! serves it is the cache's ([`LocalCache::provider_socket`]):
//!
//! - a cache that is read-write binds it, and so does one promised the write role at `ready`
//!   (the successor of a hand-over, from the moment the predecessor handed its writes over until
//!   it takes the role at `written`): its calls wait for the role ([`Provider::writer`]);
//! - a cache that handed its writes over keeps the socket it had, answering every call
//!   `UNAVAILABLE` at once, until its successor's file replaces it at the path (the bind renames
//!   over it, so the path answers at every moment); it looks each [`REBIND_PAUSE`] and then
//!   closes the socket, and leaves the newer file;
//! - any other cache (read-only, waiting for the lock) binds none and closes the one it has.
//!
//! A socket closes as [`Listening::close`] says: it accepts no more, and each of its connections
//! says it goes away (HTTP/2 `GOAWAY`), answers the calls in flight on it, and ends; one still open
//! [`CALL_WAIT`] later, the longest a call waits, is cut. So no call is cut by a hand-over, and a
//! client told a connection goes away sends its next call on a new one, to the socket at the path.
//! Each removes its own file when it goes if the name still leads to it. The agent asks again
//! when it finds the socket closed or is answered `UNAVAILABLE`.
//!
//! The service answers under both of its package names: a call whose path names
//! [`LEGACY_PACKAGE`] (`/jobscheduler.provider.v1.MountProvider/<method>`) is given the path of
//! the same method under [`PACKAGE`](tierstore_trees_api::provider::PACKAGE)
//! (`/tierstore.mount.v1.MountProvider/<method>`) before the service reads it, so the one service
//! answers both, byte for byte; any other path is the service's to answer (`UNIMPLEMENTED`).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use hyper::body::Incoming;
use hyper::http::uri::{PathAndQuery, Uri};
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tierstore_trees_api::provider::v1::mount_provider_server::MountProviderServer;
use tierstore_trees_api::provider::{LEGACY_PACKAGE, SERVICE, path as current_path};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tonic::codegen::Service as _;

use super::super::ACCEPT_PAUSE;
use super::super::local_cache::{LocalCache, SocketRole};
use super::service::ProviderFront;
use super::socket::{REBIND_PAUSE, SocketFile, bind_socket, pause_if};
use super::{MOUNT_WAIT, Provider, WRITER_WAIT};

/// The longest a call of the provider waits before it is answered: the wait for the write role
/// and a `Mount`'s wait for its tree, below the 30 s the contract gives a `Mount`. A socket that is
/// closed gives each call in flight on its connections this long to be answered
/// ([`Listening::close`]).
pub(super) const CALL_WAIT: Duration = WRITER_WAIT.saturating_add(MOUNT_WAIT);

/// A socket that is bound, and the connections it has accepted.
struct Listening {
    listener: UnixListener,
    connections: JoinSet<()>,
    /// Told when the socket closes: each connection then says it goes away (`GOAWAY`), answers
    /// the calls in flight, and ends.
    closing: watch::Sender<bool>,
    /// Dropped with the listener, before the connections end: no client finds a file it cannot
    /// connect to while they do.
    file: SocketFile,
}

impl Listening {
    /// Takes the next connection and serves it on a task of its own, or reaps one that ended.
    async fn step(&mut self, service: &MountProviderServer<ProviderFront>) {
        tokio::select! {
            accepted = self.listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let closing = self.closing.subscribe();
                    let _ = self.connections.spawn(connection(stream, service.clone(), closing));
                }
                Err(why) => {
                    tracing::warn!("tierstore: the mount provider's socket cannot accept: {why}");
                    tokio::time::sleep(ACCEPT_PAUSE).await;
                }
            },
            Some(_) = self.connections.join_next() => {}
        }
    }

    /// Closes the socket: it accepts no more and its file is removed, if its name still leads to
    /// it; each connection says it goes away and ends once the calls in flight on it are answered,
    /// and a connection still open `bound` later is cut. The client of a connection told it goes
    /// away sends its next call on a connection of its own, to the socket at the path.
    async fn close(self, bound: Duration) {
        let Self {
            listener,
            mut connections,
            closing,
            file,
        } = self;
        drop(listener);
        drop(file);
        let _ = closing.send_replace(true);
        let ended = tokio::time::timeout(bound, async {
            while connections.join_next().await.is_some() {}
        })
        .await;
        if ended.is_err() {
            tracing::warn!(
                "tierstore: the mount provider's socket closed {} connection(s) with calls not \
                 answered within {bound:?}",
                connections.len()
            );
        }
        drop(connections);
    }
}

/// One connection, served until it closes or `closing` says the socket closes: it then says it goes
/// away and ends once the calls in flight are answered.
async fn connection(
    stream: UnixStream,
    service: MountProviderServer<ProviderFront>,
    mut closing: watch::Receiver<bool>,
) {
    let service = service_fn(move |mut request: hyper::Request<Incoming>| {
        if let Some(renamed) = renamed(request.uri()) {
            *request.uri_mut() = renamed;
        }
        let mut service = service.clone();
        async move { service.call(request).await }
    });
    let serving = http2::Builder::new(TokioExecutor::new())
        .timer(TokioTimer::new())
        .serve_connection(TokioIo::new(stream), service);
    tokio::pin!(serving);
    tokio::select! {
        _ = serving.as_mut() => return,
        _ = closing.wait_for(|closing| *closing) => {}
    }
    serving.as_mut().graceful_shutdown();
    let _ = serving.await;
}

/// The URI of a call that names the service under [`LEGACY_PACKAGE`], naming it under the current
/// package instead; none for a call of any other path. Only a path that begins with the whole
/// service name and its `/` is renamed, so a service whose name merely begins the same is not.
pub(super) fn renamed(uri: &Uri) -> Option<Uri> {
    let legacy = format!("/{LEGACY_PACKAGE}.{SERVICE}/");
    let method = uri.path_and_query()?.as_str().strip_prefix(&legacy)?;
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(PathAndQuery::try_from(current_path(method)).ok()?);
    Uri::from_parts(parts).ok()
}

/// One step of `socket`, or never when there is none.
async fn step(socket: Option<&mut Listening>, service: &MountProviderServer<ProviderFront>) {
    match socket {
        Some(socket) => socket.step(service).await,
        None => std::future::pending().await,
    }
}

/// Binds the socket, of the group `group` if there is one, saying on stderr why it could not.
fn bind(path: &Path, group: Option<u32>) -> Option<Listening> {
    match bind_socket(path, group) {
        Ok((listener, file)) => {
            tracing::info!("tierstore: the mount provider is at {}", path.display());
            Some(Listening {
                listener,
                connections: JoinSet::new(),
                closing: watch::Sender::new(false),
                file,
            })
        }
        Err(why) => {
            tracing::warn!(
                "tierstore: the mount provider's socket at {} cannot be bound: {why}",
                path.display()
            );
            None
        }
    }
}

/// Serves `provider` on the socket at `path`, of the group `group` if there is one, until `halt`
/// is notified, as the cache's role says (see the module): it is looked at again whenever the
/// cache's mode changes, and each [`REBIND_PAUSE`] while a bind failed or a socket lingers. At the
/// halt the socket is closed (its calls in flight answered, within [`CALL_WAIT`]).
pub(in crate::server) async fn serve(
    provider: Provider,
    cache: &LocalCache,
    path: &Path,
    group: Option<u32>,
    halt: Arc<Notify>,
) {
    let service = MountProviderServer::new(ProviderFront {
        provider: provider.clone(),
    });
    let mut modes = cache.watch_mode();
    let mut socket: Option<Listening> = None;
    // The sockets being closed: their connections answer the calls in flight.
    let mut closed = JoinSet::new();
    loop {
        let _ = modes.borrow_and_update();
        let role = cache.provider_socket();
        match role {
            SocketRole::Serve if socket.is_none() => socket = bind(path, group),
            SocketRole::Serve => {}
            SocketRole::Linger => {
                if socket.as_ref().is_some_and(|s| !s.file.is_at_path()) {
                    tracing::info!(
                        "tierstore: hand-off: the mount provider's socket at {} is the \
                         successor's; this instance's is closed",
                        path.display()
                    );
                    close(&mut closed, socket.take());
                }
            }
            SocketRole::Off => close(&mut closed, socket.take()),
        }
        let look = match role {
            SocketRole::Serve => socket.is_none(),
            SocketRole::Linger => socket.is_some(),
            SocketRole::Off => false,
        };
        tokio::select! {
            biased;
            () = halt.notified() => break,
            _ = modes.changed() => {}
            () = pause_if(look, REBIND_PAUSE) => {}
            () = step(socket.as_mut(), &service) => {}
            Some(_) = closed.join_next() => {}
        }
    }
    close(&mut closed, socket.take());
    while closed.join_next().await.is_some() {}
    provider.halt();
}

/// Closes `socket`, if there is one, on a task of `closed` ([`Listening::close`]).
fn close(closed: &mut JoinSet<()>, socket: Option<Listening>) {
    if let Some(socket) = socket {
        let _ = closed.spawn(socket.close(CALL_WAIT));
    }
}
