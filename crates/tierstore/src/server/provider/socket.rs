//! The file of the provider's socket (`listener`): bound at a name of its own beside the path,
//! with mode 0600, then renamed over the path, so that the path leads to a socket that answers
//! at every moment: to the file an instance before left there (which still answers while that
//! instance lingers through a hand-over), then to the new one. It is removed by the instance
//! that made it when it goes, if the name still leads to it, so that the removal by an instance
//! that is going cannot take the file of the one that took over; the instance that lingers looks
//! whether it still does ([`SocketFile::is_at_path`]).

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::net::UnixListener;

/// How long the listener waits after the socket could not be bound before it tries again.
pub(super) const REBIND_PAUSE: Duration = Duration::from_secs(1);

/// The socket file this process made, and removed when it is dropped if the name still leads to
/// it.
pub(super) struct SocketFile {
    path: PathBuf,
    identity: (u64, u64),
}

impl SocketFile {
    /// What the name `path` leads to now: its device and inode.
    fn identity_of(path: &Path) -> Option<(u64, u64)> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        Some((meta.dev(), meta.ino()))
    }

    /// Whether the path still leads to this file: no other process's socket replaced it.
    pub(super) fn is_at_path(&self) -> bool {
        Self::identity_of(&self.path) == Some(self.identity)
    }
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        if Self::identity_of(&self.path) == Some(self.identity) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The binds of this process, for the name each binds at first.
static BINDS: AtomicU64 = AtomicU64::new(0);

/// Binds `path`, replacing whatever file is there, with mode 0600: the listener, and the file,
/// which is removed when it is dropped if the name still leads to it. The socket is bound at a
/// name of its own in the same directory and renamed over `path` (see the module); a failure
/// removes that name.
pub(super) fn bind_socket(path: &Path) -> std::io::Result<(UnixListener, SocketFile)> {
    let n = BINDS.fetch_add(1, Ordering::Relaxed);
    let fresh = path.with_file_name(format!(".p{}-{n}", std::process::id()));
    let bound = bind_at(&fresh, path);
    if bound.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    bound
}

/// Binds `fresh`, sets its mode and renames it over `path`.
fn bind_at(fresh: &Path, path: &Path) -> std::io::Result<(UnixListener, SocketFile)> {
    let listener = UnixListener::bind(fresh)?;
    std::fs::set_permissions(fresh, std::fs::Permissions::from_mode(0o600))?;
    let identity = SocketFile::identity_of(fresh).unwrap_or_default();
    std::fs::rename(fresh, path)?;
    let file = SocketFile {
        path: path.to_owned(),
        identity,
    };
    Ok((listener, file))
}

/// Waits `pause` if `wanted`; never otherwise.
pub(super) async fn pause_if(wanted: bool, pause: Duration) {
    if wanted {
        tokio::time::sleep(pause).await;
    } else {
        std::future::pending::<()>().await;
    }
}

#[cfg(test)]
#[path = "socket_tests.rs"]
mod tests;
