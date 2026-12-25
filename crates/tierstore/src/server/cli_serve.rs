//! The serving of a storage node: [`run`] and [`run_serving`], the addresses they bind, the lock
//! file of the hot tier and the notes a drain leaves on stderr.

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::{Backend, Proxy, TokioSleeper};

use super::bucket::created_at;
use super::cli::{Cli, Error, OciSetup, build};
use super::cli_reconcile::{Gate, reconcile, reconcile_gated};
use super::drain::late_of;
use super::first_beat::wait_first_beat;
use super::first_format::first_format;
use super::handoff::{
    Ask, Front, Handoff, HandoffError, Inherited, MAX_SOCKETS, MountWant, Offer, Offered,
    Predecessor, Socket, Want, check_control_path, end_turn, offered_with, take,
};
use super::listen::{bind_all_with, duplicates, local_addrs};
use super::lock::Received;
use super::memory_format::start_format;
use super::oci::{OciError, OciFront, OciListener, OciMode};
use super::process::Source;
use super::rounds::Rounds;
use super::start_probe::require_conditional_delete;
use super::stop_watcher::{oci_cut_note, serve_fronts, serve_oci, stop_watcher};
use super::{Drained, Server};

/// The addresses [`run_serving`] is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Addresses {
    /// The S3 front, `/healthz`, `/readyz`, `/usagez` and `/metricz`: the first address of
    /// [`s3_all`](Self::s3_all).
    pub s3: SocketAddr,
    /// Every address the S3 front is bound to, in the order of the addresses of the `s3` interfaces.
    pub s3_all: Vec<SocketAddr>,
    /// The OCI read front, if an `oci` interface was given: the first address of
    /// [`oci_all`](Self::oci_all).
    pub oci: Option<SocketAddr>,
    /// Every address the OCI front is bound to; empty when there is none.
    pub oci_all: Vec<SocketAddr>,
    /// How the OCI front carries its connections: `Some` exactly when [`oci`](Self::oci) is.
    pub oci_mode: Option<OciMode>,
}

impl Addresses {
    /// The addresses of the sockets bound: the S3 front's, which are at least one, and the OCI
    /// front's, if it is served.
    ///
    /// # Errors
    /// A socket's address cannot be read, or the S3 front has none.
    pub(super) fn of(s3_all: Vec<SocketAddr>, oci: Option<&OciListener>) -> std::io::Result<Self> {
        let oci_all = oci.map(OciListener::local_addrs).transpose()?;
        let oci_all = oci_all.unwrap_or_default();
        let none = || std::io::Error::other("an s3 interface is needed");
        Ok(Self {
            s3: s3_all.first().copied().ok_or_else(none)?,
            s3_all,
            oci: oci_all.first().copied(),
            oci_all,
            oci_mode: oci.map(OciListener::mode),
        })
    }

    /// The addresses of sockets taken from a running instance, read before its `done`: `s3_all`
    /// is not empty, since the settings name at least one S3 address and the taken sockets are
    /// the ones they name.
    pub(super) fn taken(
        s3_all: Vec<SocketAddr>,
        oci_all: Vec<SocketAddr>,
        oci_mode: Option<OciMode>,
    ) -> Self {
        let unspecified = SocketAddr::from(([0, 0, 0, 0], 0));
        Self {
            s3: s3_all.first().copied().unwrap_or(unspecified),
            s3_all,
            oci: oci_all.first().copied(),
            oci_all,
            oci_mode,
        }
    }
}

/// Binds the S3 front's sockets, one for each of `addrs`.
///
/// # Errors
/// An address cannot be bound; the message names it.
pub(super) fn bind_s3(addrs: &[SocketAddr], backlog: i32) -> Result<Vec<TcpListener>, Error> {
    bind_all_with(addrs, backlog).map_err(|(addr, why)| format!("binding {addr}: {why}").into())
}

/// Opens the proxy and serves it until `stop` resolves, and then drains.
///
/// The tiers are not tested or probed, but for the check of an `s3:<bucket>` hot tier whose
/// `conditional_delete` is `true` (it must refuse a DELETE with a wrong `If-Match`; see
/// `require_conditional_delete`), made before the proxy is opened. The proxy is opened over them,
/// which reads and writes the hot tier's own state, so a hot tier that cannot be reached is an
/// error here; the cold tier is first asked by the first request that needs it. `ready` is called with the address the server
/// is bound to, before the first request is taken. Returns when the drain is over. What it says on the
/// way is `tracing` events: a caller that installs no subscriber sees none of it.
///
/// # Errors
/// A flag that is not valid with the others, a key file or a tier that cannot be used, a proxy
/// that cannot be opened, or an address that cannot be bound.
pub async fn run(
    cli: &Cli,
    stop: impl Future<Output = ()> + Send + 'static,
    ready: impl FnOnce(SocketAddr),
) -> Result<Drained, Error> {
    run_serving(cli, stop, |bound| ready(bound.s3)).await
}

/// [`run`], telling `ready` the address of the OCI front too when it is served.
///
/// The OCI front drains as the S3 front does: from the stop on every answer says
/// `Connection: close`; it keeps serving through `--drain-lb-wait`, then takes no new connection,
/// closes each idle connection with a lingering close and each other one in the same way once its
/// answer is out, and waits for them within `--drain-deadline`.
///
/// With [`Cli::handoff`] (`server.handoff_socket`) it is [`run_handing`] with that hand-off: it
/// takes the sockets of the instance that answers on the control socket, or binds its own where
/// none answers, offers them there in its turn, and drains when a successor takes them. Without
/// it, it binds its own sockets and makes no control socket.
///
/// # Errors
/// As [`run`], the OCI front's flags and files (see [`OciError`](super::oci::OciError)), and with
/// a hand-off, a [`HandingError`] (boxed) of a hand-off that is refused, mismatched or not ended
/// within `server.handoff_wait`.
pub async fn run_serving(
    cli: &Cli,
    stop: impl Future<Output = ()> + Send + 'static,
    ready: impl FnOnce(Addresses),
) -> Result<Drained, Error> {
    run_handing(cli, cli.handoff.as_ref(), stop, ready)
        .await
        .map_err(HandingError::into_boxed)
}

/// [`run_serving`] as an instance of a live update: with a [`Handoff`], it first asks the
/// instance that answers on the control socket for its listening sockets (and takes them if their
/// addresses are the ones the settings name), binding its own only where none answers, and then
/// answers the control socket itself, so that the next update can take from it. When a successor
/// takes its sockets it stops, as if `stop` had resolved: it drains, with the requests in flight
/// finished, and returns. It reads `handoff`, not [`Cli::handoff`]: [`run_serving`] passes that
/// one.
///
/// # Errors
/// As [`run_serving`], and a hand-off that is refused, that offers other addresses than the
/// settings name, or that is not ended in time ([`HandingError::Handoff`]).
pub async fn run_handing(
    cli: &Cli,
    handoff: Option<&Handoff>,
    stop: impl Future<Output = ()> + Send + 'static,
    ready: impl FnOnce(Addresses),
) -> Result<Drained, HandingError> {
    let mut built = build(cli)?;
    let gate = open_gate(cli).map_err(Error::from)?;
    start_format(cli, built.hot.as_ref()).await?;
    require_conditional_delete(cli, built.hot.as_ref()).await?;
    built.server.bucket_created = created_at(built.hot.as_ref(), built.server.bucket_created).await;
    let (hot, cold) = (Arc::clone(&built.hot), Arc::clone(&built.cold));
    let departure = built.proxy.departure;
    let heartbeat = built.proxy.heartbeat;
    let opened = Proxy::open(hot, cold, built.proxy).await;
    let proxy = Arc::new(opened.map_err(|why| Error::from(format!("opening the proxy: {why}")))?);
    proxy.start_heartbeat(Arc::new(TokioSleeper));
    wait_first_beat(&proxy, heartbeat, cli.reconcile_tuning.first_beat_poll).await;
    first_format(cli, &proxy, built.hot.as_ref(), heartbeat).await?;
    let beating = Arc::clone(&proxy);
    built.server.proxy = Some(Arc::clone(&proxy));
    let oci_backend: Arc<dyn Backend> = proxy.clone();
    let listen = built.server.listen;
    built.server.blocking = Some(Arc::clone(crate::blocking::slots()));
    built.server.limits = Some(crate::server::runtime::limits::manager().clone());
    let server = Server::with_process(proxy, built.server, Source::own());
    let Bound {
        s3: listeners,
        oci,
        addresses,
        offer,
        lock: _,
        follow: _,
    } = bind_fronts(
        handoff,
        None,
        &cli.listen,
        || bind_s3(&cli.listen, listen.backlog),
        built.oci,
        oci_backend,
    )
    .await?;
    let offer = offer.map(|offer| {
        let offer = offer.with_accept_pause(listen.accept_pause);
        offer.with_sessions(server.handoff_sessions())
    });
    let stop = stopped_by(stop, offer);
    ready(addresses);
    // The fronts serve: the unit (`Type=notify`) is ready, and a unit ordered after it starts.
    #[cfg(target_os = "linux")]
    super::treefs::tell_ready();
    let oci_drain = oci.as_ref().map(OciListener::drain);
    let (late_s3, late_oci) = (Arc::clone(&server), oci_drain.clone());
    let (watcher, oci_stopped) =
        stop_watcher(stop, Arc::clone(&server), oci_drain, cli.drain_lb_wait);
    let halt = Arc::new(Notify::new());
    let halting = Arc::clone(&halt);
    let serving = async move {
        // The proxy beats until its drain is over: the in-flight requests of both fronts are
        // finished or cut.
        let ended = serve_fronts(
            server.serve_all(listeners),
            serve_oci(oci, oci_stopped),
            beating.stop_heartbeat(),
        )
        .await;
        halting.notify_one();
        ended
    };
    let reconciler = Rounds::tuned(
        built.hot,
        built.cold,
        built.marks,
        built.reconciler,
        departure,
        &built.entry,
    )
    .map_err(Error::from)?;
    let reconciling = async move {
        match gate {
            Some(gate) => reconcile_gated(reconciler, halt, gate).await,
            None => reconcile(reconciler, halt).await,
        }
    };
    let ((drained, oci_cut), ()) = tokio::join!(serving, reconciling);
    watcher.abort();
    super::build_info::stderr_log::notes(&cut_note(drained));
    super::build_info::stderr_log::notes(&oci_cut_note(oci_cut));
    super::build_info::stderr_log::notes(&late_of(&late_s3, late_oci.as_ref()));
    Ok(drained)
}

/// Why [`run_handing`] did not serve.
#[derive(Debug, thiserror::Error)]
pub enum HandingError {
    /// The settings, a key file, a tier, the lock file, the proxy or an S3 address could not be
    /// used (the start-up error [`run`] reports).
    #[error("{0}")]
    Start(Error),
    /// The OCI front could not be set up.
    #[error(transparent)]
    Oci(#[from] OciError),
    /// The hand-off was refused, mismatched or timed out.
    #[error(transparent)]
    Handoff(#[from] HandoffError),
    /// The address of a listening socket cannot be read, or a socket cannot be copied for the
    /// control socket.
    #[error("listening sockets: {0}")]
    Sockets(#[from] std::io::Error),
}

impl HandingError {
    /// The boxed start-up error of [`run`]: a [`Start`](Self::Start) gives back the error it holds,
    /// so that the caller still finds its type (the exit code of the binary follows it).
    pub(super) fn into_boxed(self) -> Error {
        match self {
            Self::Start(error) => error,
            other => Box::new(other),
        }
    }
}

impl From<Error> for HandingError {
    fn from(error: Error) -> Self {
        Self::Start(error)
    }
}

/// Takes the lock file of the hot tier, if the flags name one: one try now, so that a lock file
/// that cannot be used stops the start; the reconciler's loop takes it later if another process
/// holds it now.
///
/// # Errors
/// A lock file that cannot be opened.
pub(super) fn open_gate(cli: &Cli) -> Result<Option<Gate>, LockFileError> {
    match &cli.lock_file {
        Some(path) => match Gate::open(path, cli.reconcile_tuning.lock_retry) {
            Ok(gate) => Ok(Some(gate)),
            Err(source) => Err(LockFileError {
                path: path.clone(),
                source,
            }),
        },
        None => Ok(None),
    }
}

/// A lock file that cannot be opened: the file and what the system said.
#[derive(Debug, thiserror::Error)]
#[error("--lock-file {}: {source}", path.display())]
pub(super) struct LockFileError {
    path: PathBuf,
    source: std::io::Error,
}

/// What [`run`] reports on stderr of a drain: a line when the drain deadline cut requests, and
/// nothing when it cut none.
pub(super) fn cut_note(drained: Drained) -> String {
    match drained.abandoned {
        0 => String::new(),
        cut => format!("tierstore: {cut} requests were cut at the drain deadline\n"),
    }
}

/// The OCI front over `backend` with what `setup` says, before it has sockets. The backend is
/// whatever the node reads from: the proxy of a storage node, the cache of a node with a local
/// cache.
fn oci_front(setup: &mut OciSetup, backend: Arc<dyn Backend>) -> Arc<OciFront> {
    let front = OciFront::new(backend, setup.prefix.clone(), Arc::clone(&setup.metrics))
        .with_auth(setup.auth.take())
        .with_stage_read(setup.stage_read)
        .with_sizes(setup.sizes)
        .with_upstream(setup.upstream.take());
    Arc::new(front)
}

/// The listening sockets of the fronts of a start, the addresses they are bound to, and the
/// control socket that offers them to a successor.
pub(super) struct Bound {
    /// The S3 front's sockets, in the order of the addresses it was asked for.
    pub(super) s3: Vec<TcpListener>,
    /// The OCI front, if there is a setup.
    pub(super) oci: Option<OciListener>,
    /// The addresses of the sockets, for `ready`.
    pub(super) addresses: Addresses,
    /// The control socket, with a hand-off; [`stopped_by`] waits on it. None without a
    /// hand-off, or when it could not be made after the running instance's `done`.
    pub(super) offer: Option<Offer>,
    /// The cache lock the image this one was executed from handed over, when it did: the lock
    /// file the caller named. The cache takes the write role with it at once: no process is left
    /// that writes.
    pub(super) lock: Option<Received>,
    /// The cache lock a running instance handed over in the `ready` step, and the connection to
    /// it after its `bye`: the cache takes the write role with the lock at that instance's
    /// `written`, or when the connection ends (`handoff::follow`), and holds the connection until
    /// this process ends.
    pub(super) follow: Option<(Predecessor, Received)>,
}

/// Sockets a start has already got before [`bind_fronts`].
pub(super) enum Got {
    /// The sockets of the running instance, already accepted (the start of a switch accepts them
    /// once it holds the mount, [`ask_sockets`]), or those of the offer the image this start was
    /// executed from handed over, read and checked as a taker checks an offer.
    Taken(Box<Inherited>),
    /// The sockets of the running instance, taken with its mount in the one hand-over, which has
    /// said `ready` already and read its `bye` (the start of the mount says it, before it reads the
    /// device): the connection after the `bye`, for the lock it handed over.
    Said(Box<Inherited>, Option<Predecessor>),
}

/// The running instance's offer of its sockets, asked for on `handoff` with the `ready` step, the
/// mount `mount` names (`take 1`, `ready`, `mount`) and the cache lock at `lock`, checked against
/// `s3` and `oci` (and the mount's paths), and not yet answered (`None` where no instance answers):
/// what the start of a node whose file has an `fs` interface asks. An offer with the mount
/// ([`Offered::has_mount`]) is the one hand-over: `mount`'s `prepare` ran with its device. One
/// without it (an instance that holds no mount refused the line, and was asked again without it)
/// is held while the start takes the mount from the other process, so that it has checked both
/// offers before it accepts either (`docs/design/one-service.md` section 4.2). The checks
/// [`bind_fronts`] makes before it asks are made first. Once accepted, `ready` is said on it
/// before this start serves, and the lock it handed over makes the cache the writer at that
/// instance's `written`, not after its drain; a running instance that takes no `ready` step is
/// asked as before, with `take 1` alone.
///
/// # Errors
/// As [`bind_fronts`], for what is found before the `ack`.
pub(super) async fn ask_sockets(
    handoff: &Handoff,
    (s3, oci): (&[SocketAddr], &[SocketAddr]),
    lock: &Path,
    mount: Option<MountWant<'_>>,
) -> Result<Option<Offered>, HandingError> {
    before_asking(handoff, s3.len() + oci.len())?;
    let want = Want { s3, oci, nfs: &[] };
    let ask = Ask {
        mount,
        lock: Some(lock),
        leaves_another_lock: true,
    };
    Ok(offered_with(handoff, &want, ask).await?)
}

/// What is checked before a running instance is asked for its sockets: that `sockets` fit in one
/// message, and the directory of this start's own control socket ([`check_control_path`]).
///
/// # Errors
/// [`HandoffError::TooMany`], or the control socket's path cannot be used.
fn before_asking(handoff: &Handoff, sockets: usize) -> Result<(), HandingError> {
    if sockets > MAX_SOCKETS {
        return Err(HandoffError::TooMany(sockets).into());
    }
    Ok(check_control_path(&handoff.socket)?)
}

/// The sockets of both fronts, as every start with a hand-off gets them: with `handoff`, it first
/// takes the sockets of the instance that answers on the control socket, if their addresses are
/// `s3` and the OCI setup's, and binds with `bind_own` (and binds the OCI front) only where none
/// answers; then it makes the control socket, offering a copy of each. Without `handoff` it binds
/// and makes no control socket. With sockets already `Taken` (the start of a switch,
/// [`ask_sockets`], or a start executed by the image it replaces, on a Mac, which read the offer
/// that image handed over) none is asked of a running instance, and a control socket is then made
/// as after a take. `s3` is every address the S3 front serves, in the order
/// `bind_own` binds them: a node with a local cache adds loopback sockets to the configured ones.
/// `backend` is what the OCI front reads from.
///
/// The running instance's `done` is the commit point: from it on that instance drains. So what
/// can fail is done before: before the instance is asked, the control socket's path is checked
/// (its directory, see [`check_control_path`]) and the sockets are counted against what one
/// message carries; before the `ack`, the taken sockets are made listeners, their addresses read
/// and a copy of each made for this start's own offer. After `done` nothing fails the start: a
/// control socket that cannot be made then is said on stderr and the start serves without one,
/// so that it is not handed over before it restarts. The start's turn (`handoff/turn.rs`: the
/// lock that orders starts at the same time) ends here, once the control socket is made or its
/// making failed, so that the next start finds the control socket and takes the sockets over.
///
/// Sockets taken with the `ready` step ([`ask_sockets`]) are told `ready` here, before the control
/// socket is made and before anything is served: the running instance serves on until then; those
/// taken with the mount ([`Got::Said`]) were told it by the start of the mount. When
/// it answers `bye`, the lock it handed over goes to [`Bound::follow`] with the connection. When it
/// does not (it gave up first, and serves on as it was, on its own control socket, with its lock),
/// the start fails with nothing served: the one point after `done` that does, as two instances
/// must not serve the sockets together. A start of a node with an `fs` interface then leaves the
/// mount it took to its descriptor store, and the service manager's restart adopts it and takes
/// the sockets from that instance again.
///
/// # Errors
/// A hand-off that is refused, mismatched, not ended in time, whose control socket cannot be
/// made, or whose running instance does not answer `ready` ([`HandingError::Handoff`]); an address
/// that `bind_own` cannot bind
/// ([`HandingError::Start`]) or the OCI front cannot ([`HandingError::Oci`]); a socket whose
/// address cannot be read or that cannot be copied ([`HandingError::Sockets`]).
pub(super) async fn bind_fronts(
    handoff: Option<&Handoff>,
    got: Option<Got>,
    s3: &[SocketAddr],
    bind_own: impl FnOnce() -> Result<Vec<TcpListener>, Error>,
    mut oci: Option<OciSetup>,
    backend: Arc<dyn Backend>,
) -> Result<Bound, HandingError> {
    let oci_addrs = oci
        .as_ref()
        .map_or_else(Vec::new, |setup| setup.listen.clone());
    if let Some(handoff) = handoff {
        before_asking(handoff, s3.len() + oci_addrs.len())?;
    }
    let want = Want {
        s3,
        oci: &oci_addrs,
        nfs: &[],
    };
    let (taken, said) = match (got, handoff) {
        (Some(Got::Taken(inherited)), _) => (Some(*inherited), None),
        (Some(Got::Said(inherited, predecessor)), _) => (Some(*inherited), predecessor),
        (None, Some(handoff)) => (take(handoff, &want).await?, None),
        (None, None) => (None, None),
    };
    let front = oci.as_mut().map(|setup| oci_front(setup, backend));
    let Some(inherited) = taken else {
        // No running instance: this start binds its own sockets, and nothing is committed.
        let listeners = bind_own()?;
        let oci = match (oci, front) {
            (Some(setup), Some(front)) => Some(
                OciListener::bind_all(&setup.listen, setup.acceptor, front, setup.limits)
                    .await?
                    .reporting_to(crate::server::runtime::limits::manager()),
            ),
            _ => None,
        };
        let addresses = Addresses::of(local_addrs(&listeners)?, oci.as_ref())?;
        let offer = match handoff {
            Some(handoff) => {
                let made = offer_of(handoff, &listeners, oci.as_ref());
                end_turn(&handoff.socket);
                Some(made?)
            }
            None => None,
        };
        return Ok(Bound {
            s3: listeners,
            oci,
            addresses,
            offer,
            lock: None,
            follow: None,
        });
    };
    // Past the running instance's `done`: nothing below may fail the start.
    let Inherited {
        s3: listeners,
        oci: oci_sockets,
        nfs: _,
        s3_addrs,
        oci_addrs,
        nfs_addrs: _,
        copies,
        ready,
        mount: _,
        lock,
    } = inherited;
    // A running instance that took part in the `ready` step serves on until it is told `ready`,
    // and one that does not answer it gave up first and serves on: this start must not serve
    // beside it, and fails before anything is served.
    let predecessor = match ready {
        None => said,
        Some(ready) => Some(ready.send_keeping().await?),
    };
    // A lock taken from a running instance is the cache's at its `written`; one handed over by
    // the image this one was executed from (no connection), at once.
    let (lock, follow) = match predecessor {
        None => (lock, None),
        Some(predecessor) => (None, lock.map(|lock| (predecessor, lock))),
    };
    let oci = match (oci, front) {
        (Some(setup), Some(front)) => Some(
            OciListener::over(oci_sockets, setup.acceptor, front, setup.limits)
                .reporting_to(crate::server::runtime::limits::manager()),
        ),
        _ => None,
    };
    let addresses = Addresses::taken(s3_addrs, oci_addrs, oci.as_ref().map(OciListener::mode));
    let offer = handoff.and_then(|handoff| {
        let bound = Offer::bind(&handoff.socket, copies);
        end_turn(&handoff.socket);
        match bound {
            Ok(offer) => Some(offer),
            Err(why) => {
                tracing::warn!(
                    "tierstore: warning: {why}; this instance serves without a control socket \
                     and cannot be handed over until it restarts"
                );
                None
            }
        }
    });
    Ok(Bound {
        s3: listeners,
        oci,
        addresses,
        offer,
        lock,
        follow,
    })
}

/// The control socket of `handoff`, offering a copy of each socket of the S3 front and of the OCI
/// front.
///
/// # Errors
/// A socket cannot be copied ([`HandingError::Sockets`]), or the control socket cannot be made
/// ([`HandingError::Handoff`]).
fn offer_of(
    handoff: &Handoff,
    s3: &[TcpListener],
    oci: Option<&OciListener>,
) -> Result<Offer, HandingError> {
    Ok(Offer::bind(&handoff.socket, sockets_of(s3, oci)?)?)
}

/// A copy of each socket of the S3 front and of the OCI front, in the order they are served: what
/// an offer hands over.
///
/// # Errors
/// What the system said of a copy.
pub(super) fn sockets_of(
    s3: &[TcpListener],
    oci: Option<&OciListener>,
) -> std::io::Result<Vec<Socket>> {
    let mut sockets: Vec<Socket> = Vec::new();
    for copy in duplicates(s3)? {
        sockets.push(Socket::new(Front::S3, copy));
    }
    for copy in oci
        .map(OciListener::duplicates)
        .transpose()?
        .unwrap_or_default()
    {
        sockets.push(Socket::new(Front::Oci, copy));
    }
    Ok(sockets)
}

/// `stop`, or the moment a successor has taken the sockets of `offer`, whichever is first.
pub(super) async fn stopped_by(
    stop: impl Future<Output = ()> + Send + 'static,
    offer: Option<Offer>,
) {
    match offer {
        Some(offer) => tokio::select! {
            () = stop => {}
            () = offer.serve() => {
                tracing::debug!("tierstore: hand-off: the sockets were taken");
            }
        },
        None => stop.await,
    }
}

#[path = "cold_cli.rs"]
pub(super) mod cold;

#[cfg(test)]
#[path = "cli_serve_ready_tests.rs"]
mod ready_tests;
#[cfg(test)]
#[path = "cli_serve_tests.rs"]
mod tests;
