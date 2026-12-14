//! The live rig over stand-ins: this crate's `fake-s3` as the upstream, as the rig starts it,
//! and again as the node (a process that prints a start line, has a memory and takes signals,
//! but serves no provider), with a provider served on the node's socket by the test. Its name
//! ends in `_integration`: the rig reads the node's `/proc/<pid>/status`.

#![cfg(target_os = "linux")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use objstore_s3::s3::fake::Serving;
use support::provider::FakeProvider;
use tierstore_blackbox::job::{self, COMMITTED, Job};
use tierstore_blackbox::live::{Live, NodeCommand, Ownership, Setup, Tuning};
use tierstore_blackbox::metrics::Gauges;
use tierstore_blackbox::provider::{Code, source};
use tierstore_blackbox::rig::{Call, Member, Rig as _, Target};
use tierstore_blackbox::tree::{Tree, TreeFault};
use tierstore_testkit::dir::TestDir;

fn scratch(name: &str) -> (TestDir, PathBuf) {
    let temp = std::env::temp_dir();
    TestDir::for_socket(
        &[temp.as_path(), Path::new(support::SCRATCH)],
        name,
        "provider.sock",
    )
}

/// The stand-in node: `fake-s3` on a control socket of its own at each start, but at the starts
/// in `failing`, which get a flag it refuses.
fn stand_in(dir: &Path, failing: &'static [usize]) -> NodeCommand {
    let starts = Arc::new(AtomicUsize::new(0));
    let dir = dir.to_owned();
    Box::new(move |_file: &Path| {
        let n = starts.fetch_add(1, Ordering::SeqCst);
        let mut command = Command::new(support::FAKE_S3);
        if failing.contains(&n) {
            command.arg("--no-such-flag");
        } else {
            command
                .arg("--control")
                .arg(dir.join(format!("node-{n}.sock")));
        }
        command
    })
}

/// A PUT of `bytes` under `key` of the bucket `cas`, unsigned, to the S3 service at `address`:
/// its status line.
fn put_raw(address: &str, key: &str, bytes: &[u8]) -> String {
    use std::io::{BufRead as _, BufReader, Write as _};
    let mut sock = std::net::TcpStream::connect(address).unwrap();
    let head = format!(
        "PUT /cas/{key} HTTP/1.1\r\nhost: {address}\r\ncontent-length: {}\r\n\r\n",
        bytes.len()
    );
    sock.write_all(head.as_bytes()).unwrap();
    sock.write_all(bytes).unwrap();
    let mut line = String::new();
    BufReader::new(&mut sock).read_line(&mut line).unwrap();
    line.trim_end().to_owned()
}

fn setup(dir: &Path, small_disk: Option<PathBuf>) -> Setup {
    Setup {
        dir: dir.to_owned(),
        fake_s3: PathBuf::from(support::FAKE_S3),
        small_disk,
        budget_mib: 64,
        max_placements: Some(8),
        write_through: false,
        max_concurrent_fills: None,
        answer_delay_ms: 0,
        fs: true,
        socket_wait: Duration::from_secs(30),
        switching: false,
        handover_wait: Duration::from_secs(30),
        farm: false,
        job: Vec::new(),
        tuning: Tuning::default(),
        ownership: None,
    }
}

/// Asserts what the rig does from outside: the node file it writes, the tree it puts into the
/// upstream, the agent's calls on the node's socket, a read of an empty mount, the placements
/// in the cache directory, `/readyz` of the node and a read through its S3 front, each answer as
/// the node gave it, the node's memory, `/metricz` of its front, the upstream's modes and
/// counts, a restart, the clock, and a stop of both processes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_live_rig_drives_its_node_and_upstream_from_outside() {
    let (dir, socket) = scratch("live-rig");
    let provider = FakeProvider::serve(&socket, &dir.path().join("trees"));
    let nowhere = dir.path().join("nowhere");
    let mut live = Live::start(
        setup(dir.path(), Some(nowhere.clone())),
        stand_in(dir.path(), &[]),
    )
    .await
    .unwrap();
    let file = std::fs::read_to_string(dir.path().join("node.toml")).unwrap();
    assert!(
        file.contains(&format!("path   = \"{}\"", nowhere.join("cache").display())),
        "{file}"
    );
    assert!(file.ends_with("[trees]\nmax_placements = 8\n"), "{file}");
    assert!(
        file.contains("endpoint         = \"http://127.0.0.1:"),
        "{file}"
    );

    let tree = Tree::new("live", 2, 16).unwrap();
    live.put(&tree).await.unwrap();
    let one = source("blackbox-agent", "js.live-0", 0);
    live.prepare(&one, tree.key()).await.unwrap();
    let at = live.mount(&one).await.unwrap();
    assert_eq!(at, dir.path().join("trees/js.live-0/0"));
    let empty = live.read(&at, &tree).await.unwrap_err();
    assert!(matches!(empty, TreeFault::Unreadable { .. }), "{empty}");
    live.release(&one).await.unwrap();
    assert!(provider.prepared().is_empty());

    // The stand-in node is a fake S3 holding nothing: its /readyz is an empty listing, and its
    // front has the pack only once the test puts it there.
    assert_eq!(
        live.ready().await.unwrap(),
        (
            200,
            "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>".to_owned()
        )
    );
    let (pack, bytes) = &tree.objects()[0];
    let missing = live.front_read(pack, bytes.len() as u64).await.unwrap_err();
    assert_eq!(missing, format!("object {pack} not found"));
    let started = std::fs::read_to_string(dir.path().join("logs/tierstore.out")).unwrap();
    let node = started
        .split_whitespace()
        .find_map(|word| word.strip_prefix("listen="))
        .unwrap();
    assert_eq!(put_raw(node, pack, bytes), "HTTP/1.1 200 OK");
    assert_eq!(
        live.front_read(pack, bytes.len() as u64).await.unwrap(),
        *bytes
    );
    assert_eq!(
        live.front_read(pack, 16).await.unwrap(),
        bytes[..16].to_vec()
    );
    assert_eq!(live.placements().unwrap(), 0);
    assert!(live.resident().unwrap() > 0);
    match live.gauges().await {
        Ok(gauges) => assert_eq!(gauges, Gauges::default()),
        Err(why) => assert!(why.contains("/metricz answered "), "{why}"),
    }
    live.serve_as(Serving::Failing {
        prefix: String::new(),
        status: 503,
    })
    .await
    .unwrap();
    let refused = live.put(&tree).await.unwrap_err();
    assert!(
        refused.starts_with("PUT /cas/cas/p/") && refused.ends_with(" to fake-s3 answered 503"),
        "{refused}"
    );
    let refused = live
        .serve_as(Serving::Failing {
            prefix: String::new(),
            status: 200,
        })
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        "fake-s3 answered \"fail 200 \" with \"refused: \\\"200\\\" is not a status of 400 to 599\""
    );
    for serving in [
        Serving::Stalled {
            prefix: "cas/p/".to_owned(),
        },
        Serving::Failing {
            prefix: String::new(),
            status: 503,
        },
        Serving::All,
    ] {
        live.serve_as(serving).await.unwrap();
    }
    assert_eq!(live.stalled().await.unwrap(), 0);

    assert!(live.alive());
    live.restart().await.unwrap();
    assert!(live.alive());
    let refused = live.fill_disk().unwrap_err();
    assert!(
        refused.starts_with(&format!("filling {}: ", nowhere.join("ballast").display())),
        "{refused}"
    );
    let refused = live.free_disk().unwrap_err();
    assert!(
        refused.starts_with(&format!("{}: ", nowhere.join("ballast").display())),
        "{refused}"
    );
    let before = live.now();
    live.pause(Duration::from_millis(1)).await;
    // The rig's clock moves on with a pause: the cases' waits rest on it.
    assert!(live.now() > before);
    std::fs::remove_file(dir.path().join("upstream.sock")).unwrap();
    let refused = live.stalled().await.unwrap_err();
    assert!(
        refused.starts_with("fake-s3's control socket, \"stats\": "),
        "{refused}"
    );
    live.stop().await.unwrap();
}

/// Asserts the rig of a node on the farm's own node file: the file moved onto the case (the cold
/// store at the rig's upstream, the farm's bucket), the cache at the farm's path below the case,
/// the trees written into the farm's bucket and the upstream's count of the requests of a key;
/// a stand-in job run by the rig's command, which reports what it saw; files held open and read
/// again through their descriptors, and let go; and the errors of each.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_live_rig_runs_the_farm_file_a_stand_in_job_and_held_files() {
    let (dir, socket) = scratch("live-farm");
    let _provider = FakeProvider::serve(&socket, &dir.path().join("trees"));
    let mut farm = setup(dir.path(), None);
    farm.farm = true;
    farm.job = vec![support::DRIVER.into()];
    let mut live = Live::start(farm, stand_in(dir.path(), &[])).await.unwrap();
    let file = std::fs::read_to_string(dir.path().join("node.toml")).unwrap();
    assert!(file.contains("bucket = \"build-cas\""), "{file}");
    assert!(
        file.contains(&format!(
            "endpoint = \"http://{}\"",
            live.upstream_address()
        )),
        "{file}"
    );
    assert_eq!(live.cache_dir(), dir.path().join("cache/build-cas"));
    assert_eq!(live.mountpoint(), dir.path().join("fs"));
    assert_eq!(live.placements().unwrap(), 0);

    let tree = Tree::new("farm", 1, 16).unwrap();
    live.put(&tree).await.unwrap();
    let (pack, _) = &tree.objects()[0];
    assert_eq!(live.requests_of(pack).await.unwrap(), 1);
    assert_eq!(live.requests_of("cas/p/none").await.unwrap(), 0);

    let at = dir.path().join("tree");
    let (first, sha256) = tree.first_file();
    let path = at.join(first);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"x").unwrap();
    let put = dir.path().join("put");
    std::fs::create_dir(&put).unwrap();
    let job = Job {
        tree: at.clone(),
        file: first.to_owned(),
        sha256,
        put: put.clone(),
        name: "out".to_owned(),
    };
    let seen = live.job(&job).await.unwrap();
    assert_eq!(
        seen.ids,
        (
            rustix::process::getuid().as_raw(),
            rustix::process::getgid().as_raw()
        )
    );
    assert_eq!(
        seen.read,
        Err(format!(
            "{}: 1 bytes that are not the tree's",
            path.display()
        ))
    );
    assert_eq!(seen.commit, Ok(()));
    assert_eq!(std::fs::read(put.join("out")).unwrap(), COMMITTED);

    live.hold(&at, &tree).unwrap();
    live.hold(&at, &tree).unwrap();
    let wrong = format!("the held {}: 1 bytes that are not its own", path.display());
    assert_eq!(live.read_held().await, [wrong.clone(), wrong]);
    live.let_go();
    assert!(live.read_held().await.is_empty());
    let none = dir.path().join("none");
    let refused = live.hold(&none, &tree).unwrap_err();
    assert!(
        refused.starts_with(&format!("{}: ", none.join(first).display())),
        "{refused}"
    );
    live.hold(&at, &tree).unwrap();

    assert_eq!(
        job::run(&[], &job),
        Err("this rig has no command to run a stand-in job by".to_owned())
    );
    let refused = job::run(&[support::FAKE_S3.into()], &job).unwrap_err();
    assert!(
        refused.starts_with("the stand-in job ended exit status: 2: "),
        "{refused}"
    );
    let gone = dir.path().join("no-program");
    let refused = job::run(&[gone.clone().into()], &job).unwrap_err();
    assert!(
        refused.starts_with(&format!("the stand-in job {gone:?}: ")),
        "{refused}"
    );

    std::fs::remove_file(dir.path().join("upstream.sock")).unwrap();
    let refused = live.requests_of(pack).await.unwrap_err();
    assert!(
        refused.starts_with(&format!("fake-s3's control socket, \"seen {pack}\": ")),
        "{refused}"
    );
    live.stop().await.unwrap();
}

/// Asserts that a node that does not come back from a restart leaves a rig that says so: no
/// memory to read, not alive, no restart; that such a rig still stops its upstream; and that a
/// case without a disk of its own cannot fill one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_that_does_not_come_back_leaves_a_rig_that_says_so() {
    let (dir, socket) = scratch("live-gone");
    let _provider = FakeProvider::serve(&socket, &dir.path().join("trees"));
    let mut live = Live::start(setup(dir.path(), None), stand_in(dir.path(), &[1]))
        .await
        .unwrap();
    let none = "this case's cache has no disk of its own";
    assert_eq!(live.fill_disk().unwrap_err(), none);
    assert_eq!(live.free_disk().unwrap_err(), none);
    let refused = live.restart().await.unwrap_err();
    assert_eq!(
        refused,
        "tierstore ended before it printed its start line (exit status: 2); see tierstore.err: \
         error: unexpected argument '--no-such-flag' found"
    );
    assert!(!live.alive());
    assert_eq!(live.resident().unwrap_err(), "the node is not running");
    assert_eq!(live.restart().await.unwrap_err(), "the node is not running");
    live.stop().await.unwrap();
}

/// Asserts that a rig that cannot start says why: an upstream program that is not there, a node
/// whose provider socket takes no connection in time, and a case directory that is a file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rig_that_cannot_start_says_why() {
    let (dir, _) = scratch("live-unstarted");
    let mut missing = setup(dir.path(), None);
    missing.fake_s3 = dir.path().join("no-fake");
    let refused = Live::start(missing, stand_in(dir.path(), &[]))
        .await
        .err()
        .unwrap();
    assert!(
        refused.starts_with("fake-s3 could not be started: "),
        "{refused}"
    );

    let mut quick = setup(dir.path(), None);
    quick.dir = dir.path().join("quick");
    quick.socket_wait = Duration::ZERO;
    let refused = Live::start(quick, stand_in(dir.path(), &[]))
        .await
        .err()
        .unwrap();
    assert_eq!(
        refused,
        format!(
            "the node's provider socket {} took no connection within 0ns",
            dir.path().join("quick/provider.sock").display()
        )
    );

    let file = dir.path().join("a-file");
    std::fs::write(&file, b"x").unwrap();
    let mut filed = setup(dir.path(), None);
    filed.dir = file.clone();
    let refused = Live::start(filed, stand_in(dir.path(), &[]))
        .await
        .err()
        .unwrap();
    assert!(
        refused.starts_with(&format!("{}: ", file.join("logs").display())),
        "{refused}"
    );
}

/// Asserts that a start waits, looking again, for a provider socket that takes a connection
/// only some time after the node's start line: here, once the stand-in node is running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_waits_for_a_socket_bound_after_the_start_line() {
    let (dir, socket) = scratch("live-late");
    let root = dir.path().to_owned();
    let late = tokio::spawn(async move {
        while !root.join("node-0.sock").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        FakeProvider::serve(&socket, &root.join("trees"))
    });
    let live = Live::start(setup(dir.path(), None), stand_in(dir.path(), &[]))
        .await
        .unwrap();
    let _provider = late.await.unwrap();
    live.stop().await.unwrap();
}

/// Asserts that a node without its `fs` interface, and so without its mount provider, counts as
/// started at its start line, with no wait for a provider's socket that no process binds, and
/// that a Prepare of it has no answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_without_fs_starts_with_no_provider_to_wait_for() {
    let (dir, socket) = scratch("live-no-fs");
    let mut no_fs = setup(dir.path(), None);
    no_fs.fs = false;
    no_fs.socket_wait = Duration::ZERO;
    let mut live = Live::start(no_fs, stand_in(dir.path(), &[])).await.unwrap();
    let file = std::fs::read_to_string(dir.path().join("node.toml")).unwrap();
    assert!(!file.contains("mount-provider"));
    let refused = live
        .prepare(&source("blackbox-agent", "js.no-fs-0", 0), "t")
        .await
        .unwrap_err();
    assert_eq!(refused.code, Code::NoAnswer);
    assert!(
        refused
            .message
            .starts_with(&format!("{}: ", socket.display())),
        "{refused}"
    );
    live.stop().await.unwrap();
}

/// Asserts the calls of a rig of write-behind ownership, over stand-ins that are S3 services: the
/// second node is started with its own node file in `b`, with the peer key and the outbox of the
/// cases; a call goes to the node it names (each stand-in holds what was put to it alone) and to the
/// upstream, which is a service of its own; a rig with no second node refuses a call to it; and a
/// rig whose second node is gone is not alive.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_goes_to_the_node_or_the_upstream_it_names() {
    let (dir, _) = scratch("live-calls");
    let mut own = setup(dir.path(), None);
    own.fs = false;
    own.write_through = true;
    own.ownership = Some(Ownership {
        second: true,
        peers: true,
        weed: None,
    });
    let mut live = Live::start(own, stand_in(dir.path(), &[])).await.unwrap();
    let file = std::fs::read_to_string(dir.path().join("b").join("node.toml")).unwrap();
    let writers = file
        .lines()
        .any(|line| line.split_whitespace().collect::<String>() == "writers=\"node\"");
    assert!(writers, "{file}");
    assert!(dir.path().join("b").join("peer.key").exists());
    let (a, b) = (Target::Node(Member::A), Target::Node(Member::B));
    let put = Call::put("/cas/wb/k", b"bytes".to_vec());
    assert_eq!(live.call(a, &put).await.unwrap().status, 200);
    let got = live.call(a, &Call::get("/cas/wb/k")).await.unwrap();
    assert_eq!((got.status, got.text()), (200, "bytes".to_owned()));
    assert_eq!(
        live.call(b, &Call::get("/cas/wb/k")).await.unwrap().status,
        404
    );
    let upstream = Call::get("/cas/wb/k").unsigned();
    assert_eq!(
        live.call(Target::Upstream, &upstream).await.unwrap().status,
        404
    );
    assert!(live.alive());
    live.stop().await.unwrap();

    let (dir, _) = scratch("live-calls-one");
    let mut one = setup(dir.path(), None);
    one.fs = false;
    let mut live = Live::start(one, stand_in(dir.path(), &[])).await.unwrap();
    let refused = live.call(b, &put).await.unwrap_err();
    assert_eq!(refused, "this rig has no second node");
    live.stop().await.unwrap();
}
