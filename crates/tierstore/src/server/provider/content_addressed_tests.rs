//! A provider over a cache whose folder of the objects named by their hash is `objs/`: a tree
//! whose manifest is at `objs/l/<id>` (and its cell index at `objs/l2/<id>`) mounts, and a ref
//! under `cas/l/` is refused as not the key of a manifest in the folder.

use super::testing::{READ_ONLY, Rig, list_of, settings, sidecar_of, source};
use super::{Provider, ProviderError};
use crate::server::local_cache::pack_testing::Pack;
use crate::server::local_cache::testing::{Rig as CacheRig, until};
use crate::server::local_cache::trees::{TreeStore, TreesConfig};
use crate::{ContentAddressed, ContentHash, Op, TreeDigest};

/// Asserts that with the folder `objs/` a tree whose manifest is at `objs/l/<id>` and whose cell
/// index is at `objs/l2/<id>` is prepared, mounted where the provider places it and filled, read
/// from its cell index; and that the ref `cas/l/<id>` of the same bytes is refused by name, the
/// message naming the folder. Catches a provider that takes only `cas/l/` refs whatever the
/// folder, or reads the cell index from `cas/l2/`.
#[tokio::test]
async fn with_the_folder_objs_a_tree_under_objs_l_mounts() {
    let objs = ContentAddressed::new("objs/", ContentHash::Sha256).expect("a folder");
    let rig = CacheRig::with("prov-objs-mount", |config| {
        config.content_addressed = objs.clone();
        config.policies.push(("objs/".to_owned(), true));
    });
    let pack = Pack::put(&rig, "cas/pack/one", &[1000, 2000, 3000]).await;
    let v2 = list_of(&pack).encode_v2().expect("a list to encode");
    let id = TreeDigest::of(&v2);
    let key = format!("objs/l/{id}");
    let index = format!("objs/l2/{id}");
    rig.put(&key, &v2).await;
    rig.put(&index, &sidecar_of(&pack, &v2)).await;
    let store = TreeStore::open(rig.cache.clone(), TreesConfig::default()).expect("a store");
    let provider = Provider::with(store.clone(), rig.cache.clone(), settings());

    let refused = provider.prepare(source("js.0", 0), &format!("cas/l/{id}"), READ_ONLY);
    let why = "the ref is not the key of a tree list: objs/l/ and 64 lowercase hex digits";
    assert_eq!(refused, Err(ProviderError::Invalid(why.into())));

    provider
        .prepare(source("js.1", 0), &key, READ_ONLY)
        .expect("prepared");
    let path = provider.mount(source("js.1", 0)).await.expect("mounted");
    assert_eq!(path, Rig::path_of("js.1", 0));
    let located = store
        .locate_fs(&Rig::place_of("js.1", 0))
        .expect("the tree is placed");
    until("the tree is read", || {
        store
            .placement(&located.placement)
            .is_some_and(|placement| placement.ready)
    })
    .await;
    assert_eq!(rig.calls_on(Op::Get, &index), 1);
    assert_eq!(rig.calls_on(Op::Get, &format!("cas/l2/{id}")), 0);
}
