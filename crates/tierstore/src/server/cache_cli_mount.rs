//! The start of a build node whose file has an `fs` interface, on Linux: the mount and the S3 and
//! OCI sockets of a running instance, got before any socket of a front is bound
//! (`docs/design/one-service.md` sections 2.3 and 3.1), and the mount offered in its turn.
//!
//! The running instance on `server.handoff_socket` is asked `take 1`, `ready`, `mount`, with the
//! cache lock. An instance that holds the mount offers it there with its sockets and its lock, and
//! the start takes all of it in that one conversation ([`take_mount_and_sockets`]): the device is
//! put in the store before `ack`, the runtime state is read again after `done`, `ready` is said
//! once the mount is made ready to serve, the device is read after the `bye`, and the cache takes
//! the write role at that instance's `written`. Nothing is asked on `take-fs 1`, which no release
//! after this one answers.
//!
//! An instance that holds no mount refuses the line and is asked for its sockets and lock alone.
//! Then the mount is adopted from the descriptor the service manager kept, or made afresh
//! ([`switch`]): the mount first, then the sockets are accepted, and a start that cannot accept
//! them leaves the mount to the manager's store. Where nothing answers on `server.handoff_socket`,
//! or the file names none, the mount is adopted or made, and the sockets are bound.
//!
//! A start adopts or makes the mount only while it holds the lock of the mount
//! (`treefs/mount_lock.rs`), which the process that serves the mount holds: a fresh start aborts
//! and detaches the mount it finds at the mount point, and must not do so to a mount another
//! process serves. A start that finds the lock held (another instance, started at the same time,
//! got the mount first and has not yet bound its hand-over socket, or answers that it is busy)
//! refuses what it was offered, waits [`LOCK_RETRY`] and asks again, until that instance hands the
//! mount over or ends; a stop meanwhile ends the start, with nothing served.

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

use crate::server::cli::{Error, HandingError};
use crate::server::cli_serve::{Got, ask_sockets};
use crate::server::handoff::{Handoff, HandoffError, Offer, Offered};
use crate::server::local_cache::LocalCache;
use crate::server::local_cache::trees::TreeStore;
use crate::server::start_times::StartTimes;
use crate::server::treefs::mount_lock::MountLock;
use crate::server::treefs::{Mounted, Served, Service};

/// How long a start that finds the lock of the mount held waits before it asks again.
pub(super) const LOCK_RETRY: Duration = Duration::from_secs(1);

/// How many waits for the lock of the mount go by between two lines that say the start still
/// waits.
const SAID_EVERY: u32 = 30;

/// The stop of the process, which a start that waits for the lock of the mount ends on.
pub(super) type Stop<'a> = Pin<&'a mut (dyn Future<Output = ()> + Send)>;

/// The addresses of a start's own S3 and OCI fronts, and its cache's lock file: what it asks a
/// running instance for.
pub(super) struct Own<'a> {
    pub(super) s3: &'a [SocketAddr],
    pub(super) oci: &'a [SocketAddr],
    pub(super) lock: &'a Path,
    /// The times of the steps of the start: the running instance's answer and its hand-over are
    /// timed apart from the take of the mount.
    pub(super) times: &'a StartTimes,
}

/// The mount of the `fs` interface of `service`, and the sockets of the running instance on
/// `handoff` (none when the file has no `fs` interface, or no hand-off), as the module says: in
/// one conversation from an instance that holds the mount, else adopted or made, with the lock of
/// the mount held. The sockets come back taken, or taken with `ready` said ([`Got::Said`]), for
/// [`bind_fronts`] (`cli_serve.rs`); none where no instance answers on `handoff`. `None` when
/// `stop` ended a start that waited for the lock of the mount.
///
/// [`bind_fronts`]: crate::server::cli_serve::bind_fronts
///
/// # Errors
/// What the mount's start said ([`StartError`](crate::server::treefs::StartError)), or the hand-off of the
/// sockets ([`HandingError`], boxed). A running instance that refused, did not keep to the
/// protocol or did not answer in time serves on as it was; one that refused or did not answer in
/// time while another process holds the lock of the mount is asked again.
pub(super) async fn take_mount_and_sockets(
    service: Service,
    stores: (LocalCache, Option<TreeStore>),
    handoff: Option<&Handoff>,
    own: &Own<'_>,
    mut stop: Stop<'_>,
) -> Result<Option<(Served, Option<Got>)>, Error> {
    let mounted = match service.mounted() {
        Ok(mounted) => mounted,
        // No `fs` interface: no mount, and the sockets are got as any node's.
        Err(service) => return switch(*service, stores, None, None).await.map(Some),
    };
    let mut waits = 0u32;
    loop {
        let asked = match handoff {
            Some(handoff) => {
                let want = Some(mounted.want());
                let asked = ask_sockets(handoff, (own.s3, own.oci), own.lock, want).await;
                // The first answer is a step of the start; a wait for the lock of the mount after
                // it is timed with the take of the mount.
                if waits == 0 {
                    own.times
                        .done("asking the running instance for its mount and sockets");
                }
                asked
            }
            // No hand-off: the mount is adopted or made, and the sockets bound.
            None => Ok(None),
        };
        let asked = match asked {
            Ok(Some(offered)) if offered.has_mount() => {
                return take_handed(mounted, stores, offered, own.times)
                    .await
                    .map(Some);
            }
            Ok(asked) => asked,
            // An instance that is busy or slow to answer while another process holds the lock of
            // the mount is the one that serves it, or is about to: it is asked again.
            Err(why) if again(&why) && mounted.try_lock()?.is_none() => {
                tracing::info!("tierstore fs: the instance that holds the mount: {why}");
                None
            }
            Err(why) => return Err(why.into_boxed()),
        };
        let lock = match mounted.try_lock() {
            Ok(lock) => lock,
            Err(why) => {
                // The mount cannot be got: what was offered is refused, and its instance serves on.
                if let Some(asked) = asked {
                    asked.refuse().await;
                }
                return Err(why.into());
            }
        };
        if let Some(lock) = lock {
            return switch(mounted.service(), stores, asked, Some(lock))
                .await
                .map(Some);
        }
        // Another process serves the mount, or is about to: what it offered without the mount is
        // not taken, so that it serves on, and it is asked again.
        if let Some(asked) = asked {
            asked.refuse().await;
        }
        if waits.is_multiple_of(SAID_EVERY) {
            tracing::warn!(
                "tierstore fs: another process holds the lock of the mount; asking it for the \
                 mount again"
            );
        }
        waits = waits.saturating_add(1);
        tokio::select! {
            () = stop.as_mut() => return Ok(None),
            () = tokio::time::sleep(LOCK_RETRY) => {}
        }
    }
}

/// Whether a start that got `why` from the running instance asks it again, where another process
/// holds the lock of the mount: a refusal (it is handing over to another taker, or is busy) or an
/// answer that did not come in time.
fn again(why: &HandingError) -> bool {
    matches!(
        why,
        HandingError::Handoff(HandoffError::Refused(_) | HandoffError::Timeout(_))
    )
}

/// The one hand-over: the offer of an instance that holds the mount, accepted. A take-over of the
/// mount that fails after `done` ends the connection before `ready`, and that instance resumes and
/// serves on; one that says `ready` and gets no `bye` leaves the mount to that instance, which
/// gave up first and serves on.
///
/// # Errors
/// As [`take_mount_and_sockets`].
async fn take_handed(
    mounted: Mounted,
    stores: (LocalCache, Option<TreeStore>),
    offered: Offered,
    times: &StartTimes,
) -> Result<(Served, Option<Got>), Error> {
    let (sockets, mount, ready) = offered
        .accept_with_mount()
        .await
        .map_err(|why| HandingError::from(why).into_boxed())?;
    // The running instance's quiesce of its mount is the wait from `ack` to `done`.
    times.done("the running instance's quiesce of its mount");
    let taking = mounted.take_handed(stores, mount, ready).await?;
    let mut served = taking.serve().await?;
    let predecessor = served.predecessor();
    Ok((served, Some(Got::Said(Box::new(sockets), predecessor))))
}

/// The mount of the `fs` interface of `service`, adopted from the service manager's store or made
/// afresh while `lock`, the lock of the mount, is held (none for a file with no `fs` interface),
/// and the sockets `asked` offers, from an instance that holds no mount: the mount is got
/// first, and `asked` is accepted once it is, so that a mount that cannot be got refuses `asked`
/// too and the running instance serves on as it was. Sockets that cannot be accepted leave the
/// mount to the manager's store (`Taking::abandon`).
///
/// # Errors
/// As [`take_mount_and_sockets`].
async fn switch(
    service: Service,
    stores: (LocalCache, Option<TreeStore>),
    asked: Option<Offered>,
    lock: Option<MountLock>,
) -> Result<(Served, Option<Got>), Error> {
    let taking = match service.take(stores, lock).await {
        Ok(taking) => taking,
        Err(why) => {
            if let Some(asked) = asked {
                asked.refuse().await;
            }
            return Err(why.into());
        }
    };
    let sockets = match asked {
        Some(asked) => match asked.accept().await {
            Ok(inherited) => Some(Got::Taken(Box::new(inherited))),
            Err(why) => {
                taking.abandon().await;
                return Err(HandingError::from(why).into_boxed());
            }
        },
        None => None,
    };
    Ok((taking.serve().await?, sockets))
}

/// `offer`, offering the mount of `served` too, where it serves one (`Offer::with_mount`): a
/// successor that asks for it in the one hand-over takes it with the sockets and the lock.
pub(super) fn with_mount(offer: Offer, served: Option<&Served>) -> Offer {
    match served.and_then(Served::offered) {
        Some(mount) => offer.with_mount(mount),
        None => offer,
    }
}

#[cfg(test)]
#[path = "cache_cli_mount_tests.rs"]
mod tests;
