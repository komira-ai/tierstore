//! A tree the read path cannot serve: a session that cannot be opened is `UNAVAILABLE` and the
//! source stays held, so that the next `Mount` opens it again (at the preparation, and at the first
//! `Mount` with `trees.prepare_prefetch = "none"`); a list the read path cannot map is read again;
//! and a provider over a cache with no read path answers every `Prepare` and `Mount`
//! `UNAVAILABLE` with the reason `no read path`.

use tierstore_evict::ReserveError;
use tierstore_fetch_api::entry::{EntryError, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::PackId;
use tierstore_fetch_api::list::ListL2 as _;
use tierstore_list::TreeListL2;

use super::serving::Unserved;
use super::sources::{NO_READ_PATH, Stage};
use super::testing::{AGENT, READ_ONLY, Rig, list_of, settings, sidecar_of, source, unavailable};
use super::{Provider, ProviderError};
use crate::server::local_cache::LocalCache;
use crate::server::local_cache::served::ServeError;
use crate::server::local_cache::trees::testing::Bench;
use crate::server::local_cache::trees::{PreparePrefetch, TreesConfig};
use crate::{TreeDigest, tree_list_key};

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

/// Asserts how a failure to open a session is answered: every failure of the read path (the
/// admission refusing the bytes, a pack that cannot be held, a tree it does not know) is a session
/// not made now, whose words are the failure's, and ends a preparation `Unmade`; and, where the
/// session maps the list as an image (Linux), a list that cannot be mapped is a list to read again,
/// which ends a preparation `Failed`, so that the next `Mount` reads the sidecar again.
#[test]
fn a_failure_to_open_a_session_is_unmade_and_a_list_not_mapped_is_read_again() {
    let refused = ServeError::Refused(ReserveError::Oversize {
        estimate: 7,
        budget: 5,
    });
    let said = "the cache cannot hold the tree: 7 bytes needed exceed the cache budget of 5 bytes";
    assert_eq!(Unserved::of(&refused), Unserved::Unmade(said.to_owned()));
    let opened = ServeError::Open("pack 2: lost".to_owned());
    let said = "the tree could not be opened: pack 2: lost";
    assert_eq!(Unserved::of(&opened), Unserved::Unmade(said.to_owned()));
    let digest = TreeDigest::of(b"a tree");
    let unknown = ServeError::Unknown(digest);
    let said = format!("the tree {digest} has no L2 list here");
    assert_eq!(Unserved::of(&unknown), Unserved::Unmade(said.clone()));
    assert_eq!(Unserved::Unmade(said.clone()).stage(), Stage::Unmade(said));
    #[cfg(target_os = "linux")]
    {
        let image = ServeError::Image("not a tree image".to_owned());
        let said = "the image of the tree: not a tree image";
        assert_eq!(Unserved::of(&image), Unserved::Unread(said.to_owned()));
        assert_eq!(Unserved::of(&image).stage(), Stage::Failed(said.to_owned()));
    }
}

/// Asserts that a provider over a cache with no read path (the node's file has no `[cache]`)
/// answers `Prepare` and `Mount` `UNAVAILABLE` with the words `no read path`, counted once each
/// under `no_read_path`, prepares nothing and places nothing; that a request wrong in itself is
/// still `INVALID_ARGUMENT`; and that `Release` and `Sweep` still answer, so that an agent's
/// clean-up is not held.
#[tokio::test]
async fn a_node_with_no_read_path_answers_prepare_and_mount_unavailable() {
    let bench = Bench::new("prov-no-read-path").await;
    let provider = Provider::with(bench.store.clone(), bench.rig.cache.clone(), settings());
    let key = tree_list_key(b"a tree");
    assert_eq!(NO_READ_PATH, "no read path");
    let prepared = provider.prepare(source("js.1", 0), &key, READ_ONLY);
    assert_eq!(unavailable(prepared.unwrap_err()), "no read path");
    let mounted = provider.mount(source("js.1", 0)).await;
    assert_eq!(unavailable(mounted.unwrap_err()), "no read path");
    let twice = ["tierstore_provider_unavailable_total{reason=\"no_read_path\"} 2"];
    assert_eq!(counted(&bench.rig.cache), twice);
    assert!(bench.store.mount_paths().is_empty());
    assert_eq!(
        provider.prepare(source("js.1", 0), "cas/l/short", READ_ONLY),
        Err(ProviderError::Invalid(
            "the ref is not the key of a tree list: cas/l/ and 64 lowercase hex digits".into()
        ))
    );
    assert_eq!(
        provider.mount(None).await,
        Err(ProviderError::Invalid("no source".into()))
    );
    assert_eq!(provider.release(source("js.1", 0)), Ok(()));
    assert_eq!(provider.sweep(AGENT, &[], &[]), Ok(0));
    assert_eq!(counted(&bench.rig.cache), twice);
}
