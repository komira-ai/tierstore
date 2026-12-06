//! The flights of the fills of ranges, the holds of entries, the writes of an entry's sidecar,
//! and the move of an entry that is whole into `obj/`.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read as _;
use std::os::unix::fs::{FileExt as _, PermissionsExt as _};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::{BoxFuture, Shared};
use sha2::{Digest, Sha256};
use tokio::sync::OwnedSemaphorePermit;

use crate::Meta;

use super::super::fill::{Published, publish};
use super::super::layout::{Name, Origin, Sidecar};
use super::super::metrics::bump;
use super::super::{Inner, locked};
use super::counts::ExtentCounters;
use super::error::RangeError;
use super::files::{self, ExtentSidecar};
use super::table::Object;

/// A fill of a range that is running, shared by the requests for it.
pub(super) type Flight = Shared<BoxFuture<'static, Result<(), RangeError>>>;

/// The pack, the first byte, the end and the digest of a flight.
pub(super) type FlightKey = (String, u64, u64, String);

/// The most flights that run at once, over all packs. A flight is a task that waits for a permit of
/// `fill_socket_concurrency` (16 by default) and then reads, so the flights past those that read
/// are parked requests: the farm's few thousand store requests a minute, each a fill of a second
/// or two, are a hundred flights at most, and while the upstream stalls each waits up to
/// `fill_socket_wait` (60 s), so 80 new ranges a second park about 4,800. A flight holds about
/// 1.5 KiB and the parts of a fill of parts, up to a couple of thousand of about 130 bytes, so
/// 8,192 flights are 12 MiB of single-range flights and 2 GiB at the worst of a pack's groups of
/// parts.
pub(super) const FLIGHTS_MAX: usize = 8192;

/// The flights, the counters and the lock of the writes of sidecars.
#[derive(Debug)]
pub(in crate::server::local_cache) struct ExtentState {
    pub(super) flights: Mutex<HashMap<FlightKey, Flight>>,
    /// The most flights the table holds: a request that would start another is refused.
    pub(super) flights_max: AtomicUsize,
    pub counters: ExtentCounters,
    /// The writes and deletes of keys through the cache so far (`forget`): a range read that
    /// saw one start while it was answered keeps nothing (`front`).
    pub(in crate::server::local_cache) forgets: AtomicU64,
    /// Held while a sidecar is written, so that the last to write has the latest ranges.
    writing: Mutex<()>,
}

impl Default for ExtentState {
    fn default() -> Self {
        Self {
            flights: Mutex::new(HashMap::new()),
            flights_max: AtomicUsize::new(FLIGHTS_MAX),
            counters: ExtentCounters::default(),
            forgets: AtomicU64::new(0),
            writing: Mutex::new(()),
        }
    }
}

impl ExtentState {
    /// The flights in the table now.
    pub(in crate::server::local_cache) fn flights_running(&self) -> u64 {
        locked(&self.flights).len() as u64
    }

    /// Whether a fill of a range is running.
    pub(in crate::server::local_cache) fn filling(&self) -> bool {
        !locked(&self.flights).is_empty()
    }

    /// Puts a flight of a range in the table, or takes it out: a fill of a range that is running,
    /// for a test of what waits for the writes of the cache.
    #[cfg(test)]
    pub(in crate::server::local_cache) fn set_test_flight(&self, on: bool) {
        use futures::FutureExt as _;

        let key = ("pack".to_owned(), 0, 1, "digest".to_owned());
        let mut flights = locked(&self.flights);
        if on {
            let flight = futures::future::ready(Ok(())).boxed().shared();
            let _ = flights.insert(key, flight);
        } else {
            let _ = flights.remove(&key);
        }
    }
}

/// A flight's place in the table, taken out when it is dropped (the fill ended, panicked or was
/// cancelled).
pub(super) struct Place {
    pub(super) inner: Arc<Inner>,
    pub(super) key: FlightKey,
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = locked(&self.inner.extents.flights).remove(&self.key);
    }
}

/// A fill's hold of an entry: the entry is not evicted while one is held, and an entry that has
/// no range when the last hold ends is removed.
pub(super) struct Holding {
    pub(super) inner: Arc<Inner>,
    pub(super) hex: String,
    pub(super) serial: u64,
}

impl Drop for Holding {
    fn drop(&mut self) {
        let mut index = locked(&self.inner.index);
        if index.extent_release(&self.hex, self.serial) {
            let _ = index.extent_drop(&self.hex);
            files::remove(&self.inner.config.path, &self.hex);
        }
    }
}

impl Inner {
    /// Writes the sidecar of the entry as the index has it now, by a rename, after the data.
    pub(super) async fn extent_save(
        self: &Arc<Self>,
        hex: &str,
        generation: u64,
    ) -> Result<(), RangeError> {
        let (inner, hex) = (Arc::clone(self), hex.to_owned());
        blocking(move || -> std::io::Result<()> {
            let _writing = locked(&inner.extents.writing);
            let sidecar = {
                let index = locked(&inner.index);
                index.partials.get(&hex).map(|entry| ExtentSidecar {
                    key: entry.object.key.clone(),
                    size: entry.object.size,
                    tag: entry.object.tag.clone(),
                    modified: entry.object.modified,
                    extents: entry.map.pairs(),
                })
            };
            // An entry that is gone has no sidecar to write; neither has a cache that lost the lock.
            let Some(sidecar) = sidecar.filter(|_| inner.owns(generation)) else {
                return Ok(());
            };
            let root = &inner.config.path;
            let (new, meta) = (files::meta_new_of(root, &hex), files::meta_of(root, &hex));
            std::fs::write(&new, serde_json::to_vec(&sidecar)?)?;
            std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o644))?;
            std::fs::rename(&new, &meta)
        })
        .await
    }

    /// Moves the entry, which is filled whole, into `obj/` as the object of its key, with no
    /// HEAD (each of its ranges was checked by identity as it was fetched, see `front`): checked
    /// against the hash a key named by its content has, hashed, hard-linked under the name
    /// `digest-v1` gives it, and taken out of `extents-v1/`. An entry that cannot be moved now stays where it is, whole, and
    /// serves its ranges.
    pub(super) async fn move_whole(
        self: &Arc<Self>,
        name: &Name,
        (object, serial): (&Object, u64),
        generation: u64,
    ) {
        let hex = &name.hex;
        let from = files::data_of(&self.config.path, hex);
        let hashing = crate::blocking::work({
            let from = from.clone();
            move || hash_file(&from)
        });
        let Ok(Ok(digest)) = hashing.await else {
            return;
        };
        if name
            .content
            .as_ref()
            .is_some_and(|content| *content != digest)
        {
            self.drop_partial(hex);
            return;
        }
        let sidecar = Sidecar {
            key: object.key.clone(),
            size: object.size,
            sha256: digest,
            tag: object.tag.clone(),
            modified: object.modified,
            origin: Origin::Object,
        };
        let published = self.publish_whole(hex, &from, &sidecar, generation).await;
        let kept = (object.size, object.tag.clone(), object.modified);
        #[cfg(test)]
        self.run_before_insert();
        let mut index = locked(&self.index);
        // Taken out, or replaced, while the file was hashed: what was linked is not the entry's.
        let same = index
            .partials
            .get(hex)
            .is_some_and(|entry| entry.serial == serial);
        match published {
            Ok(Published::New) if same => {
                index.insert(hex, kept, Some(self.clock.now()));
                let _ = index.extent_take(hex);
                files::remove(&self.config.path, hex);
                bump(&self.extents.counters.promotions);
            }
            Ok(Published::New) => self.remove_linked(hex),
            Ok(Published::Existed) if same => {
                let _ = index.extent_take(hex);
                files::remove(&self.config.path, hex);
            }
            Ok(Published::Existed | Published::Lost) | Err(_) => {}
        }
    }

    /// Links the file of the entry into `obj/` with its sidecar, on a thread of the blocking pool
    /// (the work lane).
    async fn publish_whole(
        self: &Arc<Self>,
        hex: &str,
        from: &std::path::Path,
        sidecar: &Sidecar,
        generation: u64,
    ) -> std::io::Result<Published> {
        let (inner, hex, from) = (Arc::clone(self), hex.to_owned(), from.to_owned());
        let text = serde_json::to_vec(sidecar)?;
        let publishing = crate::blocking::work(move || {
            // The mode of an object of `obj/`, set on the file before it has a second name.
            std::fs::set_permissions(&from, std::fs::Permissions::from_mode(0o444))?;
            let root = &inner.config.path;
            let temporary = files::meta_new_of(root, &hex);
            let owns = || inner.owns(generation);
            publish(&*inner.disk, root, &hex, (&from, &temporary), &text, &owns)
        });
        publishing.await.map_err(std::io::Error::other)?
    }

    /// Takes the entry out, with its pins, and removes its files: it is gone from the cache.
    pub(in crate::server::local_cache) fn drop_partial(&self, hex: &str) {
        let mut index = locked(&self.index);
        if index.extent_drop(hex).is_some() {
            files::remove(&self.config.path, hex);
        }
    }

    /// [`drop_partial`](Self::drop_partial), if the entry `hex` is still the one of `serial`: an
    /// entry made after that one was dropped (a fill of the same name) is not taken for it.
    pub(in crate::server::local_cache) fn drop_partial_of(&self, hex: &str, serial: u64) {
        let mut index = locked(&self.index);
        if index
            .partials
            .get(hex)
            .is_none_or(|entry| entry.serial != serial)
        {
            return;
        }
        let _ = index.extent_drop(hex);
        files::remove(&self.config.path, hex);
    }

    /// Takes the entry out and removes its files, leaving its pins to the whole object that
    /// replaced it.
    pub(in crate::server::local_cache) fn retire_partial(&self, hex: &str) {
        let mut index = locked(&self.index);
        if index.extent_take(hex).is_some() {
            files::remove(&self.config.path, hex);
        }
    }

    /// A permit of the pool of `fill_socket_concurrency`, waited for up to `fill_socket_wait`;
    /// none if no permit came free in time.
    pub(super) async fn socket_permit(&self) -> Option<OwnedSemaphorePermit> {
        let waiting = Arc::clone(&self.range_permits).acquire_owned();
        let waited = tokio::time::timeout(self.config.fill_socket_wait, waiting).await;
        waited.ok().and_then(Result::ok)
    }

    /// Removes the entry for the eviction pass unless a tree pins it or a fill writes to it;
    /// says whether it did.
    pub(in crate::server::local_cache) fn evict_partial(&self, hex: &str) -> bool {
        let mut index = locked(&self.index);
        let gone = index.extent_evict(hex).is_some();
        if gone {
            files::remove(&self.config.path, hex);
            let _ = self
                .extents
                .counters
                .evictions
                .fetch_add(1, Ordering::Relaxed);
        }
        gone
    }
}

/// Runs `job` on a thread of the blocking pool, once it holds a slot of the work lane; a job that
/// panicked is `aborted`.
pub(super) async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T, RangeError> {
    let done = crate::blocking::work(job).await;
    done.map_or(Err(RangeError::Aborted), |ended| Ok(ended?))
}

/// The HEAD answer an entry's object stands for.
pub(super) fn meta_of(object: &Object) -> Meta {
    Meta {
        size: object.size,
        tag: object.tag.clone(),
        modified: object.modified,
        write_token: None,
    }
}

/// Writes the parts of `chunk`, which is the bytes from `at` of the object, that lie in the
/// `gaps` (the parts of the range that no verified extent holds): a byte that a verified extent
/// holds is never written over.
pub(super) fn write_gaps(
    file: &File,
    gaps: &[(u64, u64)],
    at: u64,
    chunk: &[u8],
) -> std::io::Result<()> {
    let end = at + chunk.len() as u64;
    for (start, stop) in gaps {
        let (from, to) = ((*start).max(at), (*stop).min(end));
        if from < to {
            let piece = &chunk[usize::try_from(from - at).unwrap_or(0)..];
            let len = usize::try_from(to - from).unwrap_or(0);
            file.write_all_at(&piece[..len], from)?;
        }
    }
    Ok(())
}

/// The SHA-256 of the file at `path`, as lower-case hex, read once.
fn hash_file(path: &std::path::Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(hex::encode(hasher.finalize()));
        }
        hasher.update(&buffer[..read]);
    }
}
