//! Fixtures of the tests of the core's fills: an upstream object made of blobs, and the questions a
//! test asks of a cache after the fills.

use std::os::unix::fs::PermissionsExt as _;

use super::layout::{Origin, Sidecar, data_path, make_dirs, meta_path, name_of, object_dir};
use super::metrics::bump;
use super::testing::{Rig, digest};
use super::{LocalCache, locked};

/// `len` bytes that differ from the bytes of any other `seed`.
pub(in crate::server) fn distinct(seed: usize, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i * 7 + seed * 31 + 3) % 251) as u8)
        .collect()
}

/// An upstream object made of blobs, one after the other: what the core's fills read
/// from.
pub(in crate::server) struct Pack {
    pub(in crate::server) key: String,
    /// The digest, offset and size of each blob.
    pub(in crate::server) blobs: Vec<(String, u64, u64)>,
    bytes: Vec<u8>,
}

impl Pack {
    /// The pack at `key` of blobs of `sizes`.
    pub(in crate::server) fn new(key: &str, sizes: &[usize]) -> Self {
        let mut bytes = Vec::new();
        let mut blobs = Vec::new();
        for (seed, size) in sizes.iter().enumerate() {
            let blob = distinct(seed, *size);
            blobs.push((digest(&blob), bytes.len() as u64, *size as u64));
            bytes.extend_from_slice(&blob);
        }
        Self {
            key: key.to_owned(),
            blobs,
            bytes,
        }
    }

    /// The pack at `key` of blobs of `sizes`, put in the upstream of `rig`.
    pub(in crate::server) async fn put(rig: &Rig, key: &str, sizes: &[usize]) -> Self {
        let pack = Self::new(key, sizes);
        rig.put(key, &pack.bytes).await;
        pack
    }

    /// The bytes of the whole pack.
    pub(in crate::server) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The bytes of the blob `i`.
    pub(in crate::server) fn content(&self, i: usize) -> &[u8] {
        let (_, offset, size) = &self.blobs[i];
        &self.bytes[*offset as usize..(*offset + *size) as usize]
    }
}

/// The fills `cache` has made.
pub(in crate::server) fn fills(cache: &LocalCache) -> u64 {
    super::metrics::read(&cache.counters().fills)
}

/// Keeps the blob `i` of `pack` in the cache of `rig` as a span: its bytes in the data file named
/// by its digest (mode 0444), a sidecar of the key `cas/l/<sha256>` with the origin `span`, and an
/// entry in the index, as the one fill of a span the cache makes leaves them.
pub(in crate::server) fn keep_span(rig: &Rig, pack: &Pack, i: usize) {
    let (sha, _, size) = &pack.blobs[i];
    let root = &rig.config.path;
    let dir = object_dir(root, sha);
    make_dirs(root, &dir).unwrap();
    let data = data_path(root, sha);
    std::fs::write(&data, pack.content(i)).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o444)).unwrap();
    let sidecar = Sidecar {
        key: format!("cas/l/{sha}"),
        size: *size,
        sha256: sha.clone(),
        tag: sha.clone(),
        modified: 0,
        origin: Origin::Span,
    };
    std::fs::write(meta_path(root, sha), serde_json::to_vec(&sidecar).unwrap()).unwrap();
    let kept = (*size, sidecar.tag.clone(), 0);
    let checked = Some(rig.cache.inner.clock.now());
    locked(&rig.cache.inner.index).insert_from(
        &name_of(&sidecar.key).hex,
        kept,
        checked,
        Origin::Span,
    );
    bump(&rig.cache.inner.counters.fills);
}
