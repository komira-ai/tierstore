//! What a start of `tierstore fs` does before a frontend serves: the part that has no mount in it,
//! so that the FUSE frontend (`run.rs`, Linux) and an NFS frontend call the same code. It compiles
//! on Linux, and on every target in the tests.
//!
//! A start, in order: the runtime directory is made, and the mount point for a new mount (the
//! mount of this boot, which may be up and served by no one until the start serves, is not
//! touched); the runtime directory
//! gets a table of tree numbers (afresh, or, for an NFS mount that outlives the server, the one the
//! mount of this boot left, see [`Identity`]); the backing table an earlier release kept for a mount that is gone is removed; the
//! core is made, calling the node's cache and tree store it is given (`fills.rs`: `Calls`); the
//! attachments the file holds are made again (the manifests the cache does not hold are asked of
//! it), before the frontend serves or behind it ([`Restore`]); the thread is started that tells
//! the cache which trees are attached, so that it drops the pins of any other, once the cache
//! answers (`core/live.rs`: the start does not wait for it); and the control socket is bound.
//!
//! The pieces a process that takes a connection over also needs (the directories, the core over a
//! table that was read, the control socket's error) are here too: `run.rs` calls them.

#[cfg(any(target_os = "linux", test))]
use std::io::Read as _;
#[cfg(any(target_os = "linux", test))]
use std::path::Path;
use std::sync::Arc;

use crate::MonotonicClock;

use super::attach::Attachments;
#[cfg(any(target_os = "linux", test))]
use super::backing;
use super::config::FsSettings;
use super::control::Control;
use super::core::{self, Core};
use super::fills::Calls;
use super::steps::Steps;
use super::table::{TableError, TreeTable};

/// Why a start was refused.
#[derive(Debug, thiserror::Error)]
pub(in crate::server) enum StartError {
    /// The cache directory is on a stacked file system.
    #[cfg(target_os = "linux")]
    #[error(
        "fs.cache_path {path}: the file system is {name}, a stacked one; the job's overlay above \
         the mount would pass the kernel's depth of stacking; put the cache on XFS or ext4"
    )]
    Stacked {
        /// The cache directory.
        path: String,
        /// The kind of the file system.
        name: &'static str,
    },
    /// Something the start needs could not be done.
    #[error("{what}: {source}")]
    Io {
        /// What was being done.
        what: String,
        /// What the system said.
        source: std::io::Error,
    },
    /// The table of tree numbers could not be made.
    #[error("{0}")]
    Table(#[from] TableError),
    /// The record of the `INIT` handshake could not be read or written.
    #[cfg(target_os = "linux")]
    #[error("{0}")]
    Record(#[from] super::init_record::RecordError),
    /// The hand-over of the mount from the running instance failed.
    #[cfg(target_os = "linux")]
    #[error("{0}")]
    Handover(#[from] super::handover::HandoverError),
    /// The one hand-over of the mount with the sockets failed after the running instance's `done`
    /// (its `bye` did not come).
    #[cfg(target_os = "linux")]
    #[error("{0}")]
    Handoff(#[from] crate::server::handoff::HandoffError),
    /// The stage directory of the put directory could not be used.
    #[cfg(target_os = "linux")]
    #[error("fs.put: {0}")]
    Put(#[from] super::put::OpenError),
    /// Requests of the connection stayed unanswered after a restart on a kernel that cannot send
    /// them again, and the connection was aborted so that they fail; the unit starts again.
    #[cfg(target_os = "linux")]
    #[error("the connection was aborted: requests the process before read stayed unanswered")]
    Aborted,
}

impl StartError {
    /// The exit status of a start that this refused: 3 for a cache on a stacked file system, as
    /// for a cache directory whose file system fails the check of the cache, else 1: the exit
    /// status of the one process whose mount did not start (`cli.rs`, Linux).
    #[cfg(any(target_os = "linux", test))]
    pub(in crate::server) fn status(&self) -> u8 {
        #[cfg(target_os = "linux")]
        if matches!(self, Self::Stacked { .. }) {
            return 3;
        }
        1
    }
}

/// The error of `what` failing with `source`.
pub(super) fn io(what: impl Into<String>) -> impl FnOnce(std::io::Error) -> StartError {
    let what = what.into();
    move |source| StartError::Io { what, source }
}

/// An id for this mount: sixteen random bytes as hex, which the pins are made under.
#[cfg(any(target_os = "linux", test))]
fn new_mount_id() -> Result<String, StartError> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut random| random.read_exact(&mut bytes))
        .map_err(io("reading /dev/urandom"))?;
    Ok(hex::encode(bytes))
}

/// Removes the file at `path`, which a mount that is gone left; none is no fault.
#[cfg(any(target_os = "linux", test))]
fn remove_stale(path: &Path) -> Result<(), StartError> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(StartError::Io {
            what: format!("removing {}", path.display()),
            source: error,
        }),
        _ => Ok(()),
    }
}

/// Whose mount a start is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Identity {
    /// A new mount, with a new connection: the table of tree numbers is made afresh and the mount
    /// id is random (FUSE).
    #[cfg(any(target_os = "linux", test))]
    Fresh,
    /// The mount of this boot, which a restart of the server does not end: the table of tree
    /// numbers is reopened when it is of this epoch (a nonzero hash of the boot), and the mount id
    /// is the epoch, so that the pins of the earlier start stay this mount's (NFS).
    Boot(u32),
}

/// When a start makes the attachments of the file again (`core/restore.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Restore {
    /// Before the frontend serves: the start returns once they are made (FUSE, whose kernel keeps
    /// the requests of a restart and has no timeout).
    Before,
    /// Behind the serving, on a thread of their own: the start returns at once (NFS, whose
    /// clients' kernel marks the mount dead once the server has not answered for the dead
    /// timeout).
    Behind,
}

/// Makes the runtime directory.
pub(super) fn create_runtime_dir(settings: &FsSettings) -> Result<(), StartError> {
    std::fs::create_dir_all(&settings.runtime_dir).map_err(io(format!(
        "fs.runtime_dir {}",
        settings.runtime_dir.display()
    )))
}

/// Makes the mount point. A mount point that is a live mount of a connection taken over must not be
/// made (it is a `stat` of the mount): only a start that mounts calls this.
pub(super) fn create_mount_point(settings: &FsSettings) -> Result<(), StartError> {
    std::fs::create_dir_all(&settings.mountpoint).map_err(io(format!(
        "fs.mountpoint {}",
        settings.mountpoint.display()
    )))
}

/// A core over `table` for the mount `mount_id`, with the attachments the file holds made again
/// (before it is given, or behind the serving: `restore`), the thread that tells the cache which
/// trees are attached started (`core/live.rs`), and the thread that detaches the trees a lookup
/// attached once they are idle (`fs.tree_idle_secs`) started.
/// `generation`, which numbers the file handles, exists
/// only on Linux (and in tests), since only the FUSE frontend has file handles.
/// `count_lookups` is whether the core counts the lookups of its inodes (a frontend that is told
/// when they are forgotten, FUSE), or drops a tree when it is detached (one that is not told).
/// `reach` is the node's cache and tree store, which the core calls.
pub(super) fn core_of(
    (settings, reach): (&FsSettings, &Calls),
    table: TreeTable,
    mount_id: String,
    #[cfg(any(target_os = "linux", test))] generation: u32,
    (count_lookups, restore): (bool, Restore),
) -> Result<Arc<Core>, StartError> {
    let fills = reach.core(settings);
    let clock = Arc::new(MonotonicClock::new());
    let mut steps = Steps::new(clock.clone());
    let core = Arc::new(Core::new(
        core::Settings {
            owner: settings.owner,
            cache_path: settings.cache_path.clone(),
            mountpoint: settings.mountpoint.clone(),
            mount_id,
            #[cfg(any(target_os = "linux", test))]
            generation,
            count_lookups,
            tree_idle: settings.tree_idle,
            tree_list_ram_bytes: settings.tree_list_ram_bytes,
            read_buffers: settings.read_buffers,
            clock,
        },
        fills,
        table,
        &settings.runtime_dir,
    ));
    // Before the attachments are made again: a fill of one may start a pass of the eviction.
    core.defer_eviction();
    core.use_limits(crate::server::runtime::limits::manager().clone());
    let saved =
        Attachments::saved(&settings.runtime_dir).map_err(io("reading the attachments file"))?;
    let restored = saved.len();
    match restore {
        Restore::Before => {
            core.restore(saved, settings.reattach_concurrency);
            let _ = steps.done(&format!(
                "making the {restored} attachments of the file again"
            ));
        }
        Restore::Behind => core
            .restore_behind(saved, settings.reattach_concurrency)
            .map_err(io("starting the thread that makes the attachments again"))?,
    }
    core.tell_live_later().map_err(io(
        "starting the thread that tells the cache the mount's pins",
    ))?;
    core.sweep_idle(core::look_every(settings.tree_idle))
        .map_err(io("starting the thread that detaches idle trees"))?;
    Ok(core)
}

/// The text `what` names: the control socket's path in an error.
pub(super) fn control_error(settings: &FsSettings) -> impl FnOnce(std::io::Error) -> StartError {
    io(format!(
        "fs.control_socket {}",
        settings.control_socket.display()
    ))
}

/// What a start makes before a frontend serves: the core, and the control socket it is driven by.
pub(super) struct Setup {
    /// The core a frontend serves from.
    pub core: Arc<Core>,
    /// The id of this mount, which the pins are made under.
    #[cfg(target_os = "linux")]
    pub mount_id: String,
    /// The control socket; it is closed when this is dropped.
    pub _control: Control,
    /// Whether the table of tree numbers of an earlier start was reopened.
    pub reopened: bool,
}

impl Setup {
    /// Does what [`Setup::start`] needs to be able to do, without changing what a running
    /// instance holds, so that a start that would fail fails before it has taken that instance's
    /// listening socket (the instance ends once it has handed the socket over): the runtime
    /// directory is made, it and the directory of the control socket may be written, and the table
    /// of tree numbers and the attachments file, if they are there, can be opened. Nothing at the
    /// mount point is touched: it may be the live mount of the instance that hands over, which
    /// serves no more, so a `stat` of it would wait for this process to serve
    /// ([`create_mount_point`]).
    ///
    /// # Errors
    /// [`StartError`]: what `start` would fail with.
    pub(super) fn preflight(settings: &FsSettings) -> Result<(), StartError> {
        create_runtime_dir(settings)?;
        let may = rustix::fs::Access::WRITE_OK | rustix::fs::Access::EXEC_OK;
        let control = &settings.control_socket;
        let places = [
            ("fs.runtime_dir", settings.runtime_dir.as_path()),
            (
                "fs.control_socket",
                control.parent().unwrap_or(&settings.runtime_dir),
            ),
        ];
        for (key, dir) in places {
            rustix::fs::access(dir, may)
                .map_err(|errno| io(format!("{key}: {}", dir.display()))(errno.into()))?;
        }
        TreeTable::check(&settings.runtime_dir)?;
        Attachments::saved(&settings.runtime_dir).map_err(io("reading the attachments file"))?;
        Ok(())
    }

    /// Does what a start does up to a frontend's mount, with a core that asks the node's cache and
    /// tree store by `reach`. `count_lookups` is whether the core counts the lookups of its inodes
    /// (a frontend that is told when they are forgotten, FUSE), or drops a tree when it is detached
    /// (one that is not told). `control` is the control socket's listening socket when the image
    /// this process executed from handed it over, bound at `fs.control_socket`; without it the
    /// socket is bound there. `restore` is when the attachments of the file are made again.
    ///
    /// # Errors
    /// [`StartError`]: why nothing was made.
    pub(super) fn start(
        (settings, reach): (&FsSettings, &Calls),
        (count_lookups, restore): (bool, Restore),
        identity: Identity,
        control: Option<std::os::unix::net::UnixListener>,
    ) -> Result<Self, StartError> {
        create_runtime_dir(settings)?;
        let (table, reopened, mount_id) = match identity {
            // A new mount: its mount point is made. The mount of this boot is not touched here: it
            // may be up, served by no one until this start serves (NFS makes its mount point only
            // where it mounts, `nfs/run.rs`).
            #[cfg(any(target_os = "linux", test))]
            Identity::Fresh => {
                create_mount_point(settings)?;
                (
                    TreeTable::create(&settings.runtime_dir)?,
                    false,
                    new_mount_id()?,
                )
            }
            Identity::Boot(epoch) => {
                let (table, reopened) = TreeTable::open_or_create(&settings.runtime_dir, epoch)?;
                (table, reopened, format!("nfs-{epoch:08x}"))
            }
        };
        // The backing ids of an earlier mount belong to its connection, which is gone.
        #[cfg(any(target_os = "linux", test))]
        remove_stale(&settings.runtime_dir.join(backing::FILE))?;
        let core = core_of(
            (settings, reach),
            table,
            mount_id.clone(),
            #[cfg(any(target_os = "linux", test))]
            1,
            (count_lookups, restore),
        )?;
        let control = match control {
            Some(listener) => {
                Control::serve_on(Arc::clone(&core), listener, &settings.control_socket)
            }
            None => Control::serve(
                Arc::clone(&core),
                &settings.control_socket,
                settings.client_group,
            ),
        }
        .map_err(control_error(settings))?;
        Ok(Self {
            core,
            #[cfg(target_os = "linux")]
            mount_id,
            _control: control,
            reopened,
        })
    }
}

/// The signals that end the process, caught: what the tests' loops of a mount served alone
/// (`launch.rs`, `nfs/run.rs`) wait on.
#[cfg(test)]
pub(super) struct Signals {
    term: tokio::signal::unix::Signal,
    int: tokio::signal::unix::Signal,
}

#[cfg(test)]
impl Signals {
    /// Catches SIGTERM and SIGINT from now on: one that comes before [`Signals::wait`] is kept.
    /// This must run inside a Tokio runtime.
    pub(super) fn install() -> Result<Self, StartError> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            term: signal(SignalKind::terminate()).map_err(io("handling SIGTERM"))?,
            int: signal(SignalKind::interrupt()).map_err(io("handling SIGINT"))?,
        })
    }

    /// Waits for SIGTERM or SIGINT.
    pub(super) async fn wait(&mut self) {
        let _ =
            futures::future::select(Box::pin(self.term.recv()), Box::pin(self.int.recv())).await;
    }
}

#[cfg(test)]
#[path = "start_tests.rs"]
mod tests;
