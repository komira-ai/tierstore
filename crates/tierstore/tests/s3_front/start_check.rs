//! The `tierstore` binary over an S3 hot tier whose file says `conditional_delete = true`: the start
//! checks, before the proxy opens, that the store judges `If-Match` on a DELETE, in both shapes of
//! a node that open a proxy (a storage node, and a storage node with a cache in front of it).

use std::path::PathBuf;

use bytes::Bytes;
use objstore_s3::s3::fake::FakeS3;
use objstore_s3::{Capabilities, ObjectKey, ObjectStore};
use rustix::process::Signal;
use tierstore_testkit::http::client as http_client;

use crate::binary::{Running, run, start};
use crate::files::{Files, Tables};

/// The bucket of the fake S3 service.
const BUCKET: &str = "tierstore-fake";

/// The prefix of the probe objects of the start.
const PROBE: &str = "_tiering/probe/conditional-delete-";

/// The two shapes of a node whose start opens a proxy over the hot tier.
#[derive(Clone, Copy, Debug)]
enum Shape {
    /// `[hot_store]` and `[cold_store]`.
    Storage,
    /// The same with `[local_cache]` in front of the proxy.
    Combined,
}

/// A fake S3 service holding the format of an active hot tier (epoch 2), which a start reads
/// before the check.
async fn hot_store() -> FakeS3 {
    let fake = FakeS3::start().await;
    let caps = Capabilities {
        conditional_put: true,
        object_lock: false,
    };
    fake.store(caps)
        .put_new(
            &ObjectKey::new("_tiering/format").unwrap(),
            Bytes::from_static(br#"{"epoch":2,"phase":"active"}"#),
            None,
        )
        .await
        .unwrap();
    fake
}

/// The flags of a start of `shape` over the hot store `fake`, with `conditional_delete = true`, a
/// directory cold tier and, for [`Shape::Combined`], a cache directory, all in `files`'s scratch
/// directory.
fn flags(files: &Files, shape: Shape, fake: &FakeS3) -> Vec<String> {
    let root: PathBuf = files.key.parent().unwrap().to_path_buf();
    let hot_key = files.secret("hot.key", "HOTKEY\nhot-secret\n");
    let more = match shape {
        Shape::Storage => String::new(),
        Shape::Combined => format!(
            "\n[local_cache]\npath = {:?}\nbudget = \"1MiB\"\nfree_floor = 0\n\n[[policy]]\nprefix = \"cas/\"\n\
             cache = true\n",
            root.join("cache").display().to_string()
        ),
    };
    let tables = Tables {
        more,
        proxy_id: "start-check".to_owned(),
        hot: format!(
            "kind = \"s3\"\nbucket = {BUCKET:?}\nendpoint = {:?}\ncredentials_file = {:?}\n\
             conditional_delete = true\nbudget = \"1MiB\"\nlease_ttl = \"5s\"\nlock_file = {:?}",
            fake.endpoint(),
            hot_key.display().to_string(),
            root.join("hot.lock").display().to_string(),
        ),
        cold: format!(
            "kind = \"dir\"\npath = {:?}",
            root.join("cold").display().to_string()
        ),
        ..Tables::default()
    };
    files.flags_of(&tables, &["--drain-lb-wait", "50ms"])
}

/// The methods of the requests `fake` took for a probe object of the start, in order.
fn probe_methods(fake: &FakeS3) -> Vec<String> {
    fake.requests()
        .iter()
        .filter(|line| line.contains(PROBE))
        .map(|line| line.split(' ').next().unwrap_or("").to_owned())
        .collect()
}

/// The keys `fake` holds under the prefix of the probe objects.
fn probes_left(fake: &FakeS3) -> Vec<String> {
    fake.keys()
        .into_iter()
        .filter(|key| key.starts_with("_tiering/probe/"))
        .collect()
}

/// Asserts that a start of `shape` over a store that takes a DELETE whose `If-Match` names another
/// tag exits with status 2 before the proxy opens (no start line, so it is never ready), that its
/// last line on stderr names the store, what it did and the key of the file to set, and that the
/// probe object is removed.
async fn refused_over_a_store_that_ignores_if_match(shape: Shape) {
    let fake = hot_store().await;
    fake.ignore_delete_condition();
    let files = Files::new("bin-start-check-ignores");
    let flags = flags(&files, shape, &fake);
    let (code, out, err) = tokio::task::spawn_blocking(move || run(&flags))
        .await
        .unwrap();
    assert_eq!((code, out.as_str()), (2, ""), "{shape:?}: {err}");
    let key = err
        .split_once("probe object \"")
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(key, _)| key.to_owned())
        .unwrap_or_else(|| panic!("{shape:?}: no probe object named: {err}"));
    assert!(key.starts_with(&format!("{PROBE}start-check-")), "{key}");
    let expected = format!(
        "tierstore: the hot store s3:{BUCKET} ({}) ignores If-Match on a DELETE: it removed the \
         probe object {key:?} on a DELETE whose If-Match named another tag: \
         hot_store.conditional_delete must be false for it",
        fake.endpoint()
    );
    assert_eq!(
        err.lines().last(),
        Some(expected.as_str()),
        "{shape:?}: {err}"
    );
    assert_eq!(
        probe_methods(&fake),
        ["PUT", "DELETE", "DELETE"],
        "{shape:?}"
    );
    assert_eq!(probes_left(&fake), Vec::<String>::new(), "{shape:?}");
}

/// Asserts that a start of `shape` over a store that enforces `If-Match` on a DELETE probes it
/// once (a PUT, a DELETE naming another tag, a HEAD, a DELETE naming its tag), leaves no probe
/// object, prints its start line and serves, and exits with status 0 on SIGTERM.
async fn started_over_a_store_that_enforces_if_match(shape: Shape) -> String {
    let fake = hot_store().await;
    let files = Files::new("bin-start-check-enforces");
    let flags = flags(&files, shape, &fake);
    let mut running: Running = tokio::task::spawn_blocking(move || start(&flags))
        .await
        .unwrap();
    assert_eq!(
        probe_methods(&fake),
        ["PUT", "DELETE", "HEAD", "DELETE"],
        "{shape:?}"
    );
    assert_eq!(probes_left(&fake), Vec::<String>::new(), "{shape:?}");
    let ready = format!("http://{}/readyz", running.addr());
    let probe = http_client().get(&ready).send().await.unwrap();
    assert_eq!(probe.status(), 200, "{shape:?}");
    let line = running.line().to_owned();
    running.signal(Signal::TERM);
    assert_eq!(running.exit_code().await, Some(0), "{shape:?}");
    line
}

/// Asserts the refusal of [`refused_over_a_store_that_ignores_if_match`] for a storage node.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storage_node_over_a_hot_store_that_ignores_if_match_on_delete_exits_2() {
    refused_over_a_store_that_ignores_if_match(Shape::Storage).await;
}

/// Asserts the refusal of [`refused_over_a_store_that_ignores_if_match`] for a node with a cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_combined_node_over_a_hot_store_that_ignores_if_match_on_delete_exits_2() {
    refused_over_a_store_that_ignores_if_match(Shape::Combined).await;
}

/// Asserts the start of [`started_over_a_store_that_enforces_if_match`] for a storage node.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storage_node_over_a_hot_store_that_enforces_if_match_on_delete_starts() {
    started_over_a_store_that_enforces_if_match(Shape::Storage).await;
}

/// Asserts the start of [`started_over_a_store_that_enforces_if_match`] for a node with a cache,
/// which announces itself as one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_combined_node_over_a_hot_store_that_enforces_if_match_on_delete_starts() {
    let line = started_over_a_store_that_enforces_if_match(Shape::Combined).await;
    assert!(line.contains("mode=storage-cache"), "{line}");
}
