//! `tierstore stub-backfill`: what a dry run counts, what a run writes to each kind of key the cold
//! tier lists, the refusal of a format that does not run on markers in the bucket, the failures of
//! a key, and the verb from its arguments to its exit status. Every tier is in memory.

use std::sync::Arc;

use bytes::Bytes;
use tierstore_testkit::dir::TestDir;

use super::super::testing::{args, status};
use super::{Backfilled, backfill, run, stub_one, under_lock};
use crate::faulty::{FaultyBackend, Op};
use crate::{
    Backend, Error, MarkBirth, MarkerState, MarkerWhy, Markers, MarkersConfig, MemoryBackend, Stub,
    TestClock, TokioSleeper,
};

const FORMAT: &str = r#"{"epoch":3,"marks_bucket":"hot-marks","phase":"active-marks"}"#;

/// The hot tier (behind a fault injector, with the format that runs markers in `hot-marks`), the
/// markers of that bucket, and the cold tier.
struct Rig {
    hot: Arc<FaultyBackend>,
    marks: Arc<MemoryBackend>,
    markers: Markers,
    cold: Arc<MemoryBackend>,
}

impl Rig {
    async fn new() -> Self {
        let hot_mem = Arc::new(MemoryBackend::new());
        hot_mem
            .put("_tiering/format", Bytes::from_static(FORMAT.as_bytes()))
            .await
            .unwrap();
        let marks = Arc::new(MemoryBackend::new());
        let markers = Markers::new(
            marks.clone(),
            "t",
            MarkersConfig::default(),
            Arc::new(TestClock::new()),
            Arc::new(TokioSleeper),
        )
        .unwrap();
        Self {
            hot: Arc::new(FaultyBackend::new(hot_mem)),
            marks,
            markers,
            cold: Arc::new(MemoryBackend::new()),
        }
    }

    /// Puts `keys` into the cold tier, each with its own name as its bytes.
    async fn cold_holds(&self, keys: &[&str]) {
        for key in keys {
            let body = Bytes::from(key.as_bytes().to_vec());
            self.cold.put(key, body).await.unwrap();
        }
    }

    /// The run, with `apply` or without: its result as text and what it printed.
    async fn run(&self, apply: bool) -> (Result<(), String>, String) {
        self.run_in("hot-marks", apply).await
    }

    async fn run_in(&self, bucket: &str, apply: bool) -> (Result<(), String>, String) {
        let mut out = Vec::new();
        let hot: &dyn Backend = self.hot.as_ref();
        let ran = backfill(
            hot,
            self.cold.as_ref(),
            &self.markers,
            bucket,
            apply,
            &mut out,
        );
        let result = ran.await.map_err(|why| why.to_string());
        (result, String::from_utf8(out).unwrap())
    }

    /// The keys of the marks bucket.
    async fn marker_keys(&self) -> Vec<String> {
        let listed = self.marks.list("").await.unwrap();
        listed.into_iter().map(|object| object.key).collect()
    }
}

/// Asserts that a dry run counts the keys only cold holds (`a`, `c`) and those hot holds (`b`),
/// leaves the reserved keys of cold alone, and writes nothing: no stub and no marker.
#[tokio::test]
async fn a_dry_run_counts_the_keys_held_only_in_cold_and_writes_nothing() {
    let rig = Rig::new().await;
    rig.cold_holds(&["a", "b", "c", "_tiering/x"]).await;
    rig.hot.put("b", Bytes::from_static(b"b")).await.unwrap();

    let (result, out) = rig.run(false).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        out,
        "dry run: 2 keys held only in cold would be stubbed, 1 are in hot, 0 failed; nothing was \
         written; add --apply to write the stubs\n"
    );
    assert_eq!(
        rig.hot.head("a").await,
        Err(Error::NotFound("a".to_owned()))
    );
    assert_eq!(
        rig.hot.head("c").await,
        Err(Error::NotFound("c".to_owned()))
    );
    assert_eq!(rig.hot.calls(Op::Put), 1, "the put of b alone");
    assert!(rig.marker_keys().await.is_empty());
}

/// Asserts what a run writes: the key only cold holds gets its stub, which names the cold object's
/// tag and no token, and its lock is gone after; the key hot holds is left as it is; the key with
/// a marker is left with its marker; a reserved key is not looked at. A second run finds the stub
/// and writes nothing.
#[tokio::test]
async fn a_run_stubs_each_key_held_only_in_cold_and_leaves_the_rest() {
    let rig = Rig::new().await;
    rig.cold_holds(&["a", "b", "c", "_tiering/x"]).await;
    rig.hot.put("b", Bytes::from_static(b"hot")).await.unwrap();
    rig.markers.create("c", MarkBirth::Dirty).await.unwrap();
    let cold_tag = rig.cold.head("a").await.unwrap().tag;

    let (result, out) = rig.run(true).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        out,
        "1 stubbed, 1 already in hot, 1 left to their marker, 0 gone from cold, 0 failed\n"
    );
    let stub = rig.hot.head("a").await.unwrap();
    assert_eq!(stub.size, 0);
    assert_eq!(stub.stub, Some(Stub::of(&cold_tag, None)));
    assert_eq!(
        rig.hot.get("b", None).await.unwrap(),
        Bytes::from_static(b"hot")
    );
    assert_eq!(
        rig.hot.head("c").await,
        Err(Error::NotFound("c".to_owned()))
    );
    assert_eq!(rig.marker_keys().await.len(), 1, "the marker of c alone");
    assert!(rig.markers.read("a").await.unwrap().is_none());
    assert!(rig.markers.read("c").await.unwrap().is_some());

    let puts = rig.hot.calls(Op::Put);
    let (result, out) = rig.run(true).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        out,
        "0 stubbed, 2 already in hot, 1 left to their marker, 0 gone from cold, 0 failed\n"
    );
    assert_eq!(rig.hot.calls(Op::Put), puts);
}

/// Asserts that a run is refused, with nothing written, when the format object is missing or names
/// another marks bucket: stubs belong to the protocol on markers in the bucket the verb was given.
#[tokio::test]
async fn a_run_over_a_format_without_markers_in_its_bucket_is_refused_and_writes_nothing() {
    let rig = Rig::new().await;
    rig.cold_holds(&["a"]).await;
    let (result, out) = rig.run_in("other-marks", true).await;
    assert_eq!(
        result,
        Err(
            "the format object does not say `active-marks` with the marks bucket \
             \"other-marks\": stubs are written only where writes are made on markers; nothing \
             was written"
                .to_owned()
        )
    );
    assert_eq!(out, "");
    rig.hot.delete("_tiering/format").await.unwrap();
    let (result, _) = rig.run(true).await;
    assert!(result.is_err());
    assert_eq!(
        rig.hot.head("a").await,
        Err(Error::NotFound("a".to_owned()))
    );
    assert!(rig.marker_keys().await.is_empty());
}

/// Asserts that a key the cold tier no longer holds when it is looked at under the lock gets no
/// stub, and that its lock is let go.
#[tokio::test]
async fn a_key_gone_from_cold_under_the_lock_gets_no_stub() {
    let rig = Rig::new().await;
    let done = stub_one(rig.hot.as_ref(), rig.cold.as_ref(), &rig.markers, "a").await;
    assert_eq!(done, Ok(Backfilled::Vanished));
    assert_eq!(
        rig.hot.head("a").await,
        Err(Error::NotFound("a".to_owned()))
    );
    assert!(rig.marker_keys().await.is_empty());
}

/// Asserts that a hot object that landed between the first HEAD and the stub refuses the stub,
/// which is a key hot holds, and is left as it was.
#[tokio::test]
async fn a_hot_object_that_landed_before_the_stub_is_left() {
    let rig = Rig::new().await;
    rig.cold_holds(&["a"]).await;
    rig.hot.put("a", Bytes::from_static(b"new")).await.unwrap();
    let done = under_lock(rig.hot.as_ref(), rig.cold.as_ref(), "a").await;
    assert_eq!(done, Ok(Backfilled::Present));
    assert_eq!(
        rig.hot.get("a", None).await.unwrap(),
        Bytes::from_static(b"new")
    );
}

/// Asserts that a key whose stub the store refused is named with the error, the others go on, the
/// run ends in a failure that says so, and the lock of the key is let go (the refusal wrote
/// nothing). A failed HEAD of a dry run is counted the same way.
#[tokio::test]
async fn a_key_that_failed_is_named_and_fails_the_run() {
    let rig = Rig::new().await;
    rig.cold_holds(&["a", "b"]).await;
    rig.hot
        .fail_next_on(Op::Put, "a", Error::Unsupported("no stubs".to_owned()));
    let (result, out) = rig.run(true).await;
    assert_eq!(
        result,
        Err("1 keys failed (named above); the run can be made again".to_owned())
    );
    assert_eq!(
        out,
        "\"a\": not supported: no stubs\n1 stubbed, 0 already in hot, 0 left to their marker, 0 \
         gone from cold, 1 failed\n"
    );
    assert!(rig.marker_keys().await.is_empty());

    rig.hot
        .fail_next_on(Op::Head, "a", Error::Other("boom".to_owned()));
    let (result, out) = rig.run(false).await;
    assert!(result.is_err());
    assert_eq!(
        out,
        "\"a\": backend error: boom\ndry run: 0 keys held only in cold would be stubbed, 1 are \
         in hot, 1 failed; nothing was written; add --apply to write the stubs\n"
    );
}

/// Asserts that a stub write whose outcome is not known keeps the lock of the key (`LOCK(EVICT)`),
/// which the leader's reap ends, so that no delete can run before a stub that lands late.
#[tokio::test]
async fn a_stub_write_whose_outcome_is_not_known_keeps_the_lock() {
    let rig = Rig::new().await;
    rig.cold_holds(&["a"]).await;
    rig.hot
        .fail_next_on(Op::Put, "a", Error::Unavailable("timed out".to_owned()));
    let done = stub_one(rig.hot.as_ref(), rig.cold.as_ref(), &rig.markers, "a").await;
    assert_eq!(done, Err(Error::Unavailable("timed out".to_owned())));
    let marker = rig.markers.read("a").await.unwrap().unwrap().marker;
    assert_eq!(marker.st, MarkerState::Lock);
    assert_eq!(marker.why, Some(MarkerWhy::Evict));
}

/// Asserts the verb from its arguments: help is status 0; memory tiers with no format are refused
/// with status 1; a `dir` hot tier, which has no marks bucket, is refused; a profile given with no
/// source that reads one is refused; a flag that is not the verb's is status 2.
#[test]
fn the_verb_answers_by_its_arguments() {
    let call = |words: &[&str]| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&args(words), &mut out, &mut err);
        (format!("{code:?}"), String::from_utf8(err).unwrap())
    };
    let (code, _) = call(&["stub-backfill", "--help"]);
    assert_eq!(code, status(0));
    let (code, err) = call(&["stub-backfill", "--hot", "memory", "--cold", "memory"]);
    assert_eq!(code, status(1));
    assert_eq!(
        err,
        "tierstore stub-backfill: the format object does not say `active-marks` with the marks \
         bucket \"memory\": stubs are written only where writes are made on markers; nothing was \
         written\n"
    );
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-stub-backfill");
    let hot = format!("dir:{}", dir.path().display());
    let (code, err) = call(&["stub-backfill", "--hot", &hot, "--cold", "memory"]);
    assert_eq!(code, status(1));
    assert_eq!(
        err,
        "tierstore stub-backfill: a `dir:<path>` hot tier has no marks bucket in this release, \
         and no stubs\n"
    );
    let profile = [
        "stub-backfill",
        "--hot",
        "memory",
        "--cold",
        "memory",
        "--cold-credential-profile",
        "p",
    ];
    let (code, err) = call(&profile);
    assert_eq!(code, status(1));
    assert!(
        err.starts_with("tierstore stub-backfill: --cold-credential-profile: "),
        "{err}"
    );
    let (code, _) = call(&["stub-backfill", "--hot", "memory", "--bogus"]);
    assert_eq!(code, status(2));
}
