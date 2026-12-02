//! The watch of the mount: what a look finds of the device and of the kernel's table of mounts,
//! what `/readyz` is told, and when the watch ends. Over a stand-in for the device (a socket,
//! which a shutdown makes say what an aborted connection says) and a table the test writes.

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tierstore_testkit::dir::TestDir;

use super::{Health, Look, Seen, connected, watch};
use crate::server::handoff::Claim;
use crate::server::treefs::run::Kernel;

/// A look at the mount point `<dir>/mnt` with the table `<dir>/mountinfo` holding `info`, for the
/// connection `connection`, and the far end of its device.
fn look_of(dir: &TestDir, info: &str, connection: Option<u64>) -> (Look, UnixDatagram) {
    let table = dir.path().join("mountinfo");
    std::fs::write(&table, info).unwrap();
    let (device, far) = UnixDatagram::pair().unwrap();
    let look = Look {
        kernel: Kernel {
            mountinfo: table,
            connections: dir.path().join("connections"),
            device: |_| Ok(()),
        },
        mountpoint: dir.path().join("mnt"),
        connection,
        device: OwnedFd::from(device),
    };
    (look, far)
}

/// The line of the table for a mount of type `fstype` at `at`, from the device `0:<minor>`.
fn line(at: &Path, minor: u64, fstype: &str) -> String {
    format!("36 24 0:{minor} / {} rw - {fstype} src rw\n", at.display())
}

/// Shuts the device of `look`, as the kernel's abort of its connection makes the device say.
fn abort(look: &Look) {
    let copy = UnixDatagram::from(look.device.try_clone().unwrap());
    copy.shutdown(std::net::Shutdown::Both).unwrap();
}

/// Asserts what each look finds: its own mount at the mount point; nothing there; another file
/// system there; another connection of this file system covering it; a table that cannot be
/// read; and an aborted device, whatever the table says. Catches a watch that takes a dead
/// connection, or a mount that is not the process's own, for a served mount.
#[test]
fn a_look_tells_its_own_live_mount_from_every_other_state() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-health-look");
    let point = dir.path().join("mnt");
    let shown = point.display().to_string();
    let ours = line(&point, 77, "fuse.tierstore-fs");
    let (look, _far) = look_of(&dir, &ours, Some(77));
    assert!(connected(&look.device).unwrap());
    assert_eq!(look.look(), Seen::Ours);

    std::fs::write(
        &look.kernel.mountinfo,
        line(&point, 77, "fuse.tierstore-fs").replace(&shown, "/elsewhere"),
    )
    .unwrap();
    assert_eq!(look.look(), Seen::Problem(format!("not mounted: {shown}")));

    std::fs::write(
        &look.kernel.mountinfo,
        format!("{ours}{}", line(&point, 50, "ext4")),
    )
    .unwrap();
    assert_eq!(
        look.look(),
        Seen::Problem(format!("not tierstore's mount: {shown} has ext4 src"))
    );

    std::fs::write(
        &look.kernel.mountinfo,
        format!("{ours}{}", line(&point, 78, "fuse.tierstore-fs")),
    )
    .unwrap();
    assert_eq!(
        look.look(),
        Seen::Problem(format!(
            "not this process's mount: {shown} has the connection 78, this process serves 77"
        ))
    );

    std::fs::remove_file(&look.kernel.mountinfo).unwrap();
    assert!(matches!(look.look(), Seen::Unknown(why) if why.contains("cannot be read")));

    std::fs::write(&look.kernel.mountinfo, &ours).unwrap();
    abort(&look);
    assert!(!connected(&look.device).unwrap());
    assert_eq!(look.look(), Seen::Aborted);
}

/// Asserts that a look of a start that saw no mount of this file system at the mount point looks
/// at the device alone, and that a table line of a device with no minor number is taken as the
/// process's own. Catches a node made unready by a table it has nothing to tell its mount by.
#[test]
fn a_look_with_no_connection_looks_at_the_device_alone() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-health-alone");
    let (look, _far) = look_of(&dir, "", None);
    assert_eq!(look.look(), Seen::Ours);
    abort(&look);
    assert_eq!(look.look(), Seen::Aborted);

    let point = dir.path().join("mnt");
    let odd = format!(
        "36 24 none / {} rw - fuse.tierstore-fs src rw\n",
        point.display()
    );
    let (look, _far) = look_of(&dir, &odd, Some(77));
    assert_eq!(look.look(), Seen::Ours);
}

/// Asserts what `/readyz` is told: none while the mount is the process's own, the reason while it
/// is not, a reason for an aborted connection, and nothing changed by a look that could not be
/// made; and that only an aborted connection is reported as one. Catches a `/readyz` that keeps a
/// reason after the mount is served again, or loses one on a look that failed.
#[test]
fn health_says_the_last_reason_and_clears_it_when_the_mount_is_served_again() {
    let health = Health::default();
    let point = PathBuf::from("/run/tierstore/fs");
    assert_eq!(health.problem(), None);
    assert!(!health.note(&Seen::Problem("not mounted: x".to_owned()), &point));
    assert_eq!(health.problem().as_deref(), Some("not mounted: x"));
    assert!(!health.note(&Seen::Unknown("no table".to_owned()), &point));
    assert_eq!(health.problem().as_deref(), Some("not mounted: x"));
    assert!(!health.note(&Seen::Problem("not mounted: x".to_owned()), &point));
    assert!(!health.note(&Seen::Ours, &point));
    assert_eq!(health.problem(), None);
    assert!(!health.note(&Seen::Ours, &point));
    assert!(health.note(&Seen::Aborted, &point));
    assert_eq!(
        health.problem().as_deref(),
        Some("not served: the connection of /run/tierstore/fs was aborted")
    );
}

/// Asserts when the watch ends, on a paused clock: not while the mount is the process's own (a
/// problem is noted and the watch goes on), not while a taker of the one hand-over is at it, and
/// at the first look after the connection is aborted; and never once the mount was given up.
/// Catches a watch that ends a healthy process, or one that watches the mount its successor
/// serves.
#[tokio::test(start_paused = true)]
async fn the_watch_ends_at_an_aborted_connection_and_not_otherwise() {
    let every = Duration::from_secs(5);
    let dir = TestDir::under(std::env::temp_dir(), "tfs-health-watch");
    let point = dir.path().join("mnt");
    let (look, _far) = look_of(&dir, &line(&point, 77, "fuse.tierstore-fs"), Some(77));
    let table = look.kernel.mountinfo.clone();
    let device = look.device.try_clone().unwrap();
    let health = Arc::new(Health::default());
    let claim = Arc::new(Claim::default());
    let watching = tokio::spawn(watch(look, Arc::clone(&health), Arc::clone(&claim), every));
    tokio::time::sleep(every * 2).await;
    assert!(!watching.is_finished());
    assert_eq!(health.problem(), None);

    std::fs::write(&table, line(&point, 78, "fuse.tierstore-fs")).unwrap();
    tokio::time::sleep(every).await;
    assert!(
        health
            .problem()
            .is_some_and(|why| why.starts_with("not this process's mount"))
    );
    assert!(!watching.is_finished());

    // A taker is at the mount: no look is made, and the aborted device is not seen.
    assert_eq!(claim.claim(), crate::server::handoff::Holding::Here);
    UnixDatagram::from(device.try_clone().unwrap())
        .shutdown(std::net::Shutdown::Both)
        .unwrap();
    tokio::time::sleep(every * 2).await;
    assert!(!watching.is_finished());
    claim.release();
    // On the paused clock: the next look, one tick on, finds the connection aborted.
    tokio::time::timeout(every * 2, watching)
        .await
        .expect("the watch ends at the next look")
        .unwrap();
    assert!(
        health
            .problem()
            .is_some_and(|why| why.contains("was aborted"))
    );

    // Given up: the watch looks no more, and never ends.
    let (look, _far) = look_of(&dir, &line(&point, 77, "fuse.tierstore-fs"), Some(77));
    let given = Arc::new(Claim::default());
    given.give_up();
    let watching = tokio::spawn(watch(look, Arc::new(Health::default()), given, every));
    tokio::time::sleep(every * 3).await;
    assert!(!watching.is_finished());
    watching.abort();
}
