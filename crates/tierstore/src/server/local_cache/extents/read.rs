//! What a cache with entries by extents answers: the start-up read of the directory and the
//! window of an ordinary read that an entry serves.

use std::path::{Path, PathBuf};

use crate::ByteRange;

use super::super::index::Index;
use super::super::layout::{Name, Whole};
use super::super::metrics::{Counters, add};
use super::super::stream::window;
use super::super::{CacheConfig, Inner, locked};
use super::files;
use super::table::Object;

/// The entries by extents that the directory `extents-v1` holds, read back; the files that are
/// not part of a usable entry (or of an object `found` whole in `obj/`) are removed and counted in
/// `discarded_at_start`. `writable` is whether this cache holds the lock: a cache that does not
/// reads none, since the holder owns the directory.
pub(in crate::server::local_cache) fn scan(
    config: &CacheConfig,
    counters: &Counters,
    found: &[Whole],
    writable: bool,
) -> Vec<files::Found> {
    if !writable {
        return Vec::new();
    }
    let whole = found.iter().map(|object| object.hex.as_str()).collect();
    let scanned = files::scan(&config.path, &whole);
    add(&counters.discarded_at_start, scanned.discarded);
    scanned.found
}

/// The index of the objects the scan of `obj/` found and the entries `scan` found, in one order of
/// use by the times of their files. An entry of a name `distrusted` says is removed: an object a
/// delete or put through this cache, while it was read-only, said is gone (see `Inner::promote`).
pub(in crate::server::local_cache) fn build_index(
    root: &Path,
    found: Vec<Whole>,
    partials: Vec<files::Found>,
    distrusted: &dyn Fn(&str) -> bool,
) -> Index {
    let (gone, partials): (Vec<_>, Vec<_>) = partials.into_iter().partition(|f| distrusted(&f.hex));
    for entry in gone {
        files::remove(root, &entry.hex);
    }
    if partials.is_empty() {
        return Index::of_found(found);
    }
    let mut order: Vec<(u64, String, Option<Whole>, Option<files::Found>)> = Vec::new();
    order.extend(
        found
            .into_iter()
            .map(|f| (f.used, f.hex.clone(), Some(f), None)),
    );
    order.extend(
        partials
            .into_iter()
            .map(|f| (f.used, f.hex.clone(), None, Some(f))),
    );
    order.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let mut index = Index::default();
    for (_, hex, whole, partial) in order {
        if let Some(found) = whole {
            index.insert_found(found);
        }
        if let Some(found) = partial {
            let sidecar = found.sidecar;
            let (key, size) = (sidecar.key, sidecar.size);
            let (tag, modified) = (sidecar.tag, sidecar.modified);
            let object = Object {
                key,
                size,
                tag,
                modified,
            };
            index.extent_found(&hex, object, found.map);
        }
    }
    index
}

impl Inner {
    /// The size of the object, the window `range` asks of it and the serial of the entry, if an
    /// entry by extents holds the whole window and an ordinary read of `key` may be served from
    /// it, counted as used: a read of a range only, and only where no check of old hits against
    /// the upstream is set for the key (an entry has no age to check).
    pub(in crate::server::local_cache) fn extent_window(
        &self,
        key: &str,
        name: &Name,
        range: Option<ByteRange>,
    ) -> Option<(u64, (u64, u64), u64)> {
        let range = range?;
        if self.config.revalidate_after_of(key, name).is_some() {
            return None;
        }
        let mut index = locked(&self.index);
        let entry = index.partials.get(&name.hex)?;
        let (size, serial) = (entry.object.size, entry.serial);
        let (offset, len) = window(Some(range), size).ok()?;
        if !entry.map.covers(offset, offset + len) {
            return None;
        }
        let _ = index.extent_used(&name.hex, self.clock.now());
        Some((size, (offset, len), serial))
    }

    /// The path of the data file of the entry `hex`.
    pub(in crate::server::local_cache) fn extent_path(&self, hex: &str) -> PathBuf {
        files::data_of(&self.config.path, hex)
    }

    /// Touches the file of the entry `hex` to `at`, for the order of use a restart reads back.
    pub(in crate::server::local_cache) fn touch_extent(&self, hex: &str, at: u64) {
        let _ = self.disk.touch(&self.extent_path(hex), at);
    }
}
