//! The watch of the mount of the `fs` interface on Linux: whether the connection this process
//! serves is still up, and whether it is the mount a lookup of `fs.mountpoint` reaches, so that a
//! node whose mount is dead or not its own does not answer `/readyz` 200.
//!
//! A connection the kernel aborted (by its `abort` file, as a fresh start of another instance did
//! to the mount it found, or because its last descriptor was closed) answers every request
//! `ENOTCONN`, and its device says so to `poll(2)` (`POLLERR`, which `fuse_dev_poll` gives once
//! the connection is not connected): no request on it can be answered again, so the process ends
//! in failure and its unit starts it again, on a new mount (`Served::serve`, `interface.rs`). A
//! connection that is up but is not the mount at the mount point (nothing is mounted there,
//! another file system is, or another connection of this file system covers it: the number of
//! the connection, the minor number of the mount's device, is the one the kernel's table showed
//! at the mount point when the start got the mount) is said to
//! `/readyz` as the reason the node is not ready, `503` with it, and the process goes on: the next
//! look that finds its own mount there makes it ready again.
//!
//! A look reads the device's state and the kernel's table of mounts (`/proc/self/mountinfo`), and
//! nothing through the mount point: a lookup there is a request to this process, which waits for
//! ever on a mount whose descriptor a process holds and does not read (`docs/design/
//! one-service.md`, decision 2). A look is made once at the end of each start, before the service
//! manager is told the unit is ready, and every [`WATCH_EVERY`] while the process holds the mount;
//! none is made while a taker of the one hand-over is at it, and none once it was given up.

use std::os::fd::{AsFd as _, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};

use crate::server::handoff::{Claim, Holding};

use super::recover;
use super::run::Kernel;

/// The time between two looks of the watch.
pub(super) const WATCH_EVERY: Duration = Duration::from_secs(5);

/// Whether the connection of the FUSE device `device` is up: `false` once the kernel says it is
/// not (`POLLERR`), or that the descriptor is no longer one (`POLLHUP`, `POLLNVAL`: a stand-in
/// for the device that was shut). `poll` waits for nothing and reads nothing of the device.
///
/// # Errors
/// What the system said when it could not be asked.
pub(super) fn connected(device: &OwnedFd) -> std::io::Result<bool> {
    let borrowed = device.as_fd();
    let mut fds = [PollFd::new(&borrowed, PollFlags::IN)];
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    poll(&mut fds, Some(&now))?;
    let down = PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL;
    Ok(!fds[0].revents().intersects(down))
}

/// What one look found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    /// The connection is up and is the mount at the mount point.
    Ours,
    /// The connection is up, and this is why the mount point is not it: the reason `/readyz`
    /// gives.
    Problem(String),
    /// The kernel aborted the connection.
    Aborted,
    /// The device or the table of mounts could not be read, for this reason: nothing is changed.
    Unknown(String),
}

/// What a look needs: where the kernel shows its mounts, the mount point, the number of the
/// connection this process serves (none where the table showed no mount of this file system at
/// the mount point when the start got it: then the device alone is looked at), and a descriptor
/// of its device.
pub(super) struct Look {
    pub(super) kernel: Kernel,
    pub(super) mountpoint: PathBuf,
    pub(super) connection: Option<u64>,
    pub(super) device: OwnedFd,
}

impl Look {
    /// Looks once.
    pub(super) fn look(&self) -> Seen {
        match connected(&self.device) {
            Ok(true) => {}
            Ok(false) => return Seen::Aborted,
            Err(why) => return Seen::Unknown(format!("the device cannot be asked: {why}")),
        }
        // A start that saw no mount of this file system at the mount point has nothing to tell its
        // own by: the device alone is looked at.
        let Some(own) = self.connection else {
            return Seen::Ours;
        };
        let info = match std::fs::read_to_string(&self.kernel.mountinfo) {
            Ok(info) => info,
            Err(why) => {
                let at = self.kernel.mountinfo.display();
                return Seen::Unknown(format!("{at} cannot be read: {why}"));
            }
        };
        let point = self.mountpoint.display();
        let ours = format!("fuse.{}", super::serving::NAME);
        match recover::shown_at(&info, &self.mountpoint) {
            None => Seen::Problem(format!("not mounted: {point}")),
            Some(shown) if shown.fstype != ours => Seen::Problem(format!(
                "not tierstore's mount: {point} has {} {}",
                shown.fstype, shown.source
            )),
            Some(shown) => match shown.minor {
                Some(there) if there != own => Seen::Problem(format!(
                    "not this process's mount: {point} has the connection {there}, this process \
                     serves {own}"
                )),
                _ => Seen::Ours,
            },
        }
    }
}

/// What the last look found, as the reason `/readyz` gives: none while the connection is the
/// mount at the mount point.
#[derive(Debug, Default)]
pub(in crate::server) struct Health {
    problem: Mutex<Option<String>>,
}

impl Health {
    /// Why the node is not ready, if the last look found a reason.
    pub(in crate::server) fn problem(&self) -> Option<String> {
        self.problem
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Notes what `seen` says, and says a change: what a look does with its finding. `true` when
    /// the connection was aborted.
    pub(super) fn note(&self, seen: &Seen, mountpoint: &Path) -> bool {
        let problem = match seen {
            Seen::Ours => None,
            Seen::Problem(why) => Some(why.clone()),
            Seen::Aborted => Some(format!(
                "not served: the connection of {} was aborted",
                mountpoint.display()
            )),
            Seen::Unknown(why) => {
                tracing::warn!("tierstore fs: the mount was not looked at: {why}");
                return false;
            }
        };
        let mut held = self.problem.lock().unwrap_or_else(PoisonError::into_inner);
        if *held != problem {
            match &problem {
                Some(why) => tracing::error!("tierstore fs: {why}"),
                None => tracing::info!("tierstore fs: the mount at {} is served again", {
                    mountpoint.display()
                }),
            }
        }
        *held = problem;
        matches!(seen, Seen::Aborted)
    }
}

/// Looks with `look` every `every` while the process holds the mount (`claim`), noting each
/// finding in `health`; returns once a look finds the connection aborted. A look is skipped while
/// a taker of the one hand-over is at the mount, and none is made once it was given up.
pub(super) async fn watch(look: Look, health: Arc<Health>, claim: Arc<Claim>, every: Duration) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match claim.holding() {
            Holding::Here => {}
            Holding::Taking => continue,
            Holding::Gone => return std::future::pending().await,
        }
        if health.note(&look.look(), &look.mountpoint) {
            return;
        }
    }
}

#[cfg(test)]
#[path = "health_tests.rs"]
mod tests;
