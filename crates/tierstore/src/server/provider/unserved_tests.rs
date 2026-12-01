//! A tree the read path cannot serve: a session that cannot be opened is `UNAVAILABLE` and the
//! source stays held, so that the next `Mount` opens it again (at the preparation, and at the first
//! `Mount` with `trees.prepare_prefetch = "none"`).

use tierstore_fetch_api::entry::{EntryError, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::PackId;
use tierstore_fetch_api::list::ListL2 as _;
use tierstore_list::TreeListL2;

use super::testing::{READ_ONLY, Rig, list_of, sidecar_of, source, unavailable};
use crate::server::local_cache::LocalCache;
use crate::server::local_cache::trees::{PreparePrefetch, TreesConfig};

/// The pack of the rig's tree as its L2 list names it, and its size.
fn rig_pack(rig: &Rig) -> (PackId, u64) {
    let v2 = list_of(&rig.bench.pack).encode_v2().expect("a list");
    let list = TreeListL2::open(sidecar_of(&rig.bench.pack, &v2)).expect("a sidecar");
    let record = list.pack_record(0).expect("a pack");
    let id = PackId {
        key: record.key,
        root: list.pack_root(0).expect("a root"),
    };
    (id, record.pack_size)
}

/// Opens in the read path's entry store an entry of the pack of the rig's tree with another size,
/// so that the session of that tree cannot hold its pack: the words the session's failure has.
fn block_the_pack(rig: &Rig) -> String {
    let (pack, size) = rig_pack(rig);
    let spec = EntrySpec {
        pack: pack.clone(),
        size: size + 1,
    };
    let _ = rig.served.store.open(&spec).expect("an entry");
    let mismatch = EntryError::SizeMismatch {
        pack,
        size,
        existing: size + 1,
    };
    format!("the tree could not be opened: pack 0: {mismatch}")
}

/// Takes the blocking entry of the pack of the rig's tree away.
fn unblock_the_pack(rig: &Rig) {
    let (pack, _) = rig_pack(rig);
    assert!(rig.served.store.remove(&pack).expect("removed"));
}

/// The lines of `tierstore_provider_unavailable_total` with a count, on the rig's `/metricz`.
fn counted(cache: &LocalCache) -> Vec<String> {
    cache
        .metrics()
        .lines()
        .filter(|line| line.starts_with("tierstore_provider_unavailable_total{"))
        .filter(|line| !line.ends_with(" 0"))
        .map(str::to_owned)
        .collect()
}

/// Asserts that a session that cannot be opened at the preparation (a pack of the tree is open in
/// the entry store with another size) leaves the source held and not placed: the `Mount` answers
/// `UNAVAILABLE` with the session's words, counted under `store_failed`, nothing of the tree is
/// left placed or known to the read path, and once the cause is gone the next `Mount` begins the
/// preparation again and answers the directory, the tree served from a session.
#[tokio::test]
async fn a_session_that_cannot_be_opened_is_unavailable_and_the_next_mount_retries() {
    let rig = Rig::new("prov-unserved-retry").await;
    let why = block_the_pack(&rig);
    rig.provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .expect("prepared");
    let first = rig.provider.mount(source("js.1", 0)).await.unwrap_err();
    assert_eq!(unavailable(first), why);
    let path = Rig::place_of("js.1", 0);
    assert!(rig.bench.store.locate_fs(&path).is_none());
    assert!(!rig.served.trees.holds(&path));
    assert_eq!(rig.served.trees.reserved(), 0);
    assert_eq!(
        counted(&rig.bench.rig.cache),
        ["tierstore_provider_unavailable_total{reason=\"store_failed\"} 1"]
    );

    unblock_the_pack(&rig);
    assert_eq!(
        rig.provider.mount(source("js.1", 0)).await,
        Ok(Rig::path_of("js.1", 0))
    );
    assert!(rig.bench.store.locate_fs(&path).is_some());
    assert!(rig.served.trees.at(&path).is_some());
    assert_eq!(
        counted(&rig.bench.rig.cache),
        ["tierstore_provider_unavailable_total{reason=\"store_failed\"} 1"]
    );
}

/// Asserts that with `trees.prepare_prefetch = "none"`, where the first `Mount` opens the session,
/// a session that cannot be opened is `UNAVAILABLE` with the session's words, counted under
/// `store_failed`, and the source stays held and placed, known to the read path: the next `Mount`,
/// once the cause is gone, opens the session and answers the directory.
#[tokio::test]
async fn with_none_a_session_that_cannot_be_opened_keeps_the_source_for_the_next_mount() {
    let config = TreesConfig {
        prepare_prefetch: PreparePrefetch::None,
        ..TreesConfig::default()
    };
    let rig = Rig::with("prov-unserved-lazy", config, |_| {}).await;
    let why = block_the_pack(&rig);
    rig.provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .expect("prepared");
    let first = rig.provider.mount(source("js.1", 0)).await.unwrap_err();
    assert_eq!(unavailable(first), why);
    let path = Rig::place_of("js.1", 0);
    assert!(rig.bench.store.locate_fs(&path).is_some());
    assert!(rig.served.trees.holds(&path));
    assert!(rig.served.trees.at(&path).is_none());
    assert_eq!(
        counted(&rig.bench.rig.cache),
        ["tierstore_provider_unavailable_total{reason=\"store_failed\"} 1"]
    );

    unblock_the_pack(&rig);
    assert_eq!(
        rig.provider.mount(source("js.1", 0)).await,
        Ok(Rig::path_of("js.1", 0))
    );
    assert!(rig.served.trees.at(&path).is_some());
}
