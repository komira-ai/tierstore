//! The neutral start: what it makes without a mount. It runs on every target.

use super::{Identity, Setup, Signals, new_mount_id};
use crate::server::treefs::config::FsSettings;
use crate::server::treefs::core::Errno;
use crate::server::treefs::ino;
use crate::server::treefs::testing::{PACK, Rig, SIGNALS, attach_tree, file, sample, sha};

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

/// Asserts that a start neither reads nor writes the attachments file of an earlier release in the
/// runtime directory, so that no tree is attached again, whatever the file holds; tells the cache
/// which trees are attached, none, so that what the mount pinned for a tree is taken away; serves
/// the control socket, where an attach by digest is refused and the core has no attachment; and
/// starts the thread that detaches the idle trees lookups attached.
#[test]
fn setup_attaches_nothing_from_the_attachments_file_and_serves_the_control_socket() {
    let rig = Rig::new("tfs-start-restore", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let gone = "ab".repeat(32);
    let saved = format!("{root} run-1\n{gone} run-2\n");
    std::fs::write(rig.runtime.join("attachments"), &saved).unwrap();
    let mount = "nfs-00000007";
    let kept = pinned_for(&rig, (mount, &root), b"int a;");
    let cc: Vec<u8> = (0..3000u32).map(|i| (i % 241) as u8).collect();
    assert!(pinned_for(&rig, (mount, "not-attached"), &cc) > kept);
    let settings = settings(&rig);
    let setup = Setup::start((&settings, &rig.calls()), true, Identity::Boot(7), None).unwrap();
    assert!(setup.core.implicit().is_empty());
    assert_eq!(setup.core.trees_in_memory(), 0);
    setup.core.settled().unwrap();
    assert_eq!(rig.node.pinned_bytes(), 0);
    let answer = ask(
        &settings.control_socket,
        &format!("attach {root} for run-3"),
    );
    assert_eq!(answer["ok"], serde_json::json!(false));
    assert!(setup.core.implicit().is_empty());
    assert!(setup.core.sweeping());
    assert_eq!(
        std::fs::read_to_string(rig.runtime.join("attachments")).unwrap(),
        saved
    );
}

/// Asserts that a start that cannot do what it needs says which key it was doing it for: a runtime
/// directory or a mount point under a file, a control socket in a directory that is not there; and
/// that a backing table of an earlier release that cannot be removed (a directory) stops nothing and
/// is left where it is. None of them is a stacked-cache status.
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
        let error = Setup::start((&settings, &rig.calls()), true, Identity::Fresh, None)
            .err()
            .unwrap();
        assert!(error.to_string().contains(what), "{what}: {error}");
        assert_eq!(error.status(), 1);
    }
    std::fs::create_dir_all(rig.runtime.join("backing/inside")).unwrap();
    let setup = Setup::start((&base, &rig.calls()), true, Identity::Fresh, None).unwrap();
    assert!(rig.runtime.join("backing/inside").is_dir());
    drop(setup);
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
        let first = Setup::start((&settings, &rig.calls()), true, Identity::Fresh, None).unwrap();
        rig.reads(&first.core);
        assert_eq!(attach_tree(&first.core, &first_root), 1);
        assert_eq!(attach_tree(&first.core, &second_root), 2);
        assert!(first.core.getattr(ino::of(2, 0)).is_ok());
        assert!(first.core.detach_tree(1).is_empty());
        assert!(first.core.detach_tree(2).is_empty());
    }
    let second = Setup::start((&settings, &rig.calls()), true, Identity::Fresh, None).unwrap();
    rig.reads(&second.core);
    assert!(second.core.implicit().is_empty());
    assert_eq!(second.core.getattr(ino::of(1, 0)), Err(Errno::NoEnt));
    assert_eq!(attach_tree(&second.core, &second_root), 1);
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
    let setup = Setup::start((&settings, &rig.calls()), false, Identity::Fresh, None).unwrap();
    rig.reads(&setup.core);
    let _ = attach_tree(&setup.core, &root);
    let ino = ino::of(1, 0);
    setup.core.count(ino);
    assert!(setup.core.detach_tree(1).is_empty());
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
/// nothing in the runtime directory, a table of tree numbers that cannot be opened and a control
/// socket whose directory is not there; an attachments file that cannot be read stops nothing.
#[test]
fn preflight_passes_what_can_start_and_names_what_cannot() {
    let rig = Rig::new("tfs-start-preflight", sample());
    let mut settings = settings(&rig);
    settings.runtime_dir = rig.dir.path().join("made/runtime");
    settings.control_socket = settings.runtime_dir.join("control.sock");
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
    Setup::preflight(&settings).unwrap();
    std::fs::remove_dir(settings.runtime_dir.join("attachments")).unwrap();

    settings.control_socket = rig.dir.path().join("none/control.sock");
    let why = Setup::preflight(&settings).unwrap_err().to_string();
    assert!(why.starts_with("fs.control_socket: "), "{why}");
}
