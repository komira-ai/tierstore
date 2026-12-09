//! The watch of the mount (`watch.rs`): a look over the fake mount command of `run_tests.rs`, on a
//! front started on a real loopback socket, and the loop of looks with the leave after it. No
//! assertion is about time: the loop is waited for by what it ran.

use std::sync::Arc;
use std::time::Duration;

use super::super::fixtures::{EPOCH, attached, loopback, settings};
use super::super::watch::{Looked, MountState, WATCH_EVERY, Watch, Watcher, one_line};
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

/// The reason `/readyz` gives for the mount point of `settings` once a mount of it failed for
/// `why`.
fn not_mounted(settings: &FsSettings, why: &str) -> String {
    format!("not mounted: {} ({why})", settings.mountpoint.display())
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
/// reason `not mounted: <mount point> (<the mount's error>)`, the same error in what the look
/// found, look after look; that the look after the mount works again mounts it and ends the
/// reason; and that a look whose listing cannot be had changes nothing, whether the mount was last listed or not.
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
    let why = format!(
        "mounting {} did not succeed in 3 tries: refused",
        settings.mountpoint.display()
    );
    let refused = Looked::NotMounted(why.clone());
    assert_eq!(watch.look(), refused);
    assert_eq!(watch.state.problem(), Some(not_mounted(&settings, &why)));
    assert_eq!(watch.look(), refused);
    assert_eq!(watch.state.problem(), Some(not_mounted(&settings, &why)));
    assert!(!runner.has_mount());

    runner.listing_fails(true);
    assert!(matches!(watch.look(), Looked::Unknown(_)));
    assert_eq!(watch.state.problem(), Some(not_mounted(&settings, &why)));
    runner.listing_fails(false);

    runner.mounts_work(true);
    assert_eq!(watch.look(), Looked::Mounted);
    assert_eq!(watch.state.problem(), None);
    running.leave(Leaving::Signal).await.unwrap();
}

/// Asserts that a mount point where another file system is mounted (a disk image, an NFS mount
/// of another address, or a directory of this node's own export, as the Mac check's
/// `127.0.0.1:/trees`) makes the node not ready, with the reason `not tierstore's mount: <mount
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
        format!(
            "{}:/trees on {point} (nfs, nodev, nosuid, read-only)",
            running.address.ip()
        ),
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

/// Asserts what a look does with an NFS mount of this host that the runtime directory says was
/// made from another address than the front serves on, which the start could not unmount (a hard
/// mount whose server is gone): it does not take that mount for the front's. While its unmount
/// fails the node stays not ready with what the unmount said, nothing is mounted over it, and a
/// stop leaves it as it is (no unmount tried, and the stop ends); once the unmount works the look
/// mounts the export from the front's address, records it and ends the reason; and from then on
/// the mount is the front's, so a record that still names another address (one that could not be
/// written) never makes a look unmount it. Catches a watch that answers `/readyz` 200 for a mount
/// no one serves because its line names this host, a watch that unmounts its own mount look after
/// look, and a stop that tries for ever to unmount a mount that is not its own.
#[tokio::test]
async fn a_listed_mount_recorded_from_another_address_is_replaced_once_it_can_be() {
    let (rig, _) = attached("nfs-watch-stale");
    let settings = settings(&rig, loopback());
    let record = settings.runtime_dir.join("nfs-mounted");
    std::fs::create_dir_all(&settings.runtime_dir).unwrap();
    std::fs::write(&record, "127.0.0.1:1").unwrap();
    let point = settings.mountpoint.display();
    let why = format!(
        "unmounting {point}: umount(mnt): Resource busy -- try 'diskutil unmount'; diskutil \
         unmount force: Unmount failed for mnt; unmount(2) with MNT_FORCE: refused"
    );

    let stuck = Recorder::busy_at(&rig.mountpoint, false);
    let mut uncleared = Running::start(
        (&settings, &rig.calls()),
        stuck.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    let watch = uncleared.take_watch().unwrap();
    assert_eq!(watch.state.problem(), Some(not_mounted(&settings, &why)));
    let before = stuck.programs().len();
    assert_eq!(watch.look(), Looked::NotMounted(why.clone()));
    assert_eq!(watch.state.problem(), Some(not_mounted(&settings, &why)));
    assert!(!stuck.programs()[before..].contains(&"/sbin/mount_nfs".to_owned()));
    let before = stuck.programs().len();
    uncleared.leave(Leaving::Signal).await.unwrap();
    assert!(stuck.programs()[before..].is_empty());
    assert!(stuck.has_mount());

    let freed = Recorder::stuck_for(&rig.mountpoint, 1);
    let mut running = Running::start(
        (&settings, &rig.calls()),
        freed.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    let watch = running.take_watch().unwrap();
    assert_eq!(watch.state.problem(), Some(not_mounted(&settings, &why)));
    let before = freed.programs().len();
    assert_eq!(watch.look(), Looked::Mounted);
    assert_eq!(
        freed.programs()[before..],
        [
            "/sbin/mount",
            "/sbin/mount",
            "/sbin/umount",
            "/usr/sbin/diskutil",
            "/sbin/mount_nfs"
        ]
    );
    assert_eq!(
        std::fs::read_to_string(&record).unwrap(),
        running.address.to_string()
    );
    assert_eq!(watch.state.problem(), None);

    std::fs::write(&record, "127.0.0.1:1").unwrap();
    let before = freed.programs().len();
    assert_eq!(watch.look(), Looked::Listed);
    assert_eq!(freed.programs()[before..], ["/sbin/mount"]);
    assert_eq!(watch.state.problem(), None);
    // The stop unmounts the process's own mount: `umount` finds it busy, and the forced unmount
    // takes it.
    let before = freed.programs().len();
    running.leave(Leaving::Signal).await.unwrap();
    assert_eq!(
        freed.programs()[before..],
        ["/sbin/mount", "/sbin/umount", "/usr/sbin/diskutil"]
    );
    assert!(!freed.has_mount());
}

/// Asserts that a start whose look at the mount point cannot be had (the listing of the mounts is
/// killed at its limit) serves all the same, not ready, with the listing's error as the reason, and
/// that the first look that can list the mounts makes the mount and ends the reason.
#[tokio::test]
async fn a_start_whose_listing_fails_serves_not_ready_until_a_look_mounts() {
    let (rig, _) = attached("nfs-watch-unlisted");
    let settings = settings(&rig, loopback());
    let runner = Recorder::new(true);
    runner.listing_fails(true);
    let mut running = Running::start(
        (&settings, &rig.calls()),
        runner.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    let watch = running.take_watch().unwrap();
    let problem = watch.state.problem().unwrap();
    assert!(
        problem.starts_with(&format!(
            "not mounted: {} (running /sbin/mount: ",
            settings.mountpoint.display()
        )),
        "{problem}"
    );
    assert_eq!(runner.programs(), ["/sbin/mount"]);
    runner.listing_fails(false);
    assert_eq!(watch.look(), Looked::Mounted);
    assert_eq!(watch.state.problem(), None);
    running.leave(Leaving::Signal).await.unwrap();
    assert!(!runner.has_mount());
}

/// Asserts that a look that unmounted a mount of another address and then cannot mount the export
/// says what the mount said, and that the mount of a later look clears it.
#[tokio::test]
async fn a_replaced_mount_that_cannot_be_made_again_says_why() {
    let (rig, _) = attached("nfs-watch-replace-refused");
    let settings = settings(&rig, loopback());
    let record = settings.runtime_dir.join("nfs-mounted");
    std::fs::create_dir_all(&settings.runtime_dir).unwrap();
    std::fs::write(&record, "127.0.0.1:1").unwrap();
    let runner = Recorder::stuck_for(&rig.mountpoint, 1);
    let mut running = Running::start(
        (&settings, &rig.calls()),
        runner.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    let watch = running.take_watch().unwrap();
    runner.mounts_work(false);
    let why = format!(
        "mounting {} did not succeed in 3 tries: refused",
        settings.mountpoint.display()
    );
    assert_eq!(watch.look(), Looked::NotMounted(why.clone()));
    assert_eq!(watch.state.problem(), Some(not_mounted(&settings, &why)));
    assert!(!runner.has_mount());
    runner.mounts_work(true);
    assert_eq!(watch.look(), Looked::Mounted);
    assert_eq!(watch.state.problem(), None);
    running.leave(Leaving::Signal).await.unwrap();
}

/// Asserts the reason a state made by a start that could not mount gives: `not mounted: <mount
/// point> (<why>)`, the why on one line (each line break and the white space around it become
/// `; `, empty lines are dropped), so that `/readyz` and the log say it in one line.
#[test]
fn a_state_not_mounted_because_of_a_why_of_many_lines_says_it_on_one() {
    let point = std::path::Path::new("/private/var/tierstore/fs");
    let state =
        MountState::not_mounted_because(point, "mount_nfs: can't mount\n\n  / from x  \nbusy\n");
    assert_eq!(
        state.problem(),
        Some(
            "not mounted: /private/var/tierstore/fs (mount_nfs: can't mount; / from x; busy)"
                .to_owned()
        )
    );
    assert_eq!(one_line("one"), "one");
    assert_eq!(one_line(""), "");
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

/// What `mount_nfs` says on a mount point the kernel holds, as the `Recorder` answers it.
fn busy(settings: &FsSettings) -> String {
    format!(
        "mounting {point} did not succeed in 3 tries: mount_nfs: can't mount / from 127.0.0.1 \
         onto {point}: Resource busy",
        point = settings.mountpoint.display()
    )
}

/// Asserts the case of a Mac whose kernel marked the mount dead and whose forced unmount of it
/// has not ended: nothing is listed at the mount point, and `mount_nfs` is refused there with
/// `Resource busy` to the end of the mount wait. The look sets the held directory aside as `<mount point>.held-1`
/// (the same directory) and mounts the export on a new directory at the mount point, from the
/// address the front serves on: `/readyz` is given no reason, the address is recorded, and the
/// process goes on serving; the stop then unmounts the new mount. Before this, every look tried
/// `mount_nfs` again on the held directory, and the node stayed not ready until it was restarted.
#[tokio::test]
async fn a_mount_point_the_kernel_holds_is_set_aside_and_the_export_mounted_again() {
    use std::os::unix::fs::MetadataExt as _;
    let runner = Recorder::new(true);
    let (_rig, running, settings, watch) = started("nfs-watch-held", &runner).await;
    let first = runner.calls()[1].clone();
    runner.unmounted_by_hand();
    let held = std::fs::metadata(&settings.mountpoint).unwrap();
    runner.holds(&settings.mountpoint);
    let before = runner.programs().len();

    assert_eq!(watch.look(), Looked::Mounted);
    assert_eq!(
        runner.programs()[before..],
        [
            "/sbin/mount",
            "/sbin/mount_nfs",
            "/sbin/mount_nfs",
            "/sbin/mount_nfs",
            "/sbin/mount",
            "/sbin/mount_nfs",
        ]
    );
    assert_eq!(runner.calls().last().unwrap(), &first);
    assert!(runner.has_mount());
    assert_eq!(watch.state.problem(), None);
    let mut aside = settings.mountpoint.clone().into_os_string();
    aside.push(".held-1");
    let moved = std::fs::metadata(&aside).unwrap();
    assert_eq!((moved.dev(), moved.ino()), (held.dev(), held.ino()));
    let made = std::fs::metadata(&settings.mountpoint).unwrap();
    assert!(made.is_dir());
    assert_ne!(made.ino(), held.ino());
    assert_eq!(made.mode(), held.mode());
    assert_eq!(
        std::fs::read_to_string(settings.runtime_dir.join("nfs-mounted")).unwrap(),
        running.address.to_string()
    );
    running.leave(Leaving::Signal).await.unwrap();
    assert_eq!(runner.programs().last().unwrap(), "/sbin/umount");
    assert!(!runner.has_mount());
}

/// Asserts that a mount point is set aside only when the last try found it busy and nothing is
/// listed there still: a mount refused otherwise (`refused`) leaves the directory where it is, and
/// a busy one where another file system was listed meanwhile is left alone, the look failing with
/// what the mount said; in both the node stays not ready with that reason and no directory is set
/// aside. Catches a set-aside that renames a mount point for any failed mount, and one that
/// renames a directory another mount now covers (which would move that mount away from the path).
#[tokio::test]
async fn a_mount_point_is_set_aside_only_while_it_is_busy_and_nothing_is_listed() {
    use std::os::unix::fs::MetadataExt as _;
    let runner = Recorder::new(true);
    let (_rig, running, settings, watch) = started("nfs-watch-held-guard", &runner).await;
    let point = settings.mountpoint.display().to_string();
    let inode = || std::fs::metadata(&settings.mountpoint).unwrap().ino();
    let before = inode();
    let mut aside = settings.mountpoint.clone().into_os_string();
    aside.push(".held-1");

    runner.unmounted_by_hand();
    runner.mounts_work(false);
    let refused = format!("mounting {point} did not succeed in 3 tries: refused");
    assert_eq!(watch.look(), Looked::NotMounted(refused.clone()));
    assert_eq!(
        watch.state.problem(),
        Some(not_mounted(&settings, &refused))
    );
    assert_eq!(inode(), before);
    runner.mounts_work(true);

    runner.holds(&settings.mountpoint);
    let other = format!("/dev/disk9s1 on {point} (apfs, local, nodev, nosuid)\n");
    runner.lists_once_busy(&other);
    let calls = runner.programs().len();
    assert_eq!(watch.look(), Looked::NotMounted(busy(&settings)));
    assert_eq!(
        runner.programs()[calls..],
        [
            "/sbin/mount",
            "/sbin/mount_nfs",
            "/sbin/mount_nfs",
            "/sbin/mount_nfs",
            "/sbin/mount",
        ]
    );
    assert_eq!(
        watch.state.problem(),
        Some(not_mounted(&settings, &busy(&settings)))
    );
    assert_eq!(inode(), before);
    assert!(std::fs::symlink_metadata(&aside).is_err());
    running.leave(Leaving::Signal).await.unwrap();
}

/// Asserts the two ways a set-aside look can still fail, each leaving the node not ready with the
/// whole reason: a held mount point that cannot be set aside (here a file, not a directory) says
/// the busy mount and why the set-aside failed, and keeps the file; a mount point set aside whose
/// new directory the mount still fails on says what that mount said. The look after that, whose
/// mount works, mounts the export on the new directory and ends the reason.
#[tokio::test]
async fn a_set_aside_that_cannot_be_made_or_mounted_keeps_the_node_not_ready() {
    let runner = Recorder::new(true);
    let (_rig, running, settings, watch) = started("nfs-watch-held-fails", &runner).await;
    let point = settings.mountpoint.display().to_string();
    runner.unmounted_by_hand();

    std::fs::remove_dir(&settings.mountpoint).unwrap();
    std::fs::write(&settings.mountpoint, b"a file").unwrap();
    runner.holds(&settings.mountpoint);
    let why = format!(
        "{}; setting {point} aside and making it again: not a directory",
        busy(&settings)
    );
    assert_eq!(watch.look(), Looked::NotMounted(why.clone()));
    assert_eq!(watch.state.problem(), Some(not_mounted(&settings, &why)));
    assert_eq!(std::fs::read(&settings.mountpoint).unwrap(), b"a file");

    std::fs::remove_file(&settings.mountpoint).unwrap();
    std::fs::create_dir(&settings.mountpoint).unwrap();
    runner.holds(&settings.mountpoint);
    runner.mounts_work(false);
    let refused = format!("mounting {point} did not succeed in 3 tries: refused");
    assert_eq!(watch.look(), Looked::NotMounted(refused.clone()));
    assert_eq!(
        watch.state.problem(),
        Some(not_mounted(&settings, &refused))
    );
    let mut aside = settings.mountpoint.clone().into_os_string();
    aside.push(".held-1");
    assert!(std::fs::metadata(&aside).unwrap().is_dir());

    runner.mounts_work(true);
    assert_eq!(watch.look(), Looked::Mounted);
    assert_eq!(watch.state.problem(), None);
    running.leave(Leaving::Signal).await.unwrap();
}
