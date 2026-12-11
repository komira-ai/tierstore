//! What a preparation asks of the store, and when: the sidecar, and the list of a tree with none,
//! each read with one GET and no HEAD, and kept so that a preparation of the tree again asks for
//! nothing; and the reads of the tree's files made only once the source is placed, none for a tree
//! the store did not make, and a tree the store no longer has when they end not pinned; and the
//! class of each: the tree's reads `metadata`, its files' `prepare`.

use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};

use objstore_s3::s3::RequestClass;
use tokio::sync::watch;
use tracing::Level;
use tracing::subscriber::set_default;

use super::names::SourceId;
use super::prepare::{Job, run};
use super::sources::Stage;
use super::testing::{AGENT, NO_PLACEMENTS, Rig, list_of, member, sidecar_key_of};
use crate::Op;
use crate::server::build_info::stderr_log::LineLog;
use crate::server::local_cache::testing::{settled, until};
use crate::server::local_cache::trees::{PreparePrefetch, TreesConfig};

/// The preparation of the source `run`/0 with `key`, held by the provider as its own.
fn held(rig: &Rig, run: &str, key: &str) -> (Job, watch::Receiver<Stage>) {
    let id = SourceId {
        agent: AGENT.to_owned(),
        run: run.to_owned(),
        index: 0,
        attempt: 0,
    };
    rig.provider.hold(id, key)
}

/// Runs the preparation of the source `run`/0 with `key` to its end; the stage it left.
async fn prepared(rig: &Rig, run_id: &str, key: &str) -> Stage {
    let (job, seen) = held(rig, run_id, key);
    run(Arc::clone(&rig.provider.shared), job).await;
    seen.borrow().clone()
}

/// The HEADs and the GETs the store has had of `key`.
fn asked(rig: &Rig, key: &str) -> (u64, u64) {
    let calls = |op| rig.bench.rig.calls_on(op, key);
    (calls(Op::Head), calls(Op::Get))
}

/// The calls of any kind the store has had of the pack the rig's trees read their files from.
fn pack_calls(rig: &Rig) -> u64 {
    let (heads, gets) = asked(rig, &rig.bench.pack.key);
    heads + gets
}

/// A rig whose preparations read no file, so that the cache fills nothing but what they read of
/// the tree itself.
async fn lazy(name: &str) -> Rig {
    let config = TreesConfig {
        prepare_prefetch: PreparePrefetch::None,
        ..TreesConfig::default()
    };
    Rig::with(name, config, |_| {}).await
}

/// Asserts that a tree whose sidecar the cache does not hold is placed with one GET of the sidecar
/// and no HEAD of it before or after, and no read of its list; and that, once the cache has kept
/// the copy it made beside that GET, a preparation of the tree for another source asks the store
/// for nothing of it.
#[tokio::test]
async fn a_sidecar_not_in_the_cache_is_one_get_and_no_head_and_kept_for_the_next() {
    let rig = lazy("prov-reads-sidecar").await;
    let sidecar = sidecar_key_of(&rig.key);
    let (sidecar_before, list_before) = (asked(&rig, &sidecar), asked(&rig, &rig.key));
    assert_eq!(prepared(&rig, "js.1", &rig.key).await, Stage::Placed);
    let (heads, gets) = asked(&rig, &sidecar);
    assert_eq!((heads - sidecar_before.0, gets - sidecar_before.1), (0, 1));
    assert_eq!(asked(&rig, &rig.key), list_before);

    settled(&rig.bench.rig.cache).await;
    let after_first = (asked(&rig, &sidecar), asked(&rig, &rig.key));
    assert_eq!(prepared(&rig, "js.2", &rig.key).await, Stage::Placed);
    assert_eq!((asked(&rig, &sidecar), asked(&rig, &rig.key)), after_first);
}

/// Asserts that a tree with no sidecar asks for it with one GET and no HEAD (the store answers it
/// has none), reads its list with one GET and no HEAD, and is placed from the list.
#[tokio::test]
async fn a_tree_with_no_sidecar_is_one_get_of_each_and_no_head() {
    let rig = lazy("prov-reads-list").await;
    let mut list = list_of(&rig.bench.pack);
    list.entries.push(member(&rig.bench.pack, "more", 1, 0o644));
    let key = rig.put_bytes(&list.encode_v2().unwrap()).await;
    let sidecar = sidecar_key_of(&key);
    let (sidecar_before, list_before) = (asked(&rig, &sidecar), asked(&rig, &key));
    assert_eq!(prepared(&rig, "js.1", &key).await, Stage::Placed);
    let (heads, gets) = asked(&rig, &sidecar);
    assert_eq!((heads - sidecar_before.0, gets - sidecar_before.1), (0, 1));
    let (heads, gets) = asked(&rig, &key);
    assert_eq!((heads - list_before.0, gets - list_before.1), (0, 1));
    assert!(
        rig.bench
            .rig
            .cache
            .metrics()
            .contains("tierstore_l2_sidecar_fallback_total 1\n")
    );
}

/// Asserts that the first call to the store for a file of the tree comes once the source is
/// placed: the test holds the pack's reads at the store, waits until one is asked for, and finds
/// the source placed by then; once let go, every file is read.
#[tokio::test]
async fn the_reads_of_the_files_begin_once_the_source_is_placed() {
    let rig = Rig::new("prov-reads-after").await;
    let gate = rig.bench.rig.tamper.hold_key(&rig.bench.pack.key);
    let before = pack_calls(&rig);
    let (job, seen) = held(&rig, "js.1", &rig.key);
    let preparing = tokio::spawn(run(Arc::clone(&rig.provider.shared), job));
    until("a file of the tree is asked for", || {
        pack_calls(&rig) > before
    })
    .await;
    assert_eq!(*seen.borrow(), Stage::Placed);
    gate.add_permits(64);
    preparing.await.expect("the preparation ends");
    rig.filled().await;
}

/// Asserts the class of each request a preparation makes of the store: what the tree is placed
/// from (its sidecar, or the list of a tree with none) is `metadata`, the best class of the
/// store's queue, and the reads of the tree's files that follow are `prepare`, behind every read a
/// job waits for and ahead of the background's.
#[tokio::test]
async fn a_preparation_asks_for_its_tree_as_metadata_and_its_files_as_prepare() {
    let rig = Rig::new("prov-reads-classes").await;
    let classes = &rig.bench.rig.tamper.classes;
    let (sidecar, pack) = (sidecar_key_of(&rig.key), rig.bench.pack.key.clone());
    let before = (classes.count(&sidecar), classes.count(&pack));
    assert_eq!(prepared(&rig, "js.1", &rig.key).await, Stage::Placed);
    rig.filled().await;
    assert_eq!(classes.of(&sidecar, before.0), [RequestClass::Metadata]);
    assert_eq!(classes.of(&pack, before.1), [RequestClass::Prepare]);

    let lazy = lazy("prov-reads-classes-list").await;
    let mut list = list_of(&lazy.bench.pack);
    list.entries
        .push(member(&lazy.bench.pack, "more", 1, 0o644));
    let key = lazy.put_bytes(&list.encode_v2().unwrap()).await;
    let classes = &lazy.bench.rig.tamper.classes;
    let before = classes.count(&key);
    assert_eq!(prepared(&lazy, "js.1", &key).await, Stage::Placed);
    assert_eq!(classes.of(&key, before), [RequestClass::Metadata]);
}

/// The lines a test's log writes.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Lines {
    /// What was written so far.
    fn text(&self) -> String {
        let bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Asserts that a preparation whose tree the store no longer has once its files are read (its
/// placement released at the store while the reads wait at the upstream) ends all the same, says
/// that the packs of the tree were not pinned and why, and leaves no tree in the store.
#[tokio::test]
async fn a_tree_gone_from_the_store_when_its_reads_end_is_not_pinned_and_the_log_says_so() {
    let rig = Rig::new("prov-reads-unpinned").await;
    let lines = Lines::default();
    let _log = set_default(LineLog::new(lines.clone(), Level::WARN));
    let gate = rig.bench.rig.tamper.hold_key(&rig.bench.pack.key);
    let before = pack_calls(&rig);
    let (job, seen) = held(&rig, "js.1", &rig.key);
    let preparing = tokio::spawn(run(Arc::clone(&rig.provider.shared), job));
    until("a file of the tree is asked for", || {
        pack_calls(&rig) > before
    })
    .await;
    assert_eq!(*seen.borrow(), Stage::Placed);
    let store = &rig.bench.store;
    let located = store.locate_fs(&Rig::place_of("js.1", 0)).unwrap();
    store.release_now(&located.placement).unwrap();
    assert_eq!(store.sizes(), (0, 0), "the placement and its tree are gone");
    gate.add_permits(64);
    preparing.await.expect("the preparation ends");
    let warned = format!(
        "tierstore: mount provider: the packs of {} were not pinned: no such tree",
        located.tree
    );
    let text = lines.text();
    assert!(text.lines().any(|line| line == warned), "{text}");
    assert_eq!(store.sizes(), (0, 0));
}

/// Asserts that a tree the store does not make (no placement is free) asks the store for none of
/// its files and leaves no read queued.
#[tokio::test]
async fn a_tree_the_store_does_not_make_reads_none_of_its_files() {
    let config = TreesConfig {
        max_placements: 0,
        ..TreesConfig::default()
    };
    let rig = Rig::with("prov-reads-unmade", config, |_| {}).await;
    let before = pack_calls(&rig);
    let stage = prepared(&rig, "js.1", &rig.key).await;
    assert_eq!(stage, Stage::Unmade(NO_PLACEMENTS.to_owned()));
    assert_eq!(pack_calls(&rig), before);
    assert_eq!(rig.provider.shared.queued.bytes(), 0);
}
