//! A cache whose folder of the objects named by their hash is `objs/`: only `objs/l/<hex>` is
//! named by its bytes (checked against the name on a fill, kept under the name, not looked at
//! again after its fill), and `cas/l/<hex>` is an ordinary object like any other key.

use bytes::Bytes;

use super::layout::data_path;
use super::metrics::{FailedFill, read};
use super::testing::{Rig, digest, pattern, until};
use crate::{Backend as _, ContentAddressed, ContentHash, Op};

/// The folder `objs/`.
fn objs() -> ContentAddressed {
    ContentAddressed::new("objs/", ContentHash::Sha256).expect("a folder")
}

/// A cache of the folder `objs/` that keeps the keys under `cas/` and under `objs/`.
fn objs_rig(name: &str) -> Rig {
    Rig::with(name, |config| {
        config.content_addressed = objs();
        config.policies.push(("objs/".to_owned(), true));
    })
}

/// Asserts that under the folder `objs/` a key `cas/l/<hex>` whose bytes hash to another name is
/// filled, kept and served (no check of its bytes against its name), under the SHA-256 of its
/// name as any key is, and is looked at before the fill and again after it, as a key that can
/// change is. Catches a cache that goes on naming every `cas/l/<hex>` by its bytes whatever the
/// folder.
#[tokio::test]
async fn under_the_folder_objs_a_cas_l_key_is_an_ordinary_object() {
    let rig = objs_rig("tscache-objs-plain");
    let named = digest(b"what the name says");
    let key = format!("cas/l/{named}");
    let bytes = pattern(50);
    rig.put(&key, &bytes).await;
    assert_eq!(rig.get(&key).await.unwrap(), Bytes::from(bytes.clone()));
    until("the object is kept", || rig.cache.held() == (50, 1)).await;
    let counters = rig.cache.counters();
    assert_eq!(counters.failures(FailedFill::HashMismatch), 0);
    assert_eq!(read(&counters.fills), 1);
    let root = &rig.config.path;
    assert!(data_path(root, &digest(key.as_bytes())).exists());
    assert!(!data_path(root, &named).exists());
    assert_eq!(rig.calls_on(Op::Head, &key), 2);
    assert_eq!(rig.calls_on(Op::Get, &key), 1);
}

/// Asserts that under the folder `objs/` a key `objs/l/<hex>` is named by its bytes: bytes that
/// hash to another name are refused and counted, and bytes that hash to the name are kept under
/// the name itself and looked at once, before the fill.
#[tokio::test]
async fn under_the_folder_objs_an_objs_l_key_is_checked_against_its_name() {
    let rig = objs_rig("tscache-objs-named");
    let wrong = format!("objs/l/{}", digest(b"what the name says"));
    rig.put(&wrong, &pattern(50)).await;
    let error = rig.get(&wrong).await.unwrap_err();
    assert!(error.is_unavailable(), "{error}");
    let counters = rig.cache.counters();
    assert_eq!(counters.failures(FailedFill::HashMismatch), 1);
    assert_eq!(rig.cache.held(), (0, 0));

    let bytes = pattern(70);
    let named = digest(&bytes);
    let right = format!("objs/l/{named}");
    rig.put(&right, &bytes).await;
    assert_eq!(rig.get(&right).await.unwrap(), Bytes::from(bytes.clone()));
    until("the object is kept", || rig.cache.held() == (70, 1)).await;
    let root = &rig.config.path;
    assert!(data_path(root, &named).exists());
    assert!(!data_path(root, &digest(right.as_bytes())).exists());
    assert_eq!(rig.calls_on(Op::Head, &right), 1);
}

/// Asserts that under the folder `objs/` a key `cas/l/<hex>` written over while it is filled is
/// not kept, and its reader, given no byte yet, is served the bytes the upstream has now: the look
/// after the fill finds the new version, as for any key that can change. Catches a cache that
/// takes such a key as unchangeable and keeps the first bytes without looking again.
#[tokio::test]
async fn under_the_folder_objs_a_cas_l_key_written_over_during_its_fill_is_not_kept() {
    let rig = objs_rig("tscache-objs-changed");
    let first = pattern(100);
    let key = format!("cas/l/{}", digest(&first));
    rig.put(&key, &first).await;
    let gate = rig.tamper.hold();
    let cache = rig.cache.clone();
    let asked = key.clone();
    let reader = tokio::spawn(async move { cache.get(&asked, None).await });
    while read(&rig.cache.counters().staging_files) < 1 {
        tokio::task::yield_now().await;
    }
    let old = rig.tamper.head(&key).await.unwrap().tag;
    let new = Bytes::from(vec![7u8; 100]);
    let put = rig.tamper.put_if_match(&key, new.clone(), &old).await;
    assert!(put.is_ok());
    gate.add_permits(64);
    assert_eq!(reader.await.unwrap().unwrap(), new);
    assert_eq!(rig.cache.counters().failures(FailedFill::Changed), 1);
    assert_eq!(rig.cache.held(), (0, 0));
}
