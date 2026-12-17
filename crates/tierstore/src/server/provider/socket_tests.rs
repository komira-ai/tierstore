//! The file of the provider's socket: a stale file replaced, a newer one kept, mode 0600, or 0660
//! and of `params.client_group`, which jobscheduler's agent takes, a live socket replaced with no
//! moment the path has none, a directory in the way, and the pause of a rebind.

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::time::Duration;

use tierstore_testkit::dir::TestDir;

use super::{SocketFile, bind_socket, pause_if};

/// Asserts that a file left at the path by an instance that is gone is replaced by the socket,
/// which is mode 0600 and removed when its file is dropped; and that the file of a socket another
/// instance made at the path since is not removed by the one that made the first.
#[tokio::test]
async fn a_stale_file_is_replaced_and_a_newer_one_is_not_removed() {
    let dir = TestDir::under(std::env::temp_dir(), "provider-stale");
    let path = dir.path().join("p.sock");
    std::fs::write(&path, b"left over").unwrap();
    let (listener, file) = bind_socket(&path, None).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    drop(listener);
    drop(file);
    assert!(!path.exists());

    let first = dir.path().join("a.sock");
    let listener = std::os::unix::net::UnixListener::bind(&first).unwrap();
    let ours = SocketFile {
        path: first.clone(),
        identity: SocketFile::identity_of(&first).unwrap(),
    };
    std::fs::remove_file(&first).unwrap();
    let _newer = std::os::unix::net::UnixListener::bind(&first).unwrap();
    drop(ours);
    assert!(first.exists());
    drop(listener);
}

/// Asserts that a bind over a socket that still listens replaces it by a rename: the first's file
/// is no longer at the path, a connection to the path reaches the second, and the bind leaves no
/// other name in the directory. The first's drop leaves the second's file. It would catch a bind
/// that removes the file before it binds (a moment with no socket at the path) or that leaves its
/// first name behind.
#[tokio::test]
async fn a_live_socket_is_replaced_by_a_rename_and_the_path_always_has_one() {
    let dir = TestDir::under(std::env::temp_dir(), "provider-replace");
    let path = dir.path().join("p.sock");
    let (first, first_file) = bind_socket(&path, None).unwrap();
    assert!(first_file.is_at_path());
    let (second, second_file) = bind_socket(&path, None).unwrap();
    assert!(!first_file.is_at_path(), "the first's file was replaced");
    assert!(second_file.is_at_path());
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("p.sock")]);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let _client = tokio::net::UnixStream::connect(&path).await.unwrap();
    let (_accepted, _) = second.accept().await.unwrap();
    drop((first, first_file));
    assert!(path.exists(), "the first's drop leaves the second's file");
    drop((second, second_file));
    assert!(!path.exists());
}

/// Asserts that a path that is a directory cannot be bound: the rename over it fails, the
/// directory is left, and the name the socket was first bound at is removed.
#[tokio::test]
async fn a_directory_in_the_way_is_not_replaced() {
    let dir = TestDir::under(std::env::temp_dir(), "provider-dir");
    let path = dir.path().join("p.sock");
    std::fs::create_dir(&path).unwrap();
    assert!(bind_socket(&path, None).is_err());
    assert!(path.is_dir());
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("p.sock")]);
}

/// Asserts that a pause that is wanted ends after its time, on a paused clock, and that one that
/// is not wanted never ends.
#[tokio::test(start_paused = true)]
async fn a_pause_ends_only_when_wanted() {
    pause_if(true, Duration::from_secs(1)).await;
    let never = tokio::time::timeout(Duration::from_secs(3600), pause_if(false, Duration::ZERO));
    assert!(never.await.is_err());
}

/// A group this user may give a file: one of its groups other than its own, when it has one, so
/// that the group a file is given is not the one it would have anyway; its own otherwise.
fn a_group_of_this_user() -> u32 {
    let own = rustix::process::getegid().as_raw();
    rustix::process::getgroups()
        .unwrap()
        .into_iter()
        .map(rustix::process::Gid::as_raw)
        .find(|group| *group != own)
        .unwrap_or(own)
}

/// Asserts that a socket bound with a group is mode 0660 and of that group, and one bound without
/// is mode 0600 and of the user's own group, as before the key.
#[tokio::test]
async fn a_socket_with_a_group_is_mode_0660_and_of_that_group() {
    let dir = TestDir::under(std::env::temp_dir(), "provider-group");
    let path = dir.path().join("p.sock");
    let group = a_group_of_this_user();
    let (listener, file) = bind_socket(&path, Some(group)).unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!((meta.mode() & 0o777, meta.gid()), (0o660, group));
    drop((listener, file));
    let (_listener, _file) = bind_socket(&path, None).unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    let own = std::fs::metadata(dir.path()).unwrap().gid();
    assert_eq!((meta.mode() & 0o777, meta.gid()), (0o600, own));
}

/// Asserts that a group this user may not give a file fails the bind with the system's refusal,
/// naming the group, the key and what the node's user needs, and leaves no file at the path or
/// beside it. Root may give any group, so for root the test
/// says so and skips; CI runs the tests as a user who is not root.
#[tokio::test]
#[expect(
    clippy::disallowed_macros,
    reason = "a skipped test says why on standard error (AGENTS.md T12)"
)]
async fn a_group_this_user_may_not_give_fails_the_bind_and_leaves_no_file() {
    if rustix::process::geteuid().is_root() {
        eprintln!("skipped: root may give a file any group, so the bind is never refused");
        return;
    }
    let dir = TestDir::under(std::env::temp_dir(), "provider-foreign");
    let path = dir.path().join("p.sock");
    let mine: Vec<u32> = rustix::process::getgroups()
        .unwrap()
        .into_iter()
        .map(rustix::process::Gid::as_raw)
        .chain([rustix::process::getegid().as_raw()])
        .collect();
    let foreign = (0..).find(|group| !mine.contains(group)).unwrap();
    let refused = bind_socket(&path, Some(foreign)).map(drop).unwrap_err();
    assert_eq!(
        (refused.kind(), refused.to_string()),
        (
            std::io::ErrorKind::PermissionDenied,
            format!(
                "the socket cannot be given the group {foreign} of params.client_group: Operation \
                 not permitted (os error 1); the node's user must be a member of that group"
            )
        )
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// Asserts that jobscheduler's agent takes the provider's socket of mode 0660 in a directory of the
/// provider's user, as it takes the socket of mode 0600, by the agent's own rule ([`agent`]); and
/// that the same rule refuses that socket once others may write it, so that a rule that took
/// every socket would not pass.
#[tokio::test]
async fn the_agents_check_takes_the_socket_of_mode_0660() {
    let dir = TestDir::under(std::env::temp_dir(), "provider-agent");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = dir.path().join("p.sock");
    let user = rustix::process::geteuid().as_raw();
    let (grouped, grouped_file) = bind_socket(&path, Some(a_group_of_this_user())).unwrap();
    assert_eq!(agent::judge(&agent::found(&path), user), Ok(()));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o662)).unwrap();
    assert_eq!(
        agent::judge(&agent::found(&path), user),
        Err("can be written by others (mode 662)".to_owned())
    );
    drop((grouped, grouped_file));
    let (_alone, _alone_file) = bind_socket(&path, None).unwrap();
    assert_eq!(agent::judge(&agent::found(&path), user), Ok(()));
}

/// The check jobscheduler's agent makes of a provider's socket before it connects, as written in
/// its repository (komira-ai/jobscheduler, `crates/js-agent/src/provider/socket.rs`: `judge`, the
/// facts `Found` it judges and its two masks), and the reading of those facts its `check_socket`
/// makes. The socket must be a socket of the provider's user or root that others cannot write (its
/// group may), in a directory of root or that user that its group and others cannot write.
mod agent {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    use std::path::Path;

    /// The permission bits of a directory that let someone besides its owner write to it: group
    /// and others.
    const OTHERS_WRITE: u32 = 0o022;

    /// The permission bit of a socket that lets anyone write to it.
    const OTHERS_ONLY_WRITE: u32 = 0o002;

    /// What the agent reads of a socket file and its directory.
    #[derive(Debug, Clone, Copy)]
    pub(super) struct Found {
        socket: bool,
        uid: u32,
        mode: u32,
        dir_uid: Option<u32>,
        dir_mode: u32,
    }

    /// What the agent's `check_socket` reads of the socket at `path`.
    pub(super) fn found(path: &Path) -> Found {
        let meta = std::fs::metadata(path).unwrap();
        let dir = path.parent().unwrap_or(path);
        let (dir_uid, dir_mode) = std::fs::metadata(dir)
            .map_or((None, OTHERS_WRITE), |dir| (Some(dir.uid()), dir.mode()));
        Found {
            socket: meta.file_type().is_socket(),
            uid: meta.uid(),
            mode: meta.mode(),
            dir_uid,
            dir_mode,
        }
    }

    /// The agent's rule over what it read, for a provider that runs as `user`.
    pub(super) fn judge(found: &Found, user: u32) -> Result<(), String> {
        if !found.socket {
            return Err("not a socket".to_owned());
        }
        if ![0, user].contains(&found.uid) {
            return Err(format!(
                "belongs to user {}, neither root nor the provider's user ({user})",
                found.uid
            ));
        }
        if found.mode & OTHERS_ONLY_WRITE != 0 {
            return Err(format!(
                "can be written by others (mode {:o})",
                found.mode & 0o7777
            ));
        }
        if ![Some(0), Some(user)].contains(&found.dir_uid) {
            return Err(format!(
                "its directory belongs to {}, neither root nor the provider's user ({user})",
                found.dir_uid.map_or_else(
                    || "no user it can read".to_owned(),
                    |uid| format!("user {uid}")
                )
            ));
        }
        if found.dir_mode & OTHERS_WRITE != 0 {
            return Err(format!(
                "its directory can be written by its group or by others (mode {:o})",
                found.dir_mode & 0o7777
            ));
        }
        Ok(())
    }
}
