//! The requests of the core made in process: answered in the words of the cache, waiting for the
//! write role of the cache, the put of a staged file, the reports, and the core's calls with no
//! socket in the process.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::runtime::Handle;

use super::{InProcess, Missed};
use crate::server::local_cache::attaches::{Attach, Outcome};
use crate::server::local_cache::opens::requests::{RequestKind, Requests};
use crate::server::local_cache::opens::{Opens, Spans};
use crate::server::local_cache::testing::{Rig, until};
use crate::server::local_cache::tree_lists::{Totals, TreeLists};
use crate::server::local_cache::trees::testing::{Bench, flat_of, fs_at};
use crate::server::local_cache::trees::{FlatTree, TreeStore};
use crate::server::local_cache::{LocalCache, Mode, Tick};
use crate::server::treefs::fills::{AskError, PAUSE, Place, PlacedTree, Report};
use crate::{Backend as _, Op, TreeDigest};

#[path = "in_process_fill_tests.rs"]
mod fill_words;
#[path = "in_process_handover_tests.rs"]
mod handover;
#[path = "in_process_mount_tests.rs"]
mod mount;

/// A wait longer than any test: what the requests that must not time out are given.
const LONG: Duration = Duration::from_secs(30);

/// The mount the requests are made for.
const MOUNT: &str = "mount-1";

/// A placement id no placement has.
const NO_PLACEMENT: &str = "00000000000000000000000000000000";

/// The requests of a core to `cache` and `trees`, on the runtime of the test, each waiting at most
/// `fetch_timeout`, with no pause between the core's tries.
fn in_process(cache: &LocalCache, trees: Option<&TreeStore>, fetch_timeout: Duration) -> InProcess {
    InProcess::new(
        (cache.clone(), trees.cloned()),
        Handle::current(),
        fetch_timeout,
        Arc::new(|_| {}),
    )
}

/// [`in_process`] waiting [`LONG`], shared with the threads that make the requests.
fn shared(cache: &LocalCache, trees: Option<&TreeStore>) -> Arc<InProcess> {
    Arc::new(in_process(cache, trees, LONG))
}

/// Runs `work` on a thread that is not the runtime's, as the core is called, and gives its answer.
async fn off_runtime<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sent, got) = tokio::sync::oneshot::channel();
    let _thread = std::thread::spawn(move || {
        let _ = sent.send(work());
    });
    got.await.expect("the work ends")
}

/// Makes `request` of `over` on a thread that is not the runtime's.
async fn ask<T: Send + 'static>(
    over: &Arc<InProcess>,
    request: impl FnOnce(&InProcess) -> T + Send + 'static,
) -> T {
    let over = Arc::clone(over);
    off_runtime(move || request(&over)).await
}

/// What a request answered, each kind of answer as text of its `Debug`.
type Answered = Vec<String>;

/// Every request of the core about the placements and the puts, with words the cache takes and
/// words it refuses, for the placement `id` at `jobs/1f3a/root`, whose flattened tree is `flat`.
fn ask_everything(over: &InProcess, (id, flat): (&str, &FlatTree)) -> Answered {
    let other = "0".repeat(64);
    let stage = Path::new("/nowhere/staged");
    vec![
        format!("{:?}", over.place(MOUNT, "jobs/1f3a/root")),
        format!("{:?}", over.place(MOUNT, "jobs")),
        format!("{:?}", over.place(MOUNT, "nowhere")),
        format!("{:?}", over.mounted()),
        format!(
            "{:?}",
            over.image(id)
                .map(|placed| placed == PlacedTree::Flat(flat.clone()))
        ),
        format!("{:?}", over.image(NO_PLACEMENT)),
        format!("{:?}", over.image("not-an-id")),
        format!("{:?}", over.places_live(MOUNT, &[id.to_owned()])),
        format!("{:?}", over.places_live(MOUNT, &["bad".to_owned()])),
        format!(
            "{:?}",
            over.put(("_journal/x", other.as_str(), 1), stage, LONG)
        ),
        format!(
            "{:?}",
            over.put(("cas/b/k", other.as_str(), 1), Path::new("rel"), LONG)
        ),
        format!("{:?}", over.put(("cas/b/k", "xyz", 1), stage, LONG)),
        format!(
            "{:?}",
            over.put(("cas/b/k", other.as_str(), 1), stage, LONG)
        ),
    ]
}

/// Asserts the exact answer of every request of the core made in process over a cache and a tree
/// store, including the words of what it refuses: the three answers of a `place`, the paths of the
/// placements, the tree of a placement and of one that is gone, a placement id that is not one, the
/// holds kept, a placement id that is not one, and the puts of a reserved key, of a path that is
/// not absolute, of a digest that is not one and of a staged file that is not there.
#[tokio::test(flavor = "multi_thread")]
async fn every_request_is_answered_in_the_words_of_the_cache() {
    let bench = Bench::new("tfs-in-same").await;
    let created = bench
        .store
        .create(bench.request(vec![fs_at("jobs/1f3a/root")]))
        .expect("a placement");
    let over = in_process(&bench.rig.cache, Some(&bench.store), LONG);
    let id = created.placement.to_string();
    let flat = flat_of(&bench.store, &created.placement).unwrap();
    let called = off_runtime(move || ask_everything(&over, (&id, &flat))).await;
    let want = [
        format!("Ok(Tree({:?}))", created.placement.to_string()),
        "Ok(Dir)".to_owned(),
        "Ok(Nothing)".to_owned(),
        r#"Ok(["jobs/1f3a/root"])"#.to_owned(),
        "Ok(true)".to_owned(),
        r#"Err("none")"#.to_owned(),
        r#"Err("refused not a placement id")"#.to_owned(),
        r#"Ok("ok 0")"#.to_owned(),
        r#"Ok("refused not a placement id")"#.to_owned(),
        r#"Ok("refused reserved key")"#.to_owned(),
        r#"Ok("refused not an absolute path")"#.to_owned(),
        r#"Ok("refused not a sha256 digest")"#.to_owned(),
        r#"Ok("{\"ok\":false,\"error\":\"stage\"}")"#.to_owned(),
    ];
    assert_eq!(called, want);
}

/// Asserts that a node with no tree store is answered in process with no placement at any path, no
/// paths, `none` for the tree of a placement, and no hold ended.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_with_no_tree_store_is_answered_none_in_process() {
    let rig = Rig::new("tfs-in-nostore");
    let over = in_process(&rig.cache, None, LONG);
    let called = off_runtime(move || {
        over.unplace(MOUNT, NO_PLACEMENT);
        vec![
            format!("{:?}", over.place(MOUNT, "jobs/1f3a/root")),
            format!("{:?}", over.mounted()),
            format!("{:?}", over.image(NO_PLACEMENT)),
            format!("{:?}", over.places_live(MOUNT, &[NO_PLACEMENT.to_owned()])),
            format!("{:?}", over.lists().is_none()),
        ]
    })
    .await;
    assert_eq!(
        called,
        [
            "Ok(Nothing)",
            "Ok([])",
            r#"Err("none")"#,
            r#"Ok("ok 0")"#,
            "true",
        ]
    );
}

/// Asserts that a request asked while the cache is read-only (another process holds the lock of its
/// directory) waits for the write role and then is answered: it has not ended while the lock was
/// held, and once the cache takes the lock the paths of the placements are answered, with the
/// request no longer watching the mode.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_waits_for_the_write_role_then_is_answered() {
    let bench = Bench::new("tfs-in-wait").await;
    let _ = bench
        .store
        .create(bench.request(vec![fs_at("jobs/1f3a/root")]))
        .expect("a placement");
    let holder = bench.rig.locked();
    let waiting = bench.rig.locked();
    assert_eq!(waiting.mode(), Mode::ReadOnly);
    let over = in_process(&waiting, Some(&bench.store), LONG);
    let watchers = waiting.mode_watchers();
    let paths = tokio::spawn(off_runtime(move || over.mounted()));
    until("the request watches the mode of the cache", || {
        waiting.mode_watchers() > watchers
    })
    .await;
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert!(!paths.is_finished());
    drop(holder);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    assert_eq!(paths.await.unwrap(), Ok(vec!["jobs/1f3a/root".to_owned()]));
    assert_eq!(waiting.mode_watchers(), watchers);
}

/// Asserts that a request watches the mode of the cache only while it waits for the write role:
/// its work, run once the cache is read-write, sees no more watchers than there were before the
/// request, so once a caller has its answer the request is no longer counted as a watcher; and
/// that a request that got no write role in its wait is no watcher once it is answered either. Catches a request whose task keeps its
/// receiver of the mode until after it sends the answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_stops_watching_the_mode_when_its_wait_ends() {
    let rig = Rig::new("tfs-in-unwatched");
    assert_eq!(rig.cache.mode(), Mode::ReadWrite);
    let watchers = rig.cache.mode_watchers();
    let over = in_process(&rig.cache, None, LONG);
    let cache = rig.cache.clone();
    let seen = off_runtime(move || over.call(LONG, async move { cache.mode_watchers() })).await;
    assert_eq!(seen, Ok(watchers));
    assert_eq!(rig.cache.mode_watchers(), watchers);
    let _holder = rig.locked();
    let waiting = rig.locked();
    assert_eq!(waiting.mode(), Mode::ReadOnly);
    let watchers = waiting.mode_watchers();
    let over = in_process(&waiting, None, Duration::ZERO);
    assert_eq!(
        off_runtime(move || over.writer()).await,
        Err(Missed::ReadOnly)
    );
    assert_eq!(waiting.mode_watchers(), watchers);
}

/// Asserts that every request that waits for the write role fails once `fetch_timeout` has passed
/// with the cache still read-only, each in the words of its kind (the read-only error for the
/// holds kept and the put, its words for the others), that a hold is not ended then, and that none
/// of the puts asked starts once the cache takes the lock. The clock is paused and moves when
/// every task waits.
#[tokio::test(start_paused = true)]
async fn a_request_still_read_only_after_fetch_timeout_fails_and_starts_nothing() {
    let bench = Bench::new("tfs-in-readonly").await;
    let created = bench
        .store
        .create(bench.request(vec![fs_at("jobs/1f3a/root")]))
        .expect("a placement");
    let id = created.placement.to_string();
    assert!(bench.store.attach(&created.placement, MOUNT).is_ok());
    let holder = bench.rig.locked();
    let waiting = bench.rig.locked();
    let over = in_process(&waiting, Some(&bench.store), LONG);
    let sha256 = bench.pack.blobs[0].0.clone();
    let staged = bench.rig.dir.path().join("staged");
    std::fs::write(&staged, b"x").unwrap();
    let (hold, kept) = (id.clone(), vec![id.clone()]);
    let words = off_runtime(move || {
        over.unplace(MOUNT, &hold);
        vec![
            format!("{:?}", over.places_live(MOUNT, &kept)),
            format!("{:?}", over.place(MOUNT, "jobs")),
            format!("{:?}", over.mounted()),
            format!("{:?}", over.image(&hold)),
            format!(
                "{:?}",
                over.put(("cas/b/k", sha256.as_str(), 1), &staged, LONG)
            ),
        ]
    })
    .await;
    let failed = format!("{:?}", Err::<(), _>(AskError::ReadOnly));
    let said = format!("{:?}", Err::<(), _>(AskError::ReadOnly.to_string()));
    assert_eq!(
        words,
        [failed.clone(), said.clone(), said.clone(), said, failed,]
    );
    let info = bench
        .store
        .placement(&created.placement)
        .expect("a placement");
    assert_eq!(info.attachments, 1);
    drop(holder);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert_eq!(bench.rig.calls(Op::Put), 0);
}

/// Asserts that a put made in process opens the staged file once and streams it to the upstream
/// as a create-only object named by its SHA-256, answered as the cache answers a put: the
/// first makes the object (one put of the upstream, of the file's bytes), the same put again finds
/// the same bytes and leaves the object as it was, and the staged file is left as it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_put_reads_the_staged_file_once_and_stores_it() {
    let rig = Rig::writing("tfs-in-put");
    let staged = rig.dir.path().join("pack.part");
    std::fs::write(&staged, b"pack bytes").unwrap();
    let over = in_process(&rig.cache, None, LONG);
    let sha256 = TreeDigest::of(b"pack bytes").to_string();
    let path = staged.clone();
    let over = Arc::new(over);
    let put = move || {
        let over = Arc::clone(&over);
        let (sha256, path) = (sha256.clone(), path.clone());
        off_runtime(move || over.put(("cas/b/1/n/pack", sha256.as_str(), 10), &path, LONG))
    };
    let made = put().await;
    assert_eq!(made, Ok(r#"{"ok":true,"created":true}"#.to_owned()));
    assert_eq!(rig.calls(Op::Put), 1);
    let stored = rig.tamper.get("cas/b/1/n/pack", None).await.unwrap();
    assert_eq!(stored, "pack bytes");
    let again = put().await;
    assert_eq!(again, Ok(r#"{"ok":true,"created":false}"#.to_owned()));
    let stored = rig.tamper.get("cas/b/1/n/pack", None).await.unwrap();
    assert_eq!(stored, "pack bytes");
    assert_eq!(std::fs::read(&staged).unwrap(), b"pack bytes");
}

/// The lines of the families the reports of a mount count, in the `/metricz` text of `cache`.
fn reported(cache: &LocalCache) -> Vec<String> {
    cache
        .metrics()
        .lines()
        .filter(|line| line.contains("tierstore_fs_") || line.contains("request_to_start"))
        .map(str::to_owned)
        .collect()
}

/// Asserts that each report made in process is in the cache's metrics when the call returns,
/// with no thread or queue between: the metrics after `started`, `attached`, `opens`, `treelists`
/// and `requests` are those of a cache told the same by its own calls, and
/// differ from a cache told nothing.
#[tokio::test]
async fn the_reports_reach_the_cache_without_a_queue() {
    const RUN: &str = "mount-provider/6167656e74/6a732e31";
    let (told, direct) = (Rig::new("tfs-in-told"), Rig::new("tfs-in-direct"));
    let before = reported(&told.cache);
    for rig in [&told, &direct] {
        rig.clock.set(10_000);
        rig.cache.run_requested(RUN);
        rig.clock.advance(180);
    }
    let attach = Attach {
        outcome: Outcome::Ok,
        ms: 3,
    };
    let mut spans = [Spans::default(); 4];
    spans[1].ms = 30;
    spans[1].buckets[5] = 1;
    let opens = Opens {
        mount: MOUNT.to_owned(),
        process: 4242,
        waiting: 2,
        spans,
    };
    let lists = TreeLists {
        mount: MOUNT.to_owned(),
        process: 4242,
        mapped: 2,
        bytes: 8192,
        cap: 1 << 29,
        totals: Totals {
            cap: 1,
            idle: 2,
            over_cap: 3,
        },
    };
    let mut asked = [Spans::default(); 8];
    asked[RequestKind::Readdir.index()].ms = 12;
    asked[RequestKind::Readdir.index()].buckets[4] = 1;
    let requests = Requests {
        mount: MOUNT.to_owned(),
        process: 4242,
        spans: asked,
    };
    let over = in_process(&told.cache, None, LONG);
    let started = format!("{RUN}/0");
    over.report(Report::Started(started.clone()));
    over.report(Report::Attached(attach));
    over.report(Report::Opens(Box::new(opens.clone())));
    over.report(Report::TreeLists(lists.clone()));
    over.report(Report::Requests(Box::new(requests.clone())));
    let after = reported(&told.cache);
    let _ = direct.cache.run_started(&started);
    direct.cache.tree_attached(attach);
    direct.cache.opens_reported(opens);
    direct.cache.tree_lists_reported(lists);
    direct.cache.requests_reported(requests);
    assert_eq!(after, reported(&direct.cache));
    assert_ne!(after, before);
    assert_eq!(told.cache.run_started(&started), None);
}

/// Asserts that the requests of a runtime that is gone get no answer: the paths of the placements
/// fail as a request with no answer in time, and the holds kept with that error.
#[test]
fn a_request_on_a_runtime_that_is_gone_gets_no_answer() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let handle = runtime.handle().clone();
    let entered = runtime.enter();
    let rig = Rig::new("tfs-in-gone");
    drop(entered);
    drop(runtime);
    let over = InProcess::new((rig.cache.clone(), None), handle, LONG, Arc::new(|_| {}));
    assert_eq!(over.mounted(), Err(AskError::TimedOut.to_string()));
    assert_eq!(over.places_live(MOUNT, &[]), Err(AskError::TimedOut));
}

/// Asserts that the core's rest is the pause it was given: a rest is one [`PAUSE`].
#[test]
fn a_rest_is_one_pause_of_the_pauses_given() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let entered = runtime.enter();
    let rig = Rig::new("tfs-in-rests");
    let paused = Arc::new(Mutex::new(Vec::new()));
    let taken = Arc::clone(&paused);
    let pause = Arc::new(move |pause: Duration| taken.lock().unwrap().push(pause));
    let over = InProcess::new(
        (rig.cache.clone(), None),
        runtime.handle().clone(),
        Duration::from_secs(7),
        pause,
    );
    over.rest();
    over.rest();
    assert_eq!(*paused.lock().unwrap(), [PAUSE, PAUSE]);
    drop(entered);
}

/// Asserts that a lookup of a placed location holds the placement for the mount, and an `unplace`
/// gives the hold back.
#[tokio::test(flavor = "multi_thread")]
async fn a_place_holds_the_placement_and_an_unplace_gives_it_back() {
    let bench = Bench::new("tfs-in-hold").await;
    let created = bench
        .store
        .create(bench.request(vec![fs_at("jobs/1f3a/root")]))
        .expect("a placement");
    let over = Arc::new(in_process(&bench.rig.cache, Some(&bench.store), LONG));
    let asked = Arc::clone(&over);
    let placed = off_runtime(move || asked.place(MOUNT, "jobs/1f3a/root")).await;
    assert_eq!(placed, Ok(Place::Tree(created.placement.to_string())));
    let held = || {
        bench
            .store
            .placement(&created.placement)
            .expect("a placement")
            .attachments
    };
    assert_eq!(held(), 1);
    let id = created.placement.to_string();
    off_runtime(move || over.unplace(MOUNT, &id)).await;
    assert_eq!(held(), 0);
}

/// The files under `dir` that are Unix sockets or are called `fill.sock`.
fn sockets_under(dir: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::FileTypeExt as _;
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(at) = pending.pop() {
        for entry in std::fs::read_dir(&at).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_socket() || entry.file_name() == "fill.sock" {
                found.push(entry.path());
            }
        }
    }
    found
}

/// Asserts that a core over the node's cache reaches it with no socket anywhere in the process: an
/// attach asks the upstream for the tree's root; a put of a staged file answers `created` and the
/// object is at the upstream; a report reaches the cache's metrics; and no file called `fill.sock`
/// and no Unix socket is under the rig's directories, the runtime directory of the core included.
#[test]
fn the_core_reaches_the_cache_with_no_socket_in_the_process() {
    use crate::server::treefs::testing::{Rig as CoreRig, sample as sample_tree};

    const RUN: &str = "mount-provider/61/6a73";
    let rig = CoreRig::new("tfs-in-nosock", sample_tree());
    let root = rig.upstream.built.lock().unwrap().root.clone();

    // A fill of the root manifest, by an attach.
    let _ = rig.attach(&root);
    let asked = rig.upstream.asked("fill");
    assert!(asked.contains(&format!("fill {root}")), "{asked:?}");

    // A put of a staged file.
    // The rig's cache is read-only to puts (`write_through` is off), so the put goes through a
    // cache of the node's kind that takes writes, over the same upstream.
    let staged = rig.dir.path().join("pack.part");
    std::fs::write(&staged, b"pack bytes").unwrap();
    let digest = TreeDigest::of(b"pack bytes").to_string();
    let writing = {
        use crate::TestClock;
        use crate::server::local_cache::CacheConfig;
        use crate::server::local_cache::testing::{FakeDisk, never_expires};
        let path = rig.dir.path().join("cache-writing");
        std::fs::create_dir_all(&path).unwrap();
        let mut config = CacheConfig::new(path, 1 << 30, vec![("cas/".to_owned(), true)]);
        never_expires(&mut config);
        config.write_through = true;
        let handle = rig.work.handle();
        let _entered = handle.enter();
        let upstream: Arc<dyn crate::Backend> = rig.upstream.clone();
        let cache = LocalCache::open(
            config,
            upstream,
            Arc::new(FakeDisk::new()),
            Arc::new(TestClock::new()),
        )
        .unwrap();
        InProcess::new((cache, None), handle.clone(), LONG, Arc::new(|_| {}))
    };
    let put = writing.put(("cas/b/1/n/pack", digest.as_str(), 10), &staged, LONG);
    assert_eq!(put, Ok(r#"{"ok":true,"created":true}"#.to_owned()));
    let objects = rig.work.handle().block_on(rig.upstream.put_objects());
    let stored = objects.iter().find(|(key, _)| key == "cas/b/1/n/pack");
    assert_eq!(
        stored.map(|(_, bytes)| &bytes[..]),
        Some(&b"pack bytes"[..])
    );

    // A report.
    rig.node.run_requested(RUN);
    rig.asks().report(Report::Started(format!("{RUN}/0")));
    let text = rig.node.metrics();
    assert!(
        text.contains("tierstore_request_to_start_seconds_count 1\n"),
        "{text}"
    );

    // No socket anywhere.
    assert_eq!(sockets_under(rig.dir.path()), Vec::<PathBuf>::new());
    assert!(!rig.runtime.join("fill.sock").exists());
}

/// Asserts the words of the requests that got no answer.
#[test]
fn the_words_of_a_request_with_no_answer_are_named() {
    assert_eq!(
        AskError::Unavailable.to_string(),
        "the cache is not answering this mount while its successor takes over"
    );
    assert_eq!(
        AskError::TimedOut.to_string(),
        "the cache gave no answer in time"
    );
    assert_eq!(
        AskError::ReadOnly.to_string(),
        "the cache is read-only: another process holds the lock of its directory"
    );
}
