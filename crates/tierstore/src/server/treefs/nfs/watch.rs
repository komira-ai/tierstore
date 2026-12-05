//! The watch of the mount, while the NFS front of the `fs` interface serves on macOS: every
//! [`WATCH_EVERY`] it reads the listing of the mounts (`/sbin/mount`, which asks the kernel's table
//! and not the server), and when the export is not listed at the mount point any more it says so to
//! `/readyz` ([`MountState`]) and mounts it again, from the address this instance serves on; a
//! mount that cannot be made adds the mount's error to the reason (`not mounted: <mount point>
//! (<why>)`), look after look, until one makes it. An NFS mount of this host that the runtime
//! directory says was made from another address than this instance serves on (a hard mount of a
//! server that is gone) is unmounted first, as a start does. When another file system is mounted
//! there (not an NFS mount of `<this address>:/`), `/readyz` says so too, and the look leaves it
//! alone: it is not this process's to unmount or to cover.
//!
//! The start ([`Running::start_from`]) looks at the mount too, and makes it where it is not there;
//! a start whose mount cannot be made serves all the same, with the state of the watch not ready
//! from its first answer ([`MountState::not_mounted_because`]), so the node says why in `/readyz`
//! instead of ending and being started again by launchd, and the watch makes the mount once it can.
//! Before the watch a mount listed at the start was kept, and was never looked at again. A mount
//! that goes while the process serves (the kernel marks a hard mount dead once its server has not
//! answered for `fs.nfs.dead_timeout`, and the dead mount is then unmounted; an unmount by hand)
//! left a node that answered `/readyz` 200 with no mount, on which no job could read its tree. With the watch such a node answers
//! `/readyz` 503 `not mounted: <mount point>` until the mount is made again, and makes it again
//! within one look. A listing that cannot be read changes nothing: the look after it decides.
//!
//! A mount whose tries for `fs.nfs.mount_wait` end with `mount_nfs` refusing it as busy while the
//! listing has nothing at the mount point (the kernel holds the directory there: the forced
//! unmount of a mount it marked dead has begun and not ended, `mount.rs`) is made on a new
//! directory at the same path, the held one set aside beside it, so that the trees come back with
//! no restart of the process, whether or not the kernel's unmount ever ends. Before this, every look tried `mount_nfs` again and was
//! refused again, and the node stayed not ready.
//!
//! A look runs on a thread that may block, as every command of the mount does, and holds the turn
//! of the watch while it runs: the leave and the hand-over to the next image end the watch
//! ([`Watcher::end`]) and wait for a look in flight to end first, so that no look mounts again
//! after the leave has unmounted, or while the next image takes the mount over.
//!
//! [`Running::start_from`]: super::run::Running::start_from

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::mount::{AtPoint, Mounter};

/// The time between two looks of the watch of a process.
pub(super) const WATCH_EVERY: Duration = Duration::from_secs(5);

/// What the last look of the watch found at the mount point, as the reason `/readyz` gives: none
/// while the export is listed there.
pub(super) struct MountState {
    mountpoint: PathBuf,
    problem: Mutex<Option<String>>,
}

impl MountState {
    /// The state of the mount at `mountpoint`, listed: a start that serves has made the mount, or
    /// found it.
    pub(super) fn listed(mountpoint: &Path) -> Arc<Self> {
        Arc::new(Self {
            mountpoint: mountpoint.to_owned(),
            problem: Mutex::new(None),
        })
    }

    /// Notes the reason the node is not ready, or none.
    fn set(&self, problem: Option<String>) {
        *self
            .problem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = problem;
    }

    /// Why the node is not ready: `not mounted: <mount point>` while the last look found nothing
    /// mounted there (with ` (<why>)` once a mount of it failed), `not tierstore's mount: <mount
    /// point> has <line of the listing>` while it found another file system there; none while the
    /// export is listed.
    pub(super) fn problem(&self) -> Option<String> {
        self.problem
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The state of the mount at `mountpoint`, not mounted, because of `why`: a start that serves
    /// without the mount it could not make.
    pub(super) fn not_mounted_because(mountpoint: &Path, why: &str) -> Arc<Self> {
        let state = Self::listed(mountpoint);
        state.set(Some(state.not_mounted_for(why)));
        state
    }

    /// The reason of a mount point with nothing mounted.
    fn not_mounted(&self) -> String {
        format!("not mounted: {}", self.mountpoint.display())
    }

    /// The reason of a mount point with nothing mounted that could not be mounted, for `why`, on
    /// one line.
    fn not_mounted_for(&self, why: &str) -> String {
        format!("{} ({})", self.not_mounted(), one_line(why))
    }

    /// The reason of a mount point with another file system, `line`.
    fn not_ours(&self, line: &str) -> String {
        format!(
            "not tierstore's mount: {} has {}",
            self.mountpoint.display(),
            line.trim()
        )
    }
}

/// What one look of the watch found, and did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Looked {
    /// The export is listed at the mount point.
    Listed,
    /// It was not listed, and was mounted again.
    Mounted,
    /// It was not listed, and the mount failed, for this reason: the next look tries again.
    NotMounted(String),
    /// Another file system is mounted there, this line of the listing: it is left alone.
    NotOurs(String),
    /// The listing could not be read, for this reason: nothing is changed.
    Unknown(String),
}

impl std::fmt::Display for Looked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Listed => write!(f, "the mount is listed"),
            Self::Mounted => write!(f, "the mount was gone and is made again"),
            Self::NotMounted(why) => write!(f, "the mount is gone and was not made again: {why}"),
            Self::NotOurs(line) => write!(f, "another file system is mounted there: {line}"),
            Self::Unknown(why) => write!(f, "the mounts could not be listed: {why}"),
        }
    }
}

/// What a look needs: the mounter of the start, where the export is served, where the address of
/// a mount is recorded, and the state `/readyz` reads.
#[derive(Clone)]
pub(super) struct Watch {
    pub(super) mounter: Mounter,
    pub(super) address: SocketAddr,
    pub(super) runtime_dir: PathBuf,
    pub(super) state: Arc<MountState>,
    /// Whether the mount at the mount point is this process's: the start made it or kept it, or a
    /// look made it. A mount of this process is never taken for a stale one, whatever the record
    /// of its address says (a record that could not be written keeps an older address).
    pub(super) owns: Arc<AtomicBool>,
}

impl Watch {
    /// One look: reads the listing of the mounts; a mount point with nothing listed is noted as
    /// not mounted and mounted again (as the mount user, tried for `fs.nfs.mount_wait`), its
    /// address recorded, and noted as listed once it is, or as not mounted with the mount's error
    /// if it failed; an export of this host recorded as made from another address is unmounted
    /// and mounted the same way; one with another file system is noted as such and left alone.
    /// Each finding that is not [`Looked::Listed`] is logged.
    pub(super) fn look(&self) -> Looked {
        let point = self.mounter.mountpoint().display().to_string();
        match self.mounter.listed_at_point(self.address.ip()) {
            Ok(AtPoint::Ours) => match Mounter::made_from(&self.runtime_dir) {
                Some(was)
                    if was != self.address.to_string() && !self.owns.load(Ordering::SeqCst) =>
                {
                    self.replace(&point, &was)
                }
                _ => {
                    self.state.set(None);
                    Looked::Listed
                }
            },
            Ok(AtPoint::Other(line)) => {
                self.state.set(Some(self.state.not_ours(&line)));
                tracing::error!(
                    "tierstore fs: {point} has another file system mounted ({}): /readyz says \
                     so, and it is left alone",
                    line.trim()
                );
                Looked::NotOurs(line.trim().to_owned())
            }
            Err(why) => {
                tracing::warn!("tierstore fs: the watch of {point} cannot list the mounts: {why}");
                Looked::Unknown(why.to_string())
            }
            Ok(AtPoint::Nothing) => {
                self.state.set(Some(self.state.not_mounted()));
                tracing::error!(
                    "tierstore fs: {point} is not mounted any more: /readyz says so, and the \
                     export served on {} is mounted again",
                    self.address
                );
                self.mount(&point)
            }
        }
    }

    /// The look at an export of this host that was made from `was`, another address than this
    /// instance serves on: no one answers it, so it is unmounted and the export mounted again.
    fn replace(&self, point: &str, was: &str) -> Looked {
        self.state.set(Some(self.state.not_mounted()));
        tracing::error!(
            "tierstore fs: {point} is mounted from {was}, and this instance serves on {}: \
             /readyz says it is not mounted, and it is unmounted and mounted again",
            self.address
        );
        match self.mounter.unmount() {
            Ok(()) => self.mount(point),
            Err(why) => self.failed(&why.to_string()),
        }
    }

    /// Mounts the export again and records its address: [`Looked::Mounted`], or
    /// [`Looked::NotMounted`] with the reason in the state. A mount point the last try found
    /// busy is set aside first if the kernel holds it ([`Watch::set_aside`]).
    fn mount(&self, point: &str) -> Looked {
        match self.mounter.mount(self.address.ip(), self.address.port()) {
            Ok(()) => self.made(point),
            Err(why) if why.mount_point_busy() => self.set_aside(point, &why.to_string()),
            Err(why) => self.failed(&why.to_string()),
        }
    }

    /// The look whose mount was made: the mount is this process's, its address recorded, and
    /// `/readyz` given no reason.
    fn made(&self, point: &str) -> Looked {
        self.owns.store(true, Ordering::SeqCst);
        if let Err(why) = Mounter::record(&self.runtime_dir, self.address) {
            tracing::warn!("tierstore fs: {why}");
        }
        self.state.set(None);
        tracing::info!("tierstore fs: mounted at {point} again");
        Looked::Mounted
    }

    /// The look whose mount `mount_nfs` refused as busy at its last try, for `busy`: if the listing
    /// still has nothing at the mount point, the kernel holds the directory there (an unmount of
    /// an earlier mount that has begun and not ended, `mount.rs`), which no unmount by path
    /// reaches; the directory is set aside ([`Mounter::set_aside`]) and the export mounted on the
    /// new one. Anything listed there now is left alone, and the look fails as any other.
    fn set_aside(&self, point: &str, busy: &str) -> Looked {
        if !matches!(
            self.mounter.listed_at_point(self.address.ip()),
            Ok(AtPoint::Nothing)
        ) {
            return self.failed(busy);
        }
        match self.mounter.set_aside() {
            Ok(aside) => {
                tracing::error!(
                    "tierstore fs: {point} is held by the kernel: mount_nfs found it busy \
                     to the end of the mount wait while nothing is listed there (an unmount of an earlier mount \
                     there has not ended); it is set aside as {} and the export is mounted on a \
                     new directory at {point}",
                    aside.display()
                );
                match self.mounter.mount(self.address.ip(), self.address.port()) {
                    Ok(()) => self.made(point),
                    Err(why) => self.failed(&why.to_string()),
                }
            }
            Err(why) => self.failed(&format!("{busy}; {why}")),
        }
    }

    /// A look whose mount (or the unmount before it) failed for `why`: the reason `/readyz` gives
    /// says it, and the next look tries again.
    fn failed(&self, why: &str) -> Looked {
        self.state.set(Some(self.state.not_mounted_for(why)));
        tracing::error!("tierstore fs: {why}; the next look of the watch tries again");
        Looked::NotMounted(why.to_owned())
    }
}

/// `text` on one line: each line break, with the white space around it, becomes `; `.
pub(super) fn one_line(text: &str) -> String {
    text.split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

/// The watch running beside the NFS front: a task that looks every period until it is ended.
pub(super) struct Watcher {
    turn: Arc<tokio::sync::Mutex<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Watcher {
    /// Starts the looks of `watch`, the first after `every`.
    pub(super) fn start(watch: Watch, every: Duration) -> Self {
        let turn = Arc::new(tokio::sync::Mutex::new(()));
        let task = tokio::spawn(watching(watch, every, Arc::clone(&turn)));
        Self { turn, task }
    }

    /// Ends the watch: takes the turn, which waits for a look in flight (a look that mounts again
    /// takes at most `fs.nfs.mount_wait` and the limits of its commands), then ends the task while
    /// it holds the turn, so that no look begins after this returns.
    pub(super) async fn end(self) {
        let Self { turn, task } = self;
        let _turn = turn.lock().await;
        task.abort();
        // An aborted task ends at its next wait: the turn, which this holds, or its sleep.
        let _ = task.await;
    }
}

/// Ends the watch of a front, where it has one.
pub(super) async fn end(watcher: Option<Watcher>) {
    if let Some(watcher) = watcher {
        watcher.end().await;
    }
}

/// The loop of the watch: waits `every`, takes the turn, and looks on a thread that may block.
async fn watching(watch: Watch, every: Duration, turn: Arc<tokio::sync::Mutex<()>>) {
    loop {
        tokio::time::sleep(every).await;
        let held = Arc::clone(&turn).lock_owned().await;
        let watch = watch.clone();
        // The turn is let go only once the look has ended, on its thread (a slot of the work
        // lane), even if this task is aborted while it waits. A look that panicked has been said
        // by the panic's own line.
        let looked = crate::blocking::work(move || {
            let _held = held;
            watch.look()
        })
        .await;
        let _ = looked
            .inspect(|looked| tracing::debug!("tierstore fs: the watch of the mount: {looked}"));
    }
}
