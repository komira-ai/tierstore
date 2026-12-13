//! The neutral start: what it makes without a mount. It runs on every target.

use super::{Identity, Restore, Setup, Signals, StartError, new_mount_id};
use crate::server::treefs::config::FsSettings;
use crate::server::treefs::core::Errno;
use crate::server::treefs::ino;
use crate::server::treefs::testing::{PACK, Rig, SIGNALS, file, sample, sha, until};

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;

/// Settings over the scratch directories of a rig.
fn settings(rig: &Rig) -> FsSettings {
    rig.settings()
}

/// Fills the blob `content` of the sample tree into the rig's cache, and pins it for `tree` of
/// `mount`; the bytes the cache then holds pinned.
fn pinned_for(rig: &Rig, (mount, tree): (&str, &str), content: &[u8]) -> u64 {
    let digest = sha(content);
    let offset = rig.upstream.built.lock().unwrap().offsets[&digest];
    let asks = rig.asks();
    asks.fill_blob(
        (digest.as_str(), content.len() as u64),
        (PACK, offset),
        None,
    )
    .unwrap();
    assert_eq!(
        asks.pin(mount, tree, &[digest.as_str()]).unwrap(),
        "ok 1 0 0"
    );
    rig.node.pinned_bytes()
}

fn ask(path: &std::path::Path, request: &str) -> serde_json::Value {
    let stream = UnixStream::connect(path).unwrap();
    (&stream)
        .write_all(format!("{request}\n").as_bytes())
        .unwrap();
    let mut line = String::new();
    let _ = BufReader::new(&stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

/// Asserts that a start makes attachments again from the file in the runtime directory (leaving out
/// a tree it cannot read), tells the cache which trees are attached, and serves the control socket:
/// a client attaches over it and the core has the attachment; and starts the thread that detaches
/// the idle trees lookups attached. What the mount pinned for a tree the file does not hold is taken
/// away by the announcement; the thread that sent it then pins what the cache holds of the tree the
/// file holds, the blob the mount pinned for it included, and nothing else. Catches a pin of a tree
/// no longer attached that a start leaves in the cache.
#[test]
fn setup_restores_saved_attachments_and_serves_the_control_socket() {
    let rig = Rig::new("tfs-start-restore", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let gone = "ab".repeat(32);
    std::fs::write(
        rig.runtime.join("attachments"),
        format!("{root} run-1\n{gone} run-2\n"),
    )
    .unwrap();
    let mount = "nfs-00000007";
    let kept = pinned_for(&rig, (mount, &root), b"int a;");
    let cc: Vec<u8> = (0..3000u32).map(|i| (i % 241) as u8).collect();
    assert!(pinned_for(&rig, (mount, "not-attached"), &cc) > kept);
    let settings = settings(&rig);
    let setup = Setup::start(
        (&settings, &rig.calls()),
        (true, Restore::Before),
        Identity::Boot(7),
        None,
    )
    .unwrap();
    let attached: Vec<String> = setup
        .core
        .attachments()
        .into_iter()
        .map(|(_, run)| run)
        .collect();
    assert_eq!(attached, ["run-1"]);
    setup.core.settled().unwrap();
    // The announcement is told: the tree the file does not hold has no pin left. The thread that
    // told it goes on to pin the attached tree's blobs, so the bytes pinned are read once it has.
    assert_eq!(rig.asks().unpin(mount, "not-attached").unwrap(), "ok 0");
    until(|| rig.node.pinned_bytes() == kept + cc.len() as u64);
    assert_eq!(rig.asks().unpin(mount, &root).unwrap(), "ok 2");
    assert_eq!(rig.node.pinned_bytes(), 0);
    let answer = ask(
        &settings.control_socket,
        &format!("attach {root} for run-3"),
    );
    assert_eq!(answer["ok"], serde_json::json!(true));
    assert_eq!(setup.core.attachments().len(), 2);
    assert!(setup.core.sweeping());
}

/// Asserts that a start that cannot do what it needs says which key it was doing it for: a runtime
/// directory or a mount point under a file, a control socket in a directory that is not there; and
/// that a backing table it cannot remove is said by path. None of them is a stacked-cache status.
#[test]
fn setup_refuses_an_unwritable_runtime_dir_with_its_key_name() {
    let rig = Rig::new("tfs-start-refused", sample());
    let base = settings(&rig);
    let file = rig.dir.path().join("a-file");
    std::fs::write(&file, "x").unwrap();
    let cases: Vec<(FsSettings, &str)> = vec![
        (
            FsSettings {
                runtime_dir: file.join("run"),
                ..base.clone()
            },
            "fs.runtime_dir",
        ),
        (
            FsSettings {
                mountpoint: file.join("mnt"),
                ..base.clone()
            },
            "fs.mountpoint",
        ),
        (
            FsSettings {
                control_socket: rig.dir.path().join("no/dir/c.sock"),
                ..base.clone()
            },
            "fs.control_socket",
        ),
    ];
    for (settings, what) in cases {
        let error = Setup::start(
            (&settings, &rig.calls()),
            (true, Restore::Before),
            Identity::Fresh,
            None,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains(what), "{what}: {error}");
        assert_eq!(error.status(), 1);
    }
    std::fs::create_dir_all(rig.runtime.join("backing/inside")).unwrap();
    let error = Setup::start(
        (&base, &rig.calls()),
        (true, Restore::Before),
        Identity::Fresh,
        None,
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("removing"), "{error}");
    assert!(matches!(error, StartError::Io { .. }));
}

/// Asserts that every start makes the table of tree numbers afresh, as a new FUSE mount needs: the
/// second tree attached by the first start is number 2, and after a restart with nothing attached
/// the tree that was number 2 is attached first and is number 1, and number 2 is no inode.
#[test]
fn setup_creates_a_fresh_table_of_tree_numbers() {
    let rig = Rig::new("tfs-start-table", sample());
    let first_root = rig.upstream.built.lock().unwrap().root.clone();
    let second_root = rig
        .upstream
        .built
        .lock()
        .unwrap()
        .add_tree(vec![("only.txt", file(b"only"))]);
    let settings = settings(&rig);
    {
        let first = Setup::start(
            (&settings, &rig.calls()),
            (true, Restore::Before),
            Identity::Fresh,
            None,
        )
        .unwrap();
        let _ = first.core.attach(&first_root, "run-1").unwrap();
        let _ = first.core.attach(&second_root, "run-2").unwrap();
        assert!(first.core.getattr(ino::of(2, 0)).is_ok());
        assert!(first.core.detach("run-1").is_some());
        assert!(first.core.detach("run-2").is_some());
    }
    let second = Setup::start(
        (&settings, &rig.calls()),
        (true, Restore::Before),
        Identity::Fresh,
        None,
    )
    .unwrap();
    assert!(second.core.attachments().is_empty());
    assert_eq!(second.core.getattr(ino::of(1, 0)), Err(Errno::NoEnt));
    let _ = second.core.attach(&second_root, "run-3").unwrap();
    assert!(second.core.getattr(ino::of(1, 0)).is_ok());
    assert_eq!(second.core.getattr(ino::of(2, 0)), Err(Errno::NoEnt));
}

/// Asserts that a start chooses whether its core counts lookups: with the choice false a tree is
/// dropped at its detach.
#[test]
fn setup_passes_the_lookup_choice_to_the_core() {
    let rig = Rig::new("tfs-start-lookups", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let settings = settings(&rig);
    let setup = Setup::start(
        (&settings, &rig.calls()),
        (false, Restore::Before),
        Identity::Fresh,
        None,
    )
    .unwrap();
    let _ = setup.core.attach(&root, "run-1").unwrap();
    let ino = ino::of(1, 0);
    setup.core.count(ino);
    assert!(setup.core.detach("run-1").is_some());
    assert_eq!(setup.core.trees_in_memory(), 0);
}

/// Asserts that a mount id is thirty-two hex digits and two are not alike.
#[test]
fn a_mount_id_is_random_hex() {
    let (a, b) = (new_mount_id().unwrap(), new_mount_id().unwrap());
    assert_eq!(a.len(), 32);
    assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(a, b);
}

/// Asserts that SIGTERM and SIGINT, each, end the wait, and that one that came before the wait is
/// not lost.
#[test]
fn sigterm_and_sigint_end_the_wait_even_if_they_came_first() {
    let _one_at_a_time = SIGNALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut signals = Signals::install().unwrap();
        for signal in [rustix::process::Signal::TERM, rustix::process::Signal::INT] {
            rustix::process::kill_process(rustix::process::getpid(), signal).unwrap();
            signals.wait().await;
        }
    });
}

/// Asserts that the preflight of a start (what it does before a running instance is asked for its
/// socket) makes the directories and passes when a start can work, and refuses by name, changing
/// nothing in the runtime directory, a table of tree numbers that cannot be opened, an
/// attachments file that cannot be read, and a control socket whose directory is not there.
#[test]
fn preflight_passes_what_can_start_and_names_what_cannot() {
    let rig = Rig::new("tfs-preflight", sample());
    let mut settings = settings(&rig);
    settings.runtime_dir = rig.dir.path().join("made/run");
    settings.control_socket = settings.runtime_dir.join("c.sock");
    Setup::preflight(&settings).unwrap();
    assert!(settings.runtime_dir.is_dir());
    assert!(
        !settings.runtime_dir.join("trees").exists(),
        "a table is not made"
    );

    std::fs::create_dir(settings.runtime_dir.join("trees")).unwrap();
    let why = Setup::preflight(&settings).unwrap_err().to_string();
    assert!(why.starts_with("the table of tree numbers:"), "{why}");
    std::fs::remove_dir(settings.runtime_dir.join("trees")).unwrap();

    std::fs::create_dir(settings.runtime_dir.join("attachments")).unwrap();
    let why = Setup::preflight(&settings).unwrap_err().to_string();
    assert!(why.starts_with("reading the attachments file:"), "{why}");
    std::fs::remove_dir(settings.runtime_dir.join("attachments")).unwrap();

    settings.control_socket = rig.dir.path().join("none/c.sock");
    let why = Setup::preflight(&settings).unwrap_err().to_string();
    assert!(why.starts_with("fs.control_socket: "), "{why}");
}

/// Asserts that the preflight and a start of the mount of this boot touch nothing at the mount
/// point, which may be a live mount that no one serves until this start does (a `stat` of it would
/// wait for this start's own serving): a mount point under a file, which a `mkdir` or a `stat`
/// fails on, stops neither, while a start of a new mount still makes its mount point and names the
/// key when it cannot. Catches a start that makes the mount point of a mount it takes over.
#[test]
fn the_preflight_and_a_start_of_the_boot_touch_nothing_at_the_mount_point() {
    let rig = Rig::new("tfs-mp-untouched", sample());
    let file = rig.dir.path().join("a-file");
    std::fs::write(&file, "x").unwrap();
    let settings = FsSettings {
        mountpoint: file.join("mnt"),
        ..settings(&rig)
    };
    Setup::preflight(&settings).unwrap();
    let setup = Setup::start(
        (&settings, &rig.calls()),
        (false, Restore::Before),
        Identity::Boot(7),
        None,
    )
    .unwrap();
    assert!(setup.core.attachments().is_empty());
    drop(setup);

    let fresh = FsSettings {
        mountpoint: rig.dir.path().join("made/mnt"),
        control_socket: rig.dir.path().join("f.sock"),
        ..settings
    };
    let _made = Setup::start(
        (&fresh, &rig.calls()),
        (true, Restore::Before),
        Identity::Fresh,
        None,
    )
    .unwrap();
    assert!(fresh.mountpoint.is_dir());
}
