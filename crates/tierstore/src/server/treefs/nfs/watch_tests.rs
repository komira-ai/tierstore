//! The watch of the mount (`watch.rs`): a look over the fake mount command of `run_tests.rs`, on a
//! front started on a real loopback socket, and the loop of looks with the leave after it. No
//! assertion is about time: the loop is waited for by what it ran.

use std::sync::Arc;
use std::time::Duration;

use super::super::fixtures::{EPOCH, attached, loopback, settings};
use super::super::watch::{Looked, MountState, WATCH_EVERY, Watch, Watcher};
use super::tests::{Recorder, euid};
use super::{Leaving, Running};
use crate::server::treefs::config::FsSettings;
use crate::server::treefs::testing::Rig;

/// A front started over `runner` on the settings of a rig called `name`, mounted; the rig (whose
/// directories the settings name), its settings and the watch of its mount.
async fn started(name: &str, runner: &Arc<Recorder>) -> (Rig, Running, FsSettings, Watch) {
    let (rig, _) = attached(name);
    let fs = settings(&rig, loopback());
    let mut running = Running::start((&fs, &rig.calls()), runner.clone(), euid(), None, EPOCH)
        .await
        .unwrap();
    let watch = running.take_watch().unwrap();
    (rig, running, fs, watch)
}

/// The reason `/readyz` gives for the mount point of `settings`.
fn not_mounted(settings: &FsSettings) -> String {
    format!("not mounted: {}", settings.mountpoint.display())
}

/// Asserts that a front that mounted hands over a watch whose state is listed (no reason for
/// `/readyz`), and that a look at a mount still listed runs the listing alone and changes
/// nothing; and that a front with `fs.nfs.mount = false` has no watch.
#[tokio::test]
async fn a_look_at_a_listed_mount_runs_the_listing_alone() {
    let runner = Recorder::new(true);
    let (_rig, running, fs, watch) = started("nfs-watch-listed", &runner).await;
    assert_eq!(watch.state.problem(), None);
    let before = runner.programs().len();
    assert_eq!(watch.look(), Looked::Listed);
    assert_eq!(runner.programs()[before..], ["/sbin/mount"]);
    assert_eq!(watch.state.problem(), None);
    assert_eq!(watch.address, running.address);
    assert_eq!(watch.runtime_dir, fs.runtime_dir);
    running.leave(Leaving::Signal).await.unwrap();

    let (rig, _) = attached("nfs-watch-nomount");
    let mut unmounted = loopback();
    unmounted.mount = false;
    let fs = settings(&rig, unmounted);
    let mut running = Running::start(
        (&fs, &rig.calls()),
        Recorder::new(true),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    assert!(running.take_watch().is_none());
    running.leave(Leaving::Signal).await.unwrap();
}

/// Asserts the case of a Mac left serving with no mount: the mount a front made goes while the
/// process serves (the kernel unmounts a hard mount it marked dead after a hand-over left it
/// unanswered for longer than `fs.nfs.dead_timeout`, or someone unmounts it by hand), and the next
/// look notes it gone and
/// mounts the export again: the same mount command from the address the front serves on, the
/// address recorded for the next start, the mount listed again, and `/readyz` given no reason.
/// Before the watch, nothing looked after the start, and the node served with no mount.
#[tokio::test]
async fn a_mount_that_goes_while_the_front_serves_is_mounted_again() {
    let runner = Recorder::new(true);
    let (_rig, running, settings, watch) = started("nfs-watch-gone", &runner).await;
    let first = runner.calls()[1].clone();
    std::fs::remove_file(settings.runtime_dir.join("nfs-mounted")).unwrap();
    runner.unmounted_by_hand();
    let before = runner.programs().len();

    assert_eq!(watch.look(), Looked::Mounted);
    assert_eq!(
        runner.programs()[before..],
        ["/sbin/mount", "/sbin/mount_nfs"]
    );
    assert_eq!(runner.calls().last().unwrap(), &first);
    assert!(runner.has_mount());
    assert_eq!(
        std::fs::read_to_string(settings.runtime_dir.join("nfs-mounted")).unwrap(),
        running.address.to_string()
    );
    assert_eq!(watch.state.problem(), None);
    running.leave(Leaving::Signal).await.unwrap();
    assert_eq!(runner.programs().last().unwrap(), "/sbin/umount");
}

/// Asserts that a mount that goes and cannot be made again leaves the node not ready, with the
/// reason `not mounted: <mount point>` and the mount's error in what the look found, look after
/// look; that the look after the mount works again mounts it and ends the reason; and that a look
/// whose listing cannot be had changes nothing, whether the mount was last listed or not.
#[tokio::test]
async fn a_mount_that_cannot_be_made_again_keeps_the_node_not_ready() {
    let runner = Recorder::new(true);
    let (_rig, running, settings, watch) = started("nfs-watch-refused", &runner).await;
    runner.listing_fails(true);
    let unknown = watch.look();
    assert!(matches!(&unknown, Looked::Unknown(why) if why.starts_with("running /sbin/mount: ")));
    assert_eq!(watch.state.problem(), None);
    runner.listing_fails(false);

    runner.unmounted_by_hand();
    runner.mounts_work(false);
    let refused = Looked::NotMounted(format!(
        "mounting {} did not succeed in 3 tries: refused",
        settings.mountpoint.display()
    ));
    assert_eq!(watch.look(), refused);
    assert_eq!(watch.state.problem(), Some(not_mounted(&settings)));
    assert_eq!(watch.look(), refused);
    assert_eq!(watch.state.problem(), Some(not_mounted(&settings)));
    assert!(!runner.has_mount());

    runner.listing_fails(true);
    assert!(matches!(watch.look(), Looked::Unknown(_)));
    assert_eq!(watch.state.problem(), Some(not_mounted(&settings)));
    runner.listing_fails(false);

    runner.mounts_work(true);
    assert_eq!(watch.look(), Looked::Mounted);
    assert_eq!(watch.state.problem(), None);
    running.leave(Leaving::Signal).await.unwrap();
}

/// Asserts that a mount point where another file system is mounted (a disk image, or an NFS mount
/// of another address) makes the node not ready, with the reason `not tierstore's mount: <mount
/// point> has <line>`, and that the look leaves it alone: no unmount, no mount over it, nothing but
/// the listing run; and that once the export is listed there again the reason ends. Catches a
/// readiness that only asks whether something is mounted at the mount root.
#[tokio::test]
async fn a_mount_point_with_another_file_system_keeps_the_node_not_ready() {
    let runner = Recorder::new(true);
    let (_rig, running, settings, watch) = started("nfs-watch-other", &runner).await;
    let ours = runner.listing_now();
    let point = settings.mountpoint.display().to_string();
    for other in [
        format!("/dev/disk9s1 on {point} (apfs, local, nodev, nosuid)"),
        format!("192.0.2.7:/ on {point} (nfs, nodev, nosuid, read-only)"),
        format!("{}:/ on {point} (smbfs, nodev)", running.address.ip()),
    ] {
        runner.lists(&format!("{other}\n"));
        let before = runner.programs().len();
        assert_eq!(watch.look(), Looked::NotOurs(other.clone()));
        assert_eq!(runner.programs()[before..], ["/sbin/mount"]);
        assert_eq!(
            watch.state.problem(),
            Some(format!("not tierstore's mount: {point} has {other}"))
        );
    }
    runner.lists(&ours);
    assert_eq!(watch.look(), Looked::Listed);
    assert_eq!(watch.state.problem(), None);
    running.leave(Leaving::Signal).await.unwrap();
}

/// Asserts the loop of the watch: started beside a front, it finds the mount gone and mounts it
/// again by itself; once it is ended no look runs any more, so a mount that goes after that is not
/// made again, and the leave that follows finds nothing to unmount.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_watch_mounts_again_by_itself_until_it_is_ended() {
    let runner = Recorder::new(true);
    let (_rig, running, _settings, watch) = started("nfs-watch-loop", &runner).await;
    let state = Arc::clone(&watch.state);
    let watcher = Watcher::start(watch, Duration::from_millis(1));
    let before = runner.programs().len();
    runner.unmounted_by_hand();
    while !runner.programs()[before..].contains(&"/sbin/mount_nfs".to_owned()) {
        tokio::task::yield_now().await;
    }
    watcher.end().await;
    assert!(runner.has_mount());
    assert_eq!(state.problem(), None);

    runner.unmounted_by_hand();
    let ended = runner.programs().len();
    running.leave(Leaving::Signal).await.unwrap();
    assert_eq!(runner.programs()[ended..], ["/sbin/mount"]);
    assert!(!runner.has_mount());
}

/// Asserts that a look whose mount is made again but whose address cannot be recorded (the runtime
/// directory is gone) still counts as mounted: the mount is listed and `/readyz` is given no
/// reason; only the next start's record of the address is missing. A state made for a mount point
/// starts listed.
#[tokio::test]
async fn a_mount_made_again_whose_address_cannot_be_recorded_still_counts() {
    let runner = Recorder::new(true);
    let (_rig, running, settings, watch) = started("nfs-watch-norecord", &runner).await;
    assert_eq!(MountState::listed(&settings.mountpoint).problem(), None);
    let mut lost = watch.clone();
    lost.runtime_dir = settings.runtime_dir.join("gone");
    runner.unmounted_by_hand();
    assert_eq!(lost.look(), Looked::Mounted);
    assert!(runner.has_mount());
    assert_eq!(lost.state.problem(), None);
    assert!(!lost.runtime_dir.join("nfs-mounted").exists());
    running.leave(Leaving::Signal).await.unwrap();
}

/// Asserts what each finding of a look says in the log of the watch.
#[test]
fn each_finding_of_a_look_is_said() {
    let said = [
        Looked::Listed,
        Looked::Mounted,
        Looked::NotMounted("refused".to_owned()),
        Looked::NotOurs("/dev/disk9s1 on /mnt (apfs)".to_owned()),
        Looked::Unknown("killed".to_owned()),
    ]
    .map(|looked| looked.to_string());
    assert_eq!(
        said,
        [
            "the mount is listed",
            "the mount was gone and is made again",
            "the mount is gone and was not made again: refused",
            "another file system is mounted there: /dev/disk9s1 on /mnt (apfs)",
            "the mounts could not be listed: killed",
        ]
    );
}

/// Asserts the period of the watch of a process, which `docs/operations.md` states: 5 seconds.
#[test]
fn the_watch_of_a_process_looks_every_five_seconds() {
    assert_eq!(WATCH_EVERY, Duration::from_secs(5));
}
