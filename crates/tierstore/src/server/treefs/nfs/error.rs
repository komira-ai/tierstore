//! Why the NFS frontend did not start, or did not stop cleanly.

use std::net::SocketAddr;
use std::path::PathBuf;

use crate::server::treefs::start::StartError;

/// A failure of the NFS frontend.
#[derive(Debug, thiserror::Error)]
pub(in crate::server) enum NfsError {
    /// What a start does before a frontend serves failed.
    #[error("{0}")]
    Start(#[from] StartError),
    /// The address could not be listened on.
    #[error("fs.nfs.listen {address}: {source}")]
    Listen {
        /// The address.
        address: SocketAddr,
        /// What the system said.
        source: std::io::Error,
    },
    /// A command could not be run at all.
    #[error("running {command}: {source}")]
    Run {
        /// The program.
        command: String,
        /// What the system said.
        source: std::io::Error,
    },
    /// The mount user is not a user of this machine.
    #[error("fs.nfs.mount_user {user}: {said}")]
    User {
        /// The name.
        user: String,
        /// What was found.
        said: String,
    },
    /// The mount point belongs to someone else than the mount user, who could not mount on it.
    #[error(
        "fs.mountpoint {path} is owned by uid {owner}, not by the mount user (uid {user}); \
         give it to that user"
    )]
    MountPointOwner {
        /// The mount point.
        path: PathBuf,
        /// Its owner.
        owner: u32,
        /// The mount user.
        user: u32,
    },
    /// The process is not the mount user and is not root, who could run the mount as that user.
    #[error(
        "this process is uid {euid} and fs.nfs.mount_user {user} is uid {uid}: only root runs a \
         mount as another user"
    )]
    NotThatUser {
        /// The user of the process.
        euid: u32,
        /// The mount user's name.
        user: String,
        /// The mount user's uid.
        uid: u32,
    },
    /// The mount did not succeed in the time it is tried for.
    #[error("mounting {path} did not succeed in {tries} tries: {said}")]
    Mount {
        /// The mount point.
        path: PathBuf,
        /// How many times it was tried.
        tries: u32,
        /// What the last try said.
        said: String,
    },
    /// The mount point the kernel holds could not be set aside and made again.
    #[error("setting {path} aside and making it again: {source}")]
    SetAside {
        /// The mount point.
        path: PathBuf,
        /// What the system said.
        source: std::io::Error,
    },
    /// The hand-off of the listening socket failed.
    #[error("{0}")]
    Handoff(#[from] crate::server::handoff::HandoffError),
    /// The identity of the boot could not be read, so a mount of this boot cannot be told from an
    /// earlier one.
    #[error("the identity of this boot: {0}")]
    Boot(String),
    /// The NFS server of the `fs` interface of the one process stopped by itself: the process
    /// unmounted and ends in failure, so that launchd starts it again.
    #[error("{0}")]
    Stopped(String),
    /// The unmount did not succeed.
    #[error("unmounting {path}: {said}")]
    Unmount {
        /// The mount point.
        path: PathBuf,
        /// What it said.
        said: String,
    },
}

/// What `mount_nfs` says (`strerror` of `EBUSY`) when `mount(2)` refuses the mount point.
const BUSY: &str = "Resource busy";

impl NfsError {
    /// Whether this is a mount whose last try was refused because the mount point was busy: the
    /// kernel holds it (`mount.rs`), when the listing has nothing there.
    pub(super) fn mount_point_busy(&self) -> bool {
        matches!(self, Self::Mount { said, .. } if said.contains(BUSY))
    }
}
