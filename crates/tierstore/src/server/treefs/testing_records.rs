//! Trees of TSTR folder records on the upstream of the core's rig (`testing.rs`), for the tests of
//! the lazy mount (`core/lazy.rs`): each record stored as the object `trees/<digest>`, each file's
//! bytes as a blob of the rig's [`Built`](super::testing::Built), `cas/l/<sha256>`.

use bytes::Bytes;

use super::testing::Rig;
use crate::{Backend as _, Mode, RecordChild, TreeDigest, TreeRecord, tree_record_key};

/// Stores `bytes` as the object `key` of the rig's upstream, in place of what it held, from a
/// thread of its own, so that a test that is itself async may store too.
pub(in crate::server) fn put(rig: &Rig, key: &str, bytes: &[u8]) {
    let (body, work, upstream) = (
        Bytes::copy_from_slice(bytes),
        rig.work.handle(),
        &rig.upstream,
    );
    let replaced = async {
        let _ = upstream.delete(key).await;
        upstream.put(key, body).await
    };
    std::thread::scope(|scope| scope.spawn(|| work.block_on(replaced)).join().unwrap()).unwrap();
}

/// The file `name` of `mode` whose bytes are `bytes`, stored as a blob.
pub(in crate::server) fn file(rig: &Rig, name: &str, mode: u16, bytes: &[u8]) -> RecordChild {
    let sha256 = TreeDigest::of(bytes);
    let mut built = rig.upstream.built.lock().unwrap();
    let _ = built.blobs.insert(sha256.to_string(), bytes.to_vec());
    RecordChild::File {
        name: name.to_owned(),
        mode: Mode::new(mode).unwrap(),
        size: bytes.len() as u64,
        sha256,
    }
}

/// The symbolic link `name` that says `target`.
pub(in crate::server) fn link(name: &str, target: &str) -> RecordChild {
    RecordChild::Symlink {
        name: name.to_owned(),
        target: target.to_owned(),
    }
}

/// The bytes of the record of a directory of `mode` that holds `children`, in any order.
pub(in crate::server) fn record(mode: u16, mut children: Vec<RecordChild>) -> Vec<u8> {
    children.sort_by(|a, b| a.name().cmp(b.name()));
    let record = TreeRecord::new(Mode::new(mode).unwrap(), children).unwrap();
    record.encode()
}

/// Stores the record of a directory of `mode` that holds `children`; its digest.
pub(in crate::server) fn folder(rig: &Rig, mode: u16, children: Vec<RecordChild>) -> TreeDigest {
    let bytes = record(mode, children);
    let digest = TreeDigest::of(&bytes);
    put(rig, &tree_record_key(&digest), &bytes);
    digest
}

/// The bytes of the file `a/b/c` of [`Sample`].
pub(in crate::server) const C: &[u8] = b"c's bytes";

/// The bytes of the file `one.txt` of [`Sample`].
pub(in crate::server) const ONE: &[u8] = b"one";

/// The tree of records most tests mount, and the digests of its records:
///
/// ```text
/// /            0750
///   a/         0700
///     b/       0755
///       c      0644  "c's bytes"
///       d/     0711  (empty)
///   e/         0755
///     f -> ../a
///   one.txt    0644  "one"
///   two.sh     0755  "two"
/// ```
pub(in crate::server) struct Sample {
    pub root: TreeDigest,
    pub a: TreeDigest,
    pub b: TreeDigest,
    pub d: TreeDigest,
    pub e: TreeDigest,
}

/// Stores the records and the blobs of [`Sample`].
pub(in crate::server) fn sample(rig: &Rig) -> Sample {
    let d = folder(rig, 0o711, Vec::new());
    let b = folder(
        rig,
        0o755,
        vec![
            file(rig, "c", 0o644, C),
            RecordChild::Dir {
                name: "d".to_owned(),
                digest: d,
            },
        ],
    );
    let a = folder(
        rig,
        0o700,
        vec![RecordChild::Dir {
            name: "b".to_owned(),
            digest: b,
        }],
    );
    let e = folder(rig, 0o755, vec![link("f", "../a")]);
    let root = folder(
        rig,
        0o750,
        vec![
            RecordChild::Dir {
                name: "a".to_owned(),
                digest: a,
            },
            RecordChild::Dir {
                name: "e".to_owned(),
                digest: e,
            },
            file(rig, "one.txt", 0o644, ONE),
            file(rig, "two.sh", 0o755, b"two"),
        ],
    );
    Sample { root, a, b, d, e }
}

/// The words the upstream keeps for the ask of the record `digest`.
pub(in crate::server) fn asked_for(digest: &TreeDigest) -> String {
    format!("record {digest}")
}
