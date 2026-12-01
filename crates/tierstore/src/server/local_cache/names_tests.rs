//! The sidecar's origin and the entries an earlier release kept for the file system: an object's
//! sidecar leaves the origin out, a sidecar of origin `span` still reads, and this release does
//! not keep the entries of origin `span` or of the earlier release's fill keys: a cache that may
//! write deletes them at start, one that may not leaves them and does not index them.

use std::os::unix::fs::PermissionsExt as _;

use super::layout::{Origin, Sidecar, data_path, meta_path, name_of, object_dir};
use super::pack_testing::Pack;
use super::testing::{Rig, digest, pattern};
use super::{Mode, Tick};
use crate::{Backend as _, Error, Op};

/// Writes an entry as an earlier release kept a blob cut out of a pack: the data file named by the
/// digest and a sidecar of `cas/l/<sha256>` of origin `span`. Gives the text of the sidecar.
fn write_span(rig: &Rig, sha: &str, bytes: &[u8]) -> String {
    let root = &rig.config.path;
    std::fs::create_dir_all(object_dir(root, sha)).unwrap();
    std::fs::write(data_path(root, sha), bytes).unwrap();
    std::fs::set_permissions(data_path(root, sha), std::fs::Permissions::from_mode(0o444)).unwrap();
    let sidecar = serde_json::json!({
        "key": format!("cas/l/{sha}"),
        "size": bytes.len(),
        "sha256": sha,
        "tag": sha,
        "modified": 0,
        "origin": "span",
    });
    std::fs::write(meta_path(root, sha), sidecar.to_string()).unwrap();
    sidecar.to_string()
}

/// Writes an entry as the earlier release kept it before it named the blobs by their digests: the
/// data file under the hash of the key `_tiering/fill/<sha256>`, and a sidecar of that key with no
/// `origin`. Gives the name.
fn write_old_fill(rig: &Rig, sha: &str, bytes: &[u8]) -> String {
    let old = name_of(&format!("_tiering/fill/{sha}")).hex;
    let root = &rig.config.path;
    std::fs::create_dir_all(object_dir(root, &old)).unwrap();
    std::fs::write(data_path(root, &old), bytes).unwrap();
    std::fs::set_permissions(
        data_path(root, &old),
        std::fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    let sidecar = serde_json::json!({
        "key": format!("_tiering/fill/{sha}"),
        "size": bytes.len(),
        "sha256": sha,
        "tag": sha,
        "modified": 0,
    });
    std::fs::write(meta_path(root, &old), sidecar.to_string()).unwrap();
    old
}

/// Whether the data file and the sidecar of the name `hex` are in the directory of the rig.
fn files_of(rig: &Rig, hex: &str) -> (bool, bool) {
    let root = &rig.config.path;
    (data_path(root, hex).exists(), meta_path(root, hex).exists())
}

/// Asserts that the sidecar of an object this release keeps leaves the origin out, so that it is
/// the sidecar of the previous release byte for byte (that release, run again on this directory,
/// reads it as it reads any `cas/l` object), and that a sidecar of origin `span`, which an earlier
/// release wrote, still reads as one.
#[tokio::test]
async fn an_object_sidecar_has_no_origin_and_a_span_sidecar_still_reads() {
    let rig = Rig::new("tnames-origin");
    let body = pattern(500);
    let sha = digest(&body);
    let key = format!("cas/l/{sha}");
    rig.put(&key, &body).await;
    assert_eq!(rig.get(&key).await.unwrap(), body);
    let object = std::fs::read_to_string(meta_path(&rig.config.path, &sha)).unwrap();
    assert!(!object.contains("origin"), "{object}");
    let sidecar: Sidecar = serde_json::from_str(&object).unwrap();
    assert_eq!(sidecar.origin, Origin::Object);

    let pack = Pack::new("packs/origin", &[300, 400]);
    let text = write_span(&rig, &pack.blobs[0].0, pack.content(0));
    assert!(text.contains(r#""origin":"span""#), "{text}");
    let span: Sidecar = serde_json::from_str(&text).unwrap();
    assert_eq!(span.origin, Origin::Span);
    assert_eq!(span.key, format!("cas/l/{}", pack.blobs[0].0));
}

/// Asserts that a cache that may write deletes, at start, the entries an earlier release kept for
/// the file system, whole as they are: a blob of origin `span` and an entry under the key
/// `_tiering/fill/<sha256>`, each with its data file and its sidecar (four files, counted as
/// discarded at start); that the entries of objects stay, indexed and served as they were; and that
/// a read of the `span` entry's name goes to the upstream, which has no such object, instead of
/// being answered from the entry.
#[tokio::test]
async fn entries_of_an_earlier_release_are_deleted_at_start_and_objects_stay() {
    let rig = Rig::new("tnames-retired");
    let object = pattern(500);
    let okey = format!("cas/l/{}", digest(&object));
    rig.put(&okey, &object).await;
    assert_eq!(rig.get(&okey).await.unwrap(), object);
    let pack = Pack::new("packs/old", &[600, 800]);
    let (span, fill) = (pack.blobs[0].0.clone(), pack.blobs[1].0.clone());
    write_span(&rig, &span, pack.content(0));
    let old = write_old_fill(&rig, &fill, pack.content(1));
    assert_eq!(files_of(&rig, &span), (true, true));
    assert_eq!(files_of(&rig, &old), (true, true));

    let cache = rig.reopen();
    assert_eq!(cache.held(), (500, 1));
    assert_eq!(files_of(&rig, &span), (false, false));
    assert_eq!(files_of(&rig, &old), (false, false));
    assert_eq!(cache.counters().discarded_at_start(), 4);
    assert_eq!(std::fs::read(rig.file(&okey)).unwrap(), object);

    let gets = rig.calls(Op::Get);
    let named = format!("cas/l/{span}");
    assert_eq!(
        cache.get(&named, None).await,
        Err(Error::NotFound(named.clone()))
    );
    assert_eq!(
        cache.head(&named).await.map(|meta| meta.size),
        Err(Error::NotFound(named))
    );
    assert_eq!(rig.calls(Op::Get), gets);
    assert_eq!(cache.held(), (500, 1));
}

/// Asserts that a cache that may not write (another process holds the lock of the directory)
/// neither indexes nor deletes the entries an earlier release kept for the file system, and that
/// the take of the write role, once the holder is gone, deletes them: the directory that holds
/// them is not noted by the read-only open, so the take reads it again.
#[tokio::test]
async fn a_read_only_cache_leaves_the_entries_of_an_earlier_release_and_the_take_deletes_them() {
    let rig = Rig::new("tnames-retired-read-only");
    let holder = rig.locked();
    let pack = Pack::new("packs/old", &[600, 800]);
    let (span, fill) = (pack.blobs[0].0.clone(), pack.blobs[1].0.clone());
    write_span(&rig, &span, pack.content(0));
    let old = write_old_fill(&rig, &fill, pack.content(1));

    let waiting = rig.locked();
    assert_eq!(waiting.mode(), Mode::ReadOnly);
    assert_eq!(waiting.held(), (0, 0));
    assert_eq!(files_of(&rig, &span), (true, true));
    assert_eq!(files_of(&rig, &old), (true, true));
    assert_eq!(waiting.counters().discarded_at_start(), 0);

    drop(holder);
    assert_eq!(waiting.tick().unwrap(), Tick::Took);
    assert_eq!(waiting.held(), (0, 0));
    assert_eq!(files_of(&rig, &span), (false, false));
    assert_eq!(files_of(&rig, &old), (false, false));
    assert_eq!(waiting.counters().discarded_at_start(), 4);
}
