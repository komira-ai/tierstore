//! The lock of the mount and the watch of the mount at the start of the one process: a start that
//! finds the lock held touches no mount and asks the instance that holds it again, and a node
//! whose mount is aborted or not its own does not answer `/readyz` 200 over it. Over the rig of
//! `interface_tests.rs`.

use std::os::fd::AsRawFd as _;
use std::os::unix::net::UnixDatagram;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::net::UnixListener;

use super::{FsNode, left_state, memory, platform, start_on, told};
use crate::server::Drained;
use crate::server::cache_cli_tests::probe;
use crate::server::cli::exit_status;
use crate::server::handoff::testing::within;
use crate::server::handoff::wire;
use crate::server::treefs::fakedev;
use crate::server::treefs::mount_lock::MountLock;
use crate::server::treefs::testing::FakeManager;

/// Asserts that a fresh start (no instance answers the hand-over, the store holds nothing) that
/// finds the lock of the mount held, as the instance started at the same time holds it once it has
/// its mount, aborts and detaches nothing, makes no mount and tells the service manager nothing,
/// and that a stop while it waits ends it with nothing served. Catches the second of two instances
/// started at once (a host updater's force, with both markers) aborting the mount the first
/// serves, which left the first serving an aborted connection behind `/readyz` 200.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_finds_the_mount_locked_aborts_nothing_and_ends_at_a_stop() {
    let node = FsNode::new("tsfs-lock-held");
    let settings = node.settings("", "", "127.0.0.1:0");
    let fs = settings.fs.clone().unwrap();
    // The first instance's mount is in the table, and it holds the lock.
    let held = MountLock::try_take(&fs).unwrap().expect("free");
    let manager = FakeManager::start(&node.dir.path().join("notify.sock"));
    let on_platform = platform(&manager, None, node.kernel(true));
    let waiting = start_on(settings, memory(), on_platform);
    waiting.stop.send(()).unwrap();
    let ended = within("the waiting start ends", waiting.ended)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ended, Drained { abandoned: 0 });
    assert!(!node.aborted(), "the mount the table shows is not aborted");
    assert!(
        !node.mountpoint().exists(),
        "nothing is made at the mount point"
    );
    assert!(manager.texts().is_empty(), "{:?}", manager.texts());
    drop(held);
}

/// Asserts that a start that finds the lock of the mount held asks the instance that answers on
/// the hand-over socket again while it refuses (it is busy with another taker), rather than
/// failing, and touches no mount meanwhile. Catches a start that gives up on an instance that is
/// about to hand its mount over, and is restarted until the unit's start limit leaves it failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_asks_a_busy_instance_again_while_the_mount_is_locked() {
    let node = FsNode::new("tsfs-lock-busy");
    let control = node.dir.path().join("handoff.sock");
    let server = format!(
        "handoff_socket = {:?}\nhandoff_wait = \"30s\"",
        control.display().to_string()
    );
    let settings = node.settings(&server, "", "127.0.0.1:0");
    let fs = settings.fs.clone().unwrap();
    let held = MountLock::try_take(&fs).unwrap().expect("free");
    // The instance that holds the mount: busy, it refuses every taker, and counts them.
    let asks = Arc::new(AtomicUsize::new(0));
    let socket = UnixListener::bind(&control).unwrap();
    let counted = Arc::clone(&asks);
    let busy = tokio::spawn(async move {
        loop {
            let (stream, _) = socket.accept().await.unwrap();
            let _request = wire::recv(&stream).await.unwrap();
            let refused = [
                "refused".to_owned(),
                "another taker is taking the sockets".to_owned(),
            ];
            wire::send(&stream, &refused, &[]).await.unwrap();
            let _ = counted.fetch_add(1, Ordering::SeqCst);
        }
    });
    let manager = FakeManager::start(&node.dir.path().join("notify.sock"));
    let on_platform = platform(&manager, None, node.kernel(true));
    let waiting = start_on(settings, memory(), on_platform);
    within("the start asks again", async {
        while asks.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(!waiting.ended.is_finished(), "the start waits");
    assert!(!node.aborted());
    assert!(manager.texts().is_empty(), "{:?}", manager.texts());
    waiting.stop.send(()).unwrap();
    let ended = within("the waiting start ends", waiting.ended)
        .await
        .unwrap();
    assert_eq!(ended.unwrap(), Drained { abandoned: 0 });
    busy.abort();
    drop(held);
}

/// Asserts that a node serves `/readyz` from what the watch of its mount finds: 200 while the
/// table shows its own connection at the mount point, 503 with the reason while it shows another
/// connection of this file system there, 200 again once it shows its own; and that a connection
/// the kernel aborted ends the node with status 1, its descriptor taken out of the store, so that
/// the unit starts again on a new mount. Catches a dead mount, or a mount not the node's own,
/// behind a node that says it is ready.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_is_ready_only_while_it_serves_the_mount_at_its_mount_point() {
    let node = FsNode::new("tsfs-lock-watch");
    let settings = node.settings("", "", "127.0.0.1:0");
    left_state(settings.fs.as_ref().unwrap());
    let (stored, _kept) = fakedev::pair();
    let manager = FakeManager::start(&node.dir.path().join("notify.sock"));
    let kernel = node.kernel(true);
    let table = kernel.mountinfo.clone();
    let ours = std::fs::read_to_string(&table).unwrap();
    let on_platform = platform(&manager, Some(stored.as_raw_fd()), kernel);
    let mut started = start_on(settings, memory(), on_platform);
    let bound = within("the node serves", &mut started.bound).await.unwrap();
    told(&manager, &["READY=1"]);
    let readyz = || probe(bound.s3, "/readyz");
    let (status, _) = readyz().await;
    assert_eq!(status, 200);

    std::fs::write(&table, ours.replace(" 0:77 ", " 0:78 ")).unwrap();
    let why = within("the node is not ready", async {
        loop {
            let (status, text) = readyz().await;
            if status == 503 {
                return text;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let point = node.mountpoint().display().to_string();
    assert_eq!(
        why,
        format!("not this process's mount: {point} has the connection 78, this process serves 77")
    );
    std::fs::write(&table, &ours).unwrap();
    within("the node is ready again", async {
        while readyz().await.0 != 200 {
            tokio::task::yield_now().await;
        }
    })
    .await;

    // The kernel aborts the connection: the device says so, and the node ends.
    UnixDatagram::from(stored.try_clone().unwrap())
        .shutdown(std::net::Shutdown::Both)
        .unwrap();
    let error = within("the node ends", started.ended)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(exit_status(&error), 1, "{error}");
    manager.wait_for_text("FDSTOREREMOVE=1\nFDNAME=fuse");
}

/// Asserts that a start that finds the lock of the mount held refuses (`nak`) the sockets an
/// instance that holds no mount offers, so that instance serves on, and asks again, rather than
/// taking the sockets and making a mount beside the process that holds the lock. Catches a start
/// that, offered sockets alone, aborts the mount the lock's holder serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_refuses_sockets_offered_without_the_mount_while_the_mount_is_locked() {
    let node = FsNode::new("tsfs-lock-sockets");
    let control = node.dir.path().join("handoff.sock");
    let server = format!(
        "handoff_socket = {:?}\nhandoff_wait = \"30s\"",
        control.display().to_string()
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let settings = node.settings(&server, "", &addr.to_string());
    let fs = settings.fs.clone().unwrap();
    let held = MountLock::try_take(&fs).unwrap().expect("free");
    // An instance that holds no mount: it refuses the mount line, offers its one S3 socket to the
    // ask without it, and counts the `nak`s it is told.
    let naks = Arc::new(AtomicUsize::new(0));
    let socket = UnixListener::bind(&control).unwrap();
    let counted = Arc::clone(&naks);
    let sockets = tokio::spawn(async move {
        loop {
            let (stream, _) = socket.accept().await.unwrap();
            let request = wire::recv(&stream).await.unwrap();
            if request.lines.iter().any(|line| line == "mount") {
                let refused = [
                    "refused".to_owned(),
                    "this instance holds no mount".to_owned(),
                ];
                wire::send(&stream, &refused, &[]).await.unwrap();
                continue;
            }
            let lines = ["offer".to_owned(), format!("s3 {addr}")];
            use std::os::fd::AsFd as _;
            wire::send(&stream, &lines, &[listener.as_fd()])
                .await
                .unwrap();
            let answer = wire::recv(&stream).await.unwrap();
            if answer.lines == ["nak"] {
                let _ = counted.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let manager = FakeManager::start(&node.dir.path().join("notify.sock"));
    let on_platform = platform(&manager, None, node.kernel(true));
    let waiting = start_on(settings, memory(), on_platform);
    within("the start refuses twice", async {
        while naks.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(!waiting.ended.is_finished(), "the start waits");
    assert!(!node.aborted());
    assert!(manager.texts().is_empty(), "{:?}", manager.texts());
    waiting.stop.send(()).unwrap();
    let ended = within("the waiting start ends", waiting.ended)
        .await
        .unwrap();
    assert_eq!(ended.unwrap(), Drained { abandoned: 0 });
    sockets.abort();
    drop(held);
}

/// Asserts that a start whose running instance refuses while the lock of the mount is free (an
/// instance of a release before the lock, busy with another taker) fails with that refusal, as
/// before the lock: it asks again only while another process holds the lock. Catches a start that
/// waits on an instance that holds no lock and so may never hand the mount over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_while_the_mount_is_not_locked_ends_the_start() {
    let node = FsNode::new("tsfs-lock-free-busy");
    let control = node.dir.path().join("handoff.sock");
    let server = format!(
        "handoff_socket = {:?}\nhandoff_wait = \"30s\"",
        control.display().to_string()
    );
    let settings = node.settings(&server, "", "127.0.0.1:0");
    let socket = UnixListener::bind(&control).unwrap();
    let busy = tokio::spawn(async move {
        let (stream, _) = socket.accept().await.unwrap();
        let _request = wire::recv(&stream).await.unwrap();
        let refused = [
            "refused".to_owned(),
            "another taker is taking the sockets".to_owned(),
        ];
        wire::send(&stream, &refused, &[]).await.unwrap();
    });
    let manager = FakeManager::start(&node.dir.path().join("notify.sock"));
    let on_platform = platform(&manager, None, node.kernel(true));
    let started = start_on(settings, memory(), on_platform);
    let error = within("the start fails", started.ended)
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("another taker is taking the sockets"),
        "{error}"
    );
    assert!(!node.aborted());
    within("the instance's answer", busy).await.unwrap();
}

/// Asserts that a start whose lock of the mount cannot be taken (the runtime directory's path is a
/// regular file), with no instance to ask, fails naming the directory and touches no mount.
/// Catches a start that goes on to discard and mount without the lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_whose_lock_cannot_be_taken_fails_naming_the_runtime_directory() {
    let node = FsNode::new("tsfs-lock-nodir");
    std::fs::write(node.runtime(), b"").unwrap();
    let settings = node.settings("", "", "127.0.0.1:0");
    let manager = FakeManager::start(&node.dir.path().join("notify.sock"));
    let on_platform = platform(&manager, None, node.kernel(true));
    let started = start_on(settings, memory(), on_platform);
    let error = within("the start fails", started.ended)
        .await
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("fs.runtime_dir"), "{error}");
    assert!(!node.aborted());
    assert!(manager.texts().is_empty(), "{:?}", manager.texts());
}
