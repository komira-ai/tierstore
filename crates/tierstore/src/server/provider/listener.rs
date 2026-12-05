//! The socket of the provider: gRPC over HTTP/2 on a Unix socket, mode 0600 (see
//! [`socket`](super::socket)). Which process of a hand-over serves it is the cache's
//! ([`LocalCache::provider_socket`]):
//!
//! - a cache that is read-write binds it, and so does one promised the write role at `ready`
//!   (the successor of a hand-over, from the moment the predecessor handed its writes over until
//!   it takes the role at `written`): its calls wait for the role ([`Provider::writer`]);
//! - a cache that handed its writes over keeps the socket it had, answering every call
//!   `UNAVAILABLE` at once, until its successor's file replaces it at the path (the bind renames
//!   over it, so the path answers at every moment); it looks each [`REBIND_PAUSE`] and then
//!   closes the socket and its connections, and leaves the newer file;
//! - any other cache (read-only, waiting for the lock) binds none and closes the one it has.
//!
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

use hyper::body::Incoming;
use hyper::http::uri::{PathAndQuery, Uri};
use hyper::server::conn::http2;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tierstore_trees_api::provider::v1::mount_provider_server::MountProviderServer;
use tierstore_trees_api::provider::{LEGACY_PACKAGE, SERVICE, path as current_path};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tonic::codegen::Service as _;

use super::super::ACCEPT_PAUSE;
use super::super::local_cache::{LocalCache, SocketRole};
use super::Provider;
use super::service::ProviderFront;
use super::socket::{REBIND_PAUSE, SocketFile, bind_socket, pause_if};

/// A socket that is bound, and the connections it has accepted.
struct Listening {
    listener: UnixListener,
    connections: JoinSet<()>,
    /// Dropped after the listener and the connections: the file goes last.
    file: SocketFile,
}

impl Listening {
    /// Takes the next connection and serves it on a task of its own, or reaps one that ended.
    async fn step(&mut self, service: &MountProviderServer<ProviderFront>) {
        tokio::select! {
            accepted = self.listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let _ = self.connections.spawn(connection(stream, service.clone()));
                }
                Err(why) => {
                    tracing::warn!("tierstore: the mount provider's socket cannot accept: {why}");
                    tokio::time::sleep(ACCEPT_PAUSE).await;
                }
            },
            Some(_) = self.connections.join_next() => {}
        }
    }
}

/// One connection, served until it closes.
async fn connection(stream: UnixStream, service: MountProviderServer<ProviderFront>) {
    let service = service_fn(move |mut request: hyper::Request<Incoming>| {
        if let Some(renamed) = renamed(request.uri()) {
            *request.uri_mut() = renamed;
        }
        let mut service = service.clone();
        async move { service.call(request).await }
    });
    let _ = http2::Builder::new(TokioExecutor::new())
        .timer(TokioTimer::new())
        .serve_connection(TokioIo::new(stream), service)
        .await;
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

/// Binds the socket, saying on stderr why it could not.
fn bind(path: &Path) -> Option<Listening> {
    match bind_socket(path) {
        Ok((listener, file)) => {
            tracing::info!("tierstore: the mount provider is at {}", path.display());
            Some(Listening {
                listener,
                connections: JoinSet::new(),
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

/// Serves `provider` on the socket at `path` until `halt` is notified, as the cache's role says
/// (see the module): it is looked at again whenever the cache's mode changes, and each
/// [`REBIND_PAUSE`] while a bind failed or a socket lingers. At the halt the connections are
/// closed and the reads of files not begun are not made.
pub(in crate::server) async fn serve(
    provider: Provider,
    cache: &LocalCache,
    path: &Path,
    halt: Arc<Notify>,
) {
    let service = MountProviderServer::new(ProviderFront {
        provider: provider.clone(),
    });
    let mut modes = cache.watch_mode();
    let mut socket: Option<Listening> = None;
    loop {
        let _ = modes.borrow_and_update();
        let role = cache.provider_socket();
        match role {
            SocketRole::Serve if socket.is_none() => socket = bind(path),
            SocketRole::Serve => {}
            SocketRole::Linger => {
                if socket.as_ref().is_some_and(|s| !s.file.is_at_path()) {
                    tracing::info!(
                        "tierstore: hand-off: the mount provider's socket at {} is the \
                         successor's; this instance's is closed",
                        path.display()
                    );
                    socket = None;
                }
            }
            SocketRole::Off => socket = None,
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
        }
    }
    provider.halt();
}
