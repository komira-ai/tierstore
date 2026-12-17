//! The outbox's lane file across releases: the release before the generation (`v0.3.284`, the
//! dev-dependency `tierstore_outbox_prev`, the real `tierstore` library of its commit) is started
//! as a cache node over an outbox directory that holds a lane file this branch's records are
//! written in, and replays and copies it to an S3 service (the in-process loopback service of
//! `objstore-s3`). The outbox module of that release is private, so the node is run through the
//! binary's own entry point (`server::cli::main`). The same release is also started over claim
//! objects of this branch's format 1 in the upstream (`the_previous_release_ignores_claim_objects`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::ffi::OsString;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use std::time::Duration;

use bytes::Bytes;
use futures::channel::oneshot;
use objstore_s3::s3::fake::FakeS3;
use tierstore::s3::{Addressing, Capabilities, Credentials, S3Config};
use tierstore::{Backend, S3Backend};
use tierstore_testkit::dir::TestDir;
use tierstore_testkit::port::Lent;

/// A lane file of version 1 without a generation: a create-only put of `a/b` in group `g` with the
/// body `hello`, a put given up (void), and a delete of `a/b`.
const LANE: &[u8] =
    include_bytes!("../../tierstore/tests/stored_formats/fixtures/outbox_lane_v1.bin");

/// The same three records, the put of `a/b` and a delete of `a/c` with a generation (7) at the end
/// of their headers, after the fields version 1 has.
const LANE_WITH_GENERATIONS: &[u8] =
    include_bytes!("../../tierstore/tests/stored_formats/fixtures/outbox_lane_v1_generation.bin");

/// A claim object of format 1 (`claim_v1_newer.json`): generation 4 of `node-b` with a peer, one
/// earlier claimant that has a field this release's format does not name, and a field of a later
/// writer after them, which a reader keeps.
const CLAIM_NEWER: &[u8] =
    include_bytes!("../../tierstore/tests/stored_formats/fixtures/claim_v1_newer.json");

/// A claim object of format 1 (`claim_v1_earlier.json`): generation 3 of `node-a`, no earlier
/// claimant.
const CLAIM_EARLIER: &[u8] =
    include_bytes!("../../tierstore/tests/stored_formats/fixtures/claim_v1_earlier.json");

/// The name of the first lane file of an outbox directory: twenty digits and `.lane`.
const LANE_NAME: &str = "00000000000000000001.lane";

/// A cache node's file under `dir` that listens on the address `front` (a loopback port, or 0 for
/// one the system picks), writes through to the S3 service at `endpoint`, and has an outbox in
/// `dir/outbox` (with the report prefix `state_prefix` when there is one); its path.
fn node_file(dir: &Path, endpoint: &str, front: &str, state_prefix: Option<&str>) -> OsString {
    let mut paths = Vec::new();
    for name in ["access.key", "cold.credentials"] {
        let path = dir.join(name);
        std::fs::write(&path, "AKID\n0123456789abcdef\n").unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        paths.push(path.display().to_string());
    }
    let state = state_prefix.map_or_else(String::new, |prefix| {
        format!("state_prefix = \"{prefix}\"\n")
    });
    let text = format!(
        "[[interface]]\ntype = \"s3\"\nparams = {{ addresses = [\"{front}\"] }}\n\n\
         [server]\nproxy_id = \"c1\"\nbucket = \"tier-bucket\"\naccess_key_file = \"{key}\"\n\n\
         [local_cache]\npath = \"{cache}\"\nbudget = \"8MiB\"\nwrite_through = true\n\n\
         [local_cache.outbox]\npath = \"{outbox}\"\nbudget = \"8MiB\"\n{state}\n\
         [cold_store]\nkind = \"s3\"\nbucket = \"cold\"\nendpoint = \"{endpoint}\"\n\
         credentials_file = \"{credentials}\"\n\n\
         [[policy]]\nprefix = \"a/\"\ncache = true\n",
        key = paths[0],
        credentials = paths[1],
        cache = dir.join("cache").display(),
        outbox = dir.join("outbox").display(),
    );
    let path = dir.join("tierstore.toml");
    std::fs::write(&path, text).unwrap();
    path.into_os_string()
}

/// The writes (`PUT` and `DELETE`) that `s3` has taken of the keys `a/b` and `a/c`, each as its
/// method and key, in key order and then in the order it took them.
fn writes_of_a(s3: &FakeS3) -> Vec<(String, String)> {
    let mut writes = Vec::new();
    for line in s3.requests() {
        let Some((method, target)) = line.split_once(' ') else {
            continue;
        };
        let path = target.split('?').next().unwrap_or_default();
        let key = ["a/b", "a/c"]
            .into_iter()
            .find(|key| path.ends_with(&format!("/{key}")));
        if let Some(key) = key
            && matches!(method, "PUT" | "DELETE")
        {
            writes.push((method.to_owned(), key.to_owned()));
        }
    }
    writes.sort_by(|a, b| a.1.cmp(&b.1));
    writes
}

/// Starts the previous release as a cache node under `dir`, over an outbox directory whose one
/// lane file holds `lane`, and gives the writes of `a/b` and `a/c` that a fresh S3 service has
/// taken once they are `count`: the release replays the directory when it starts, and its copier
/// sends each record.
///
/// The node blocks until it is signalled and this test never signals it: it runs on a thread of
/// its own, and the process ends when the test returns, which ends that thread. So `dir` is
/// the caller's, kept until then. If the node ends on its own (a refused file, a start that
/// fails), the status it ended with fails the test.
async fn copied_by_the_previous_release(
    lane: &[u8],
    dir: &TestDir,
    count: usize,
) -> Vec<(String, String)> {
    // The release's S3 client is built on reqwest's defaults, which look for a process-wide rustls
    // provider here, as in `tests/s3.rs`; a second install is refused and the provider stays ring.
    drop(rustls::crypto::ring::default_provider().install_default());
    std::fs::create_dir_all(dir.path().join("outbox")).unwrap();
    std::fs::write(dir.path().join("outbox").join(LANE_NAME), lane).unwrap();
    let s3 = FakeS3::start().await;
    let file = node_file(dir.path(), s3.endpoint(), "127.0.0.1:0", None);
    let (ended, status) = oneshot::channel();
    std::thread::spawn(move || {
        let args = vec![
            OsString::from("tierstore"),
            OsString::from("--config"),
            file,
        ];
        let code = tierstore_outbox_prev::server::cli::main(args);
        drop(ended.send(format!("{code:?}")));
    });
    // Each request the service takes wakes the look, so nothing here waits for a time: the look
    // ends when `count` writes have reached the service, or when the node has ended.
    let reached = s3.wait_for(|s3| writes_of_a(s3).len() >= count);
    tokio::select! {
        () = reached => {}
        ended = status => panic!("the previous release ended before it copied the lane: {ended:?}"),
    }
    writes_of_a(&s3)
}

/// Asserts that the previous release, started over an outbox directory whose lane file holds the
/// records of version 1 (the control) and over one whose put and delete carry a generation after
/// the fields it knows, replays each and sends its records to the upstream. In the control, the
/// delete of `a/b` cancels its put before the copier starts, as that release does for a key whose
/// delete is committed after its put, so only the delete is sent. With generations, the put of
/// `a/b` and the delete of `a/c` are both sent, and nothing for the void record: a record that
/// carries a generation is read as a record, not passed over or kept as one of a kind the release
/// does not know, so the field at the end of its header changes nothing for that release.
#[tokio::test]
async fn the_previous_release_reads_a_lane_with_generations() {
    let write = |method: &str, key: &str| (method.to_owned(), key.to_owned());
    let root = env!("CARGO_TARGET_TMPDIR");
    let (v1, with) = (
        TestDir::under(root, "compat-outbox-lane-v1"),
        TestDir::under(root, "compat-outbox-lane-gen"),
    );
    let control = copied_by_the_previous_release(LANE, &v1, 1).await;
    assert_eq!(control, [write("DELETE", "a/b")]);
    let written = copied_by_the_previous_release(LANE_WITH_GENERATIONS, &with, 2).await;
    assert_eq!(written, [write("PUT", "a/b"), write("DELETE", "a/c")]);
}

/// The key of the claim object of a claimable prefix under `state/`: `state/claims/` and the
/// SHA-256 of the prefix, in lowercase hex (`docs/design/write-behind-ownership.md` 4.4). The
/// digests are those of `tables/t1/` and `tables/t0/`; the bytes put under the second are those of
/// a fixture that names `tables/t1/`, which a node that ignores the objects does not notice.
const CLAIM_KEYS: [&str; 2] = [
    "state/claims/1ea190058b14be6669ef558c766f28ef5ede639175473e514c3666f8b0b9d339",
    "state/claims/2d0f44769f2651de2678bd640d86fada4a04097ab26ede13301401a23b32220d",
];

/// A client of the S3 service or node at `endpoint`, for the bucket `bucket`, signing with the
/// key `AKID` that both the service and the node's front take.
fn client(endpoint: &str, bucket: &str) -> S3Backend {
    S3Backend::new(S3Config {
        endpoint: endpoint.to_owned(),
        region: "us-east-1".to_owned(),
        bucket: bucket.to_owned(),
        addressing: Addressing::Path,
        ca_pem: None,
        credentials: Credentials::new("AKID", "0123456789abcdef"),
        capabilities: Capabilities::default(),
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(30),
        min_body_rate: None,
    })
    .unwrap()
}

/// Asserts that the previous release, started as a cache node whose outbox has a `state_prefix`
/// (`state/`) over an upstream that holds two claim objects of format 1 under `state/claims/`,
/// neither reads nor changes them: once the node serves a write through under its policy's prefix
/// (which it answers after the upstream has the object), the upstream has taken no request that
/// names `claims`, whether a GET or a HEAD of an object, a write, a delete or a listing, and the
/// two objects hold the bytes they were written with. The node file has no `writers` and no
/// `claim_segments`: that release refuses `writers = "node"`, so it is the file of a node that
/// writes through, and the claim objects are those of another node of the cluster, of this branch
/// or of a later one. The node is not stopped: it runs on a thread that ends with the test
/// process (see `copied_by_the_previous_release`), so what the test holds is the requests the
/// upstream took from its start to the write it served.
#[tokio::test]
async fn the_previous_release_ignores_claim_objects() {
    drop(rustls::crypto::ring::default_provider().install_default());
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "compat-claims-ignored");
    let s3 = FakeS3::start().await;
    let seed = client(s3.endpoint(), "cold");
    let objects = [(CLAIM_KEYS[0], CLAIM_NEWER), (CLAIM_KEYS[1], CLAIM_EARLIER)];
    for (key, bytes) in objects {
        seed.put(key, Bytes::from_static(bytes)).await.unwrap();
    }
    let seeded = s3.requests().len();

    // The port is lent for the node to bind by itself; the front is asked until it answers.
    let port = Lent::new();
    let front = format!("127.0.0.1:{}", port.port());
    let file = node_file(dir.path(), s3.endpoint(), &front, Some("state/"));
    let (ended, status) = oneshot::channel();
    std::thread::spawn(move || {
        let args = vec![
            OsString::from("tierstore"),
            OsString::from("--config"),
            file,
        ];
        let code = tierstore_outbox_prev::server::cli::main(args);
        drop(ended.send(format!("{code:?}")));
    });
    let node = client(&format!("http://{front}"), "tier-bucket");
    let served = async {
        loop {
            match node.put("a/served", Bytes::from_static(b"through")).await {
                Ok(()) => return,
                Err(_) => tokio::task::yield_now().await,
            }
        }
    };
    tokio::select! {
        () = served => {}
        ended = status => panic!("the previous release ended before it served a write: {ended:?}"),
    }

    assert_eq!(
        seed.get("a/served", None).await.unwrap(),
        Bytes::from_static(b"through"),
        "the write reached the upstream"
    );
    let taken = s3.requests();
    let asked: Vec<&String> = taken[seeded..]
        .iter()
        .filter(|line| line.contains("claims"))
        .collect();
    assert!(asked.is_empty(), "requests naming the claims: {asked:?}");
    let read: Vec<String> = s3
        .reads()
        .into_iter()
        .map(|read| read.key)
        .filter(|key| key.contains("claims"))
        .collect();
    assert!(read.is_empty(), "claim objects read: {read:?}");
    for (key, bytes) in objects {
        assert_eq!(
            seed.get(key, None).await.unwrap(),
            Bytes::from_static(bytes),
            "{key}"
        );
    }
    let kept: Vec<String> = s3
        .keys()
        .into_iter()
        .filter(|key| key.starts_with("state/claims/"))
        .collect();
    assert_eq!(kept, CLAIM_KEYS, "no claim object came or went");
}
