//! The discard of a fresh start over mounts of other FUSE types: a mount at the mount point whose
//! connection is dead is detached whatever its type (`fuse`, which a mount an earlier release made
//! can show, or `fuse.<subtype>`), and a live one is left. The discard of a mount of this file
//! system's own type is in `run_tests.rs`.

use std::cell::{Cell, RefCell};
use std::io::{Error, ErrorKind};
use std::path::Path;

use super::{Kernel, LOOK_WAIT, Running, discard_unserved, discard_with, look_within, stat};
use crate::server::treefs::recover;
use crate::server::treefs::serving::{init_config, mount_options};
use crate::server::treefs::testing::{Logged, Rig, logged, sample, until, with_fuse};

/// The kernel's files as a test makes them, with the table of mounts `info` and a directory of
/// connections that shows the connections `shown`.
fn kernel_of(rig: &Rig, info: &str, shown: &[&str]) -> Kernel {
    let table = rig.dir.path().join("mountinfo");
    std::fs::write(&table, info).unwrap();
    let connections = rig.dir.path().join("connections");
    for number in shown {
        std::fs::create_dir_all(connections.join(number)).unwrap();
    }
    std::fs::create_dir_all(&connections).unwrap();
    Kernel {
        mountinfo: table,
        connections,
        device: |_| Ok(()),
    }
}

/// The error of a `stat` of a mount whose connection is dead.
fn not_connected() -> Error {
    Error::from(rustix::io::Errno::NOTCONN)
}

/// Runs the discard of `kernel`'s table at `point` with a look that says `says` and a detach that
/// takes the last line of the table away, as the kernel's does; the lines detached, the number of
/// looks, and what was said on stderr.
fn discard(
    point: &Path,
    kernel: &Kernel,
    says: &dyn Fn() -> std::io::Result<()>,
) -> (Vec<String>, usize, String) {
    let table = RefCell::new(
        std::fs::read_to_string(&kernel.mountinfo)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
    );
    let detached = RefCell::new(Vec::new());
    let detach = |path: &Path| {
        assert_eq!(path, point);
        let mut table = table.borrow_mut();
        detached.borrow_mut().extend(table.pop());
        let text: String = table.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&kernel.mountinfo, text)
    };
    let looks = Cell::new(0);
    let look = |path: &Path| {
        assert_eq!(path, point);
        looks.set(looks.get() + 1);
        says()
    };
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    discard_with(point, kernel, (&detach, &look));
    drop(guard);
    (detached.into_inner(), looks.get(), log.text())
}

/// Asserts that a mount of type `fuse` at the mount point whose `stat` says `ENOTCONN` is detached
/// with no abort (its connection is already dead), and that the detach is said on stderr, the
/// whole line. Catches the start of the release before, which left every mount whose type is not
/// `fuse.tierstore-fs` and then failed on the mount point with `File exists`.
#[test]
fn a_dead_mount_of_type_fuse_is_detached_and_said() {
    let rig = Rig::new("tfs-discard-fuse", sample());
    let point = rig.mountpoint.display().to_string();
    let line = format!("36 24 0:45 / {point} rw - fuse tierstore-fs rw");
    let kernel = kernel_of(&rig, &format!("{line}\n"), &["45"]);
    let (detached, looks, said) = discard(&rig.mountpoint, &kernel, &|| Err(not_connected()));
    assert_eq!(detached, [line]);
    assert_eq!(looks, 1);
    assert!(!kernel.connections.join("45/abort").exists());
    assert_eq!(
        said,
        format!(
            "tierstore fs: detached the mount of type fuse at {point} (its connection is dead: \
             a stat of it says: {})\n",
            not_connected()
        )
    );
}

/// Asserts that a FUSE mount of any other type whose connection the kernel's directory of
/// connections no longer shows is detached with no look at the mount point, and that a dead one
/// with no connection number (a table line the kernel did not write) is detached on its look.
/// Catches a discard that holds to the type `fuse` alone, or needs a number to look.
#[test]
fn a_dead_mount_of_any_fuse_type_is_detached() {
    let rig = Rig::new("tfs-discard-gone", sample());
    let point = rig.mountpoint.display().to_string();
    let line = format!("36 24 0:45 / {point} rw - fuse.sshfs x rw");
    let kernel = kernel_of(&rig, &format!("{line}\n"), &["44"]);
    let (detached, looks, said) = discard(&rig.mountpoint, &kernel, &|| Ok(()));
    assert_eq!(detached, [line]);
    assert_eq!(looks, 0, "a connection that is gone needs no look");
    assert_eq!(
        said,
        format!(
            "tierstore fs: detached the mount of type fuse.sshfs at {point} (its connection is \
             dead: {} has no connection 45)\n",
            kernel.connections.display()
        )
    );

    let line = format!("36 24 none / {point} rw - fuse x rw");
    let kernel = kernel_of(&rig, &format!("{line}\n"), &[]);
    let (detached, looks, _) = discard(&rig.mountpoint, &kernel, &|| Err(not_connected()));
    assert_eq!((detached, looks), (vec![line], 1));
}

/// Asserts that a FUSE mount of another type is left, with nothing aborted, unless its connection
/// is shown to be dead: its connection is shown and its look answers, says another error, or does
/// not answer in time (a live connection that nothing reads); the kernel has no directory of
/// connections, or an empty one (sysfs's directory, where `fusectl` is not mounted on it), and its
/// look answers; it has no connection number and its look answers. A mount of a type that is not
/// FUSE's is left with no look. Catches a discard that detaches a live mount another process
/// serves, or reads a missing or empty directory of connections as a dead connection.
#[test]
fn a_live_mount_of_another_type_is_left() {
    let rig = Rig::new("tfs-discard-live", sample());
    let point = rig.mountpoint.display().to_string();
    let fuse = format!("36 24 0:45 / {point} rw - fuse tierstore-fs rw\n");
    let kernel = kernel_of(&rig, &fuse, &["45"]);
    let answers: [&dyn Fn() -> std::io::Result<()>; 4] = [
        &|| Ok(()),
        &|| Err(Error::from(ErrorKind::NotFound)),
        &|| Err(Error::from(ErrorKind::PermissionDenied)),
        &|| Err(Error::from(ErrorKind::TimedOut)),
    ];
    for says in answers {
        let (detached, looks, said) = discard(&rig.mountpoint, &kernel, says);
        assert_eq!((detached.len(), looks, said.as_str()), (0, 1, ""));
    }
    assert!(!kernel.connections.join("45/abort").exists());

    // No directory of connections, and an empty one (sysfs's, where `fusectl` is not mounted).
    let empty = rig.dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    for connections in [rig.dir.path().join("no-fusectl"), empty] {
        let no_fusectl = Kernel {
            connections,
            ..kernel_of(&rig, &fuse, &[])
        };
        let (detached, looks, _) = discard(&rig.mountpoint, &no_fusectl, &|| Ok(()));
        assert_eq!((detached.len(), looks), (0, 1));
    }

    let numberless = format!("36 24 none / {point} rw - fuse x rw\n");
    let kernel = kernel_of(&rig, &numberless, &[]);
    let (detached, looks, _) = discard(&rig.mountpoint, &kernel, &|| Ok(()));
    assert_eq!((detached.len(), looks), (0, 1));

    for other in ["nfs4", "fuseblk", "ext4"] {
        let line = format!("36 24 0:45 / {point} rw - {other} x rw\n");
        let kernel = kernel_of(&rig, &line, &[]);
        let (detached, looks, _) = discard(&rig.mountpoint, &kernel, &|| Err(not_connected()));
        assert_eq!((detached.len(), looks), (0, 0), "{other}");
    }
}

/// Asserts that a mount of this file system stacked over a dead mount of type `fuse` is aborted and
/// detached, the dead one below it detached in turn, and the discard ends at the mount of another
/// file system beneath. Catches a start that mounts over the dead `fuse` mount once the mount above
/// it is gone.
#[test]
fn mounts_of_both_types_stacked_are_detached_down_to_another_file_system() {
    let rig = Rig::new("tfs-discard-stacked", sample());
    let point = rig.mountpoint.display().to_string();
    let lines = [
        format!("34 24 0:43 / {point} rw - ext4 /dev/x rw"),
        format!("35 34 0:44 / {point} rw - fuse tierstore-fs rw"),
        format!("36 35 0:45 / {point} rw - fuse.tierstore-fs tierstore-fs rw"),
    ];
    let info: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let kernel = kernel_of(&rig, &info, &["44", "45"]);
    let (detached, looks, _) = discard(&rig.mountpoint, &kernel, &|| Err(not_connected()));
    assert_eq!(detached, [lines[2].clone(), lines[1].clone()]);
    assert_eq!(looks, 1, "the mount of this file system is not looked at");
    let abort = |number: &str| kernel.connections.join(number).join("abort").exists();
    assert!(abort("45"));
    assert!(!abort("44"));
}

/// Whether [`never`] has been called.
static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A `stat` that never answers, as one of a live connection that nothing reads.
fn never(_: &Path) -> std::io::Result<()> {
    ASKED.store(true, std::sync::atomic::Ordering::SeqCst);
    loop {
        std::thread::park();
    }
}

/// Asserts what the look at the mount point says: the `stat` of a directory, of a path that is not
/// there, and `TimedOut` for a `stat` that does not answer within the wait (here none).
#[test]
fn the_look_says_what_the_stat_says_or_that_it_did_not_answer() {
    let rig = Rig::new("tfs-discard-look", sample());
    assert!(look_within(rig.dir.path(), LOOK_WAIT, stat).is_ok());
    let absent = rig.dir.path().join("absent");
    let error = look_within(&absent, LOOK_WAIT, stat).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotFound);
    let error = look_within(&absent, std::time::Duration::ZERO, never).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    assert_eq!(error.to_string(), "the stat did not answer");
    until(|| ASKED.load(std::sync::atomic::Ordering::SeqCst));
}

/// Asserts that the real detach of a path that is not there is tried and its refusal said, with
/// the start going on.
#[test]
fn a_detach_of_a_path_that_is_not_there_is_said() {
    let rig = Rig::new("tfs-discard-absent", sample());
    let settings = crate::server::treefs::config::FsSettings {
        mountpoint: rig.dir.path().join("absent"),
        ..rig.settings()
    };
    let line = format!(
        "36 24 0:45 / {} rw - fuse.tierstore-fs x rw\n",
        settings.mountpoint.display()
    );
    let kernel = kernel_of(&rig, &line, &["45"]);
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    discard_unserved(&settings, &kernel);
    drop(guard);
    let said = log.text();
    assert!(
        said.starts_with(&format!(
            "tierstore fs: cannot detach {}: ",
            settings.mountpoint.display()
        )),
        "{said}"
    );
}

/// The type of the mount the kernel shows at `point` for this process, if any.
fn shown_type(point: &Path) -> Option<String> {
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
    recover::shown_at(&info, point).map(|shown| shown.fstype)
}

/// Mounts a FUSE mount of type `fuse` at `point` and answers its `INIT`; the descriptor of its
/// connection, which nothing reads.
fn mount_fuse(point: &Path) -> std::os::fd::OwnedFd {
    let options = tsfuse::mount::MountOptions {
        subtype: None,
        ..mount_options(false)
    };
    let (device, _) = tsfuse::mount::Mounter::default()
        .mount(point, &options)
        .unwrap();
    let kept = device.try_clone_fd().unwrap();
    drop(tsfuse::Session::init(device, &init_config()).unwrap());
    assert_eq!(shown_type(point).as_deref(), Some("fuse"));
    kept
}

/// Asserts that a fresh start over a dead mount of type `fuse` at the mount point (its server is
/// gone, so a `stat` of it says `ENOTCONN`) detaches it and serves its own mount there. Catches the
/// start that left it and failed with `fs.mountpoint <path>: File exists (os error 17)`.
#[test]
fn a_fresh_start_over_a_dead_mount_of_type_fuse_serves() {
    with_fuse(over_a_dead_fuse_mount);
}

fn over_a_dead_fuse_mount() {
    let rig = Rig::new("tfs-discard-real-dead", sample());
    drop(mount_fuse(&rig.mountpoint));
    let error = std::fs::metadata(&rig.mountpoint).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::NotConnected);
    let running = Running::start((&rig.settings(), &rig.calls()), &Kernel::real()).unwrap();
    assert!(
        std::fs::metadata(rig.mountpoint.join("trees"))
            .unwrap()
            .is_dir()
    );
    assert_eq!(
        shown_type(&rig.mountpoint).as_deref(),
        Some("fuse.tierstore-fs")
    );
    running.stop().unwrap();
    assert_eq!(shown_type(&rig.mountpoint), None);
}

/// Asserts that a live mount of type `fuse` whose connection a process holds and does not read is
/// left by the discard, with its connection up, though a `stat` of it never answers (the look gives
/// up at once here); and that once the connection is dead, the real discard detaches it. Catches a discard that waits for ever on
/// the `stat`, or detaches a mount another process serves.
#[test]
fn a_live_mount_of_type_fuse_is_left_and_detached_once_dead() {
    with_fuse(live_then_dead_fuse_mount);
}

fn live_then_dead_fuse_mount() {
    let rig = Rig::new("tfs-discard-real-live", sample());
    let settings = rig.settings();
    let kept = mount_fuse(&rig.mountpoint);
    // The look waits for none of the `stat`, which never answers while nothing reads.
    let detach = |_: &Path| -> std::io::Result<()> { panic!("a live mount is detached") };
    let look = |path: &Path| look_within(path, std::time::Duration::ZERO, stat);
    discard_with(&rig.mountpoint, &Kernel::real(), (&detach, &look));
    assert_eq!(shown_type(&rig.mountpoint).as_deref(), Some("fuse"));
    assert!(crate::server::treefs::health::connected(&kept).unwrap());
    drop(kept);
    discard_unserved(&settings, &Kernel::real());
    assert_eq!(shown_type(&rig.mountpoint), None);
}
