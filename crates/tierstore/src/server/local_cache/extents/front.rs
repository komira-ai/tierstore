//! The partial entries of the S3 front's range reads (`docs/design/hot-tier-at-store-speed.md`,
//! section 8): an entry by extents whose ranges are checked by the object's identity, its size and
//! its tag, where a pack's are checked by a SHA-256 the caller gives.
//!
//! - **The tee of a range.** A ranged read of a kept key that misses (module `tee`) sends its
//!   range alone upstream and gives it on as it arrives, as before; its bytes are also queued for
//!   a task that writes them into the entry of the object the answer names. The range is recorded
//!   as held once the body has ended where its answer said, the queue was never full and every
//!   byte was written: from then on it is served from the entry, even where it covers a cell in
//!   part. An entry of another size or tag than the answer is dropped first, and its data file
//!   is made, of the object's size, as the entry is; a range whose entry is dropped or replaced
//!   while it is written is not recorded, nor one whose key was written or deleted through the
//!   cache after its GET was sent (the answer may be of the version that is gone).
//! - **The fill of the cells.** Once a range is recorded, a task fetches the bytes of the
//!   entry's region that are not held: all of an object of at most `whole_fill_limit`, else the
//!   cells of [`CELL`] bytes, aligned to the object, that the range touches and the
//!   [`FILL_AHEAD_CELLS`] after them. Each gap is read by ranged GETs of at most `fill_chunk`
//!   bytes, of its missing bytes alone, so no byte the entry holds is fetched again, and no HEAD
//!   is sent. The meta of each GET's own answer must have the entry's size and tag (the bytes
//!   and the meta of one answer are of one object, see `Backend::open_read`): an answer of
//!   another object drops the entry, so it never holds two versions. The fill is a flight in the
//!   table of the fills of ranges, so it never writes the bytes another fill writes, takes a
//!   permit of `fill_socket_concurrency`, and room for its bytes; a fill that finds one of its
//!   region running is not started.
//! - **Whole.** An entry whose every byte is held is moved into `obj/` as the whole object,
//!   hashed once on the way, with no HEAD: each of its ranges was checked by identity when it was
//!   fetched.
//! - **Hits.** A ranged read whose first byte the entry holds is served from it with the meta the
//!   entry records, and counted a hit: all of it from the entry if it holds the whole range, else
//!   the held part first and then the rest by one GET of the upstream, whose answer must be of
//!   the entry's object (else the body ends with an error and the entry is dropped), teed into the
//!   entry as a miss is. A read whose first byte is not held is a miss.

use std::fs::File;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _, TryStreamExt as _, stream};
use tokio::sync::{mpsc, oneshot};

use crate::{ByteRange, Error, Meta, Opened, ReadBody, Span, Window};

use super::super::fill::tagged;
use super::super::layout::Name;
use super::super::loaded::Checked;
use super::super::metrics::{add, bump};
use super::super::stream::read_within;
use super::super::{Inner, locked};
use super::error::RangeError;
use super::files::{self, data_of};
use super::fill::{Holding, Place, blocking, meta_of, write_gaps};
use super::table::Object;

/// The cell of the fills of a partial entry, as the fetch engine's (`CELL_SHIFT = 20`).
pub(in crate::server::local_cache) const CELL: u64 = 1 << 20;

/// The cells a fill of an object over `whole_fill_limit` reads after the last one its range
/// touches (section 8's `fill_ahead_cells`, an estimate).
pub(in crate::server::local_cache) const FILL_AHEAD_CELLS: u64 = 4;

/// What the digest of a flight of the fills of ranges says for a fill by identity: no fill of a
/// pack's range has it (theirs are SHA-256s, or `parts:` and one).
const BY_IDENTITY: &str = "identity";

/// A piece of the body of a range read, or its clean end.
enum Piece {
    Bytes(Bytes),
    End,
}

/// The copy of a range read into the partial entry of its object, and the way to the task that
/// writes it. Dropped before [`complete`](Self::complete), the task records nothing.
pub(in crate::server::local_cache) struct RangeTee {
    pieces: mpsc::UnboundedSender<Piece>,
    queued: Arc<AtomicU64>,
    limit: u64,
}

impl RangeTee {
    /// Queues a piece without waiting; false if the queue holds `fill_chunk` bytes already (the
    /// disk fell behind) or the task has ended: the copy is then dropped, and the reader goes on.
    pub(in crate::server::local_cache) fn send(&self, piece: Bytes) -> bool {
        let size = piece.len() as u64;
        let before = self.queued.fetch_add(size, Ordering::SeqCst);
        if (before != 0) & (before + size > self.limit) {
            return false;
        }
        self.pieces.send(Piece::Bytes(piece)).is_ok()
    }

    /// The body ended where its answer said: the task records the range once it is written.
    pub(in crate::server::local_cache) fn complete(self) {
        let _ = self.pieces.send(Piece::End);
    }
}

/// What a fill of cells is of.
struct Region {
    name: Name,
    object: Object,
    serial: u64,
    /// The cache's generation when the range was teed: nothing is written once it has lost the
    /// lock since.
    generation: u64,
    start: u64,
    end: u64,
}

impl Inner {
    /// The count of writes and deletes of keys through the cache so far.
    pub(in crate::server::local_cache) fn forgets(&self) -> u64 {
        self.extents.forgets.load(Ordering::SeqCst)
    }

    /// Starts the copy of the range `range` of `key`, whose answer said `meta`, into the partial
    /// entry of the object; none if the object has no tag, is whole in `obj/`, or has an entry of
    /// another version that a fill writes to, if the key was written or deleted through the cache
    /// since [`forgets`](Self::forgets) was `seen`, or if there is no room for the range.
    pub(in crate::server::local_cache) fn begin_range(
        self: &Arc<Self>,
        key: &str,
        name: &Name,
        (meta, seen): (&Meta, u64),
        range: ByteRange,
    ) -> Option<RangeTee> {
        tagged(key, meta).ok()?;
        let object = Object {
            key: key.to_owned(),
            size: meta.size,
            tag: meta.tag.clone(),
            modified: meta.modified,
        };
        let (start, end) = (range.offset(), range.offset() + range.size());
        let generation = self.generation();
        let (serial, gaps) = {
            let mut index = locked(&self.index);
            // Checked under the lock: a write counts before it drops the entry, which it does
            // under the lock, so an entry made here before it counts is dropped by it. A cache
            // that lost its lock makes no entry.
            if (self.forgets() != seen) | !self.owns(generation) {
                return None;
            }
            let other = (index.partials.get(&name.hex))
                .filter(|held| !meta_of(&held.object).same_content(meta))
                .map(|held| held.filling > 0);
            // An entry of another version that a fill still writes to is left to it; one nobody
            // writes to goes, with its files, before the new one is made.
            match other {
                Some(true) => return None,
                Some(false) => {
                    let _ = index.extent_drop(&name.hex);
                    files::remove(&self.config.path, &name.hex);
                }
                None => {}
            }
            // The data file of a new entry is made with it, under the lock, so that a fill of an
            // entry dropped before never makes or sizes the file of the one after it. A file that
            // could not be made is found missing by the task, which then keeps nothing.
            let fresh = index.partials.get(&name.hex).is_none();
            let serial = index.extent_hold(&name.hex, &object)?;
            if fresh {
                let _ = make_data(&self.config.path, &name.hex, meta.size);
            }
            let gaps = (index.partials.get(&name.hex)).map(|entry| entry.map.missing(start, end));
            (serial, gaps.unwrap_or_default())
        };
        let hold = Holding {
            inner: Arc::clone(self),
            hex: name.hex.clone(),
            serial,
        };
        let need = gaps.iter().map(|(from, to)| to - from).sum();
        let Some(reservation) = self.reserve(need) else {
            bump(&self.counters.fills_skipped);
            return None;
        };
        let (pieces, mut queue) = mpsc::unbounded_channel();
        let queued = Arc::new(AtomicU64::new(0));
        let tee = RangeTee {
            pieces,
            queued: Arc::clone(&queued),
            limit: self.config.fill_chunk.max(1),
        };
        let region = Region {
            name: name.clone(),
            object,
            serial,
            generation,
            start,
            end,
        };
        let inner = Arc::clone(self);
        drop(tokio::spawn(async move {
            let file = inner.entry_file(&region).await?;
            let mut at = start;
            // The queue has its `End` only if the body ended where its answer said with every
            // piece queued: a tee dropped before (a piece refused, a body cut or too long) closes
            // it without one, and nothing is recorded. A piece is written only while the cache
            // owns its directory: one that is not (the lock was lost, or the write failed) ends
            // the task, and the tee then gives up.
            while let Piece::Bytes(piece) = queue.recv().await? {
                let len = piece.len() as u64;
                let owned = inner.owns(generation);
                let job = (Arc::clone(&file), gaps.clone(), at, piece);
                blocking(move || {
                    if owned {
                        write_gaps(&job.0, &job.1, job.2, &job.3)
                    } else {
                        Err(std::io::Error::other("the lock was lost"))
                    }
                })
                .await
                .ok()?;
                let _ = queued.fetch_sub(len, Ordering::SeqCst);
                at += len;
            }
            // On the drive before it is recorded: a range whose sync failed is not held.
            inner.sync_extent(file).await.ok()?;
            let hex = &region.name.hex;
            let (added, _) = locked(&inner.index).extent_add(hex, serial, (start, end))?;
            drop(reservation);
            bump(&inner.extents.counters.fills);
            add(&inner.extents.counters.fill_bytes, added);
            inner.extent_save(hex, generation).await.ok()?;
            inner.fill_cells(region, hold);
            Some(())
        }));
        Some(tee)
    }

    /// The data file of the entry of `region`, opened (it was made with the entry), if the entry
    /// is still the one of its serial once the file is open: a file opened for an entry that was
    /// dropped meanwhile may be the file of the entry made after it, which is not written.
    async fn entry_file(&self, region: &Region) -> Option<Arc<File>> {
        let hex = &region.name.hex;
        let path = data_of(&self.config.path, hex);
        let opened = blocking(move || File::options().read(true).write(true).open(path)).await;
        let index = locked(&self.index);
        let current = index.partials.get(hex).map(|entry| entry.serial);
        opened
            .ok()
            .filter(|_| current == Some(region.serial))
            .map(Arc::new)
    }

    /// Starts the fill of the cells of the range `[region.start, region.end)` of the entry (see
    /// the module), unless the table of the fills of ranges is full or a fill of the region's
    /// bytes runs. `hold` is the tee's hold of the entry, which the fill keeps until it ends.
    fn fill_cells(self: &Arc<Self>, mut region: Region, hold: Holding) {
        let size = region.object.size;
        if size <= self.config.whole_limit {
            (region.start, region.end) = (0, size);
        } else {
            let first = region.start / CELL * CELL;
            let last = region.end.div_ceil(CELL) + FILL_AHEAD_CELLS;
            (region.start, region.end) = (first, size.min(last.saturating_mul(CELL)));
        }
        let key = (
            region.name.hex.clone(),
            region.start,
            region.end,
            BY_IDENTITY.to_owned(),
        );
        let (sender, ended) = oneshot::channel();
        let flight: BoxFuture<'static, Result<(), RangeError>> =
            async move { ended.await.unwrap_or(Err(RangeError::Aborted)) }.boxed();
        {
            let mut flights = locked(&self.extents.flights);
            let overlaps = |(hex, start, end, _): &(String, u64, u64, String)| {
                (*hex == region.name.hex) & (*start < region.end) & (region.start < *end)
            };
            let full = flights.len() >= self.extents.flights_max.load(Ordering::Relaxed);
            if full | flights.keys().any(overlaps) {
                return;
            }
            let _ = flights.insert(key.clone(), flight.shared());
        }
        let place = Place {
            inner: Arc::clone(self),
            key,
        };
        let inner = Arc::clone(self);
        drop(tokio::spawn(async move {
            let _place = place;
            let ended = inner.cells_fill(&region).await;
            drop(hold);
            if let Err(why) = &ended {
                inner.extents.counters.failed(why);
            }
            let _ = sender.send(ended);
        }));
    }

    /// The fill of [`fill_cells`](Self::fill_cells): the bytes of the region the entry does not
    /// hold, each GET's answer checked against the entry's object; an answer of another object
    /// drops the entry.
    async fn cells_fill(self: &Arc<Self>, region: &Region) -> Result<(), RangeError> {
        let Some(_permit) = self.socket_permit().await else {
            return Err(RangeError::Busy);
        };
        let hex = &region.name.hex;
        let generation = region.generation;
        // Whether the entry is whole is its map's to say: a region with no gap may be the cells
        // of a large object, not all of it.
        let (gaps, mut whole) = (locked(&self.index).partials.get(hex))
            .filter(|entry| entry.serial == region.serial)
            .map(|entry| {
                let gaps = entry.map.missing(region.start, region.end);
                (gaps, entry.map.is_whole(region.object.size))
            })
            .ok_or(RangeError::Changed)?;
        let need = gaps.iter().map(|(from, to)| to - from).sum();
        let Some(reservation) = self.reserve(need) else {
            bump(&self.counters.fills_skipped);
            return Err(RangeError::NoSpace);
        };
        let file = self.entry_file(region).await.ok_or(RangeError::Changed)?;
        let step = self.config.fill_chunk.max(1);
        for (from, to) in gaps {
            let mut at = from;
            while at < to {
                let want = step.min(to - at);
                let bytes = match self.fetch_same(&region.object, at, want).await {
                    Err(RangeError::Changed) => {
                        self.drop_partial_of(hex, region.serial);
                        return Err(RangeError::Changed);
                    }
                    fetched => fetched?,
                };
                if !self.owns(generation) {
                    return Err(RangeError::ReadOnly);
                }
                let job = (Arc::clone(&file), at, bytes);
                blocking(move || std::os::unix::fs::FileExt::write_all_at(&*job.0, &job.2, job.1))
                    .await?;
                self.sync_extent(Arc::clone(&file)).await?;
                let recorded = locked(&self.index).extent_add(hex, region.serial, (at, at + want));
                let (added, now_whole) = recorded.ok_or(RangeError::Changed)?;
                bump(&self.extents.counters.fills);
                add(&self.extents.counters.fill_bytes, added);
                whole = now_whole;
                at += want;
            }
        }
        drop(reservation);
        self.extent_save(hex, generation).await?;
        if whole {
            let entry = (&region.object, region.serial);
            self.move_whole(&region.name, entry, generation, false)
                .await;
        }
        self.relieve().await;
        Ok(())
    }

    /// `[at, at + want)` of the entry's object, from one GET whose answer says the object has the
    /// entry's size and tag: [`RangeError::Changed`] if it names another.
    async fn fetch_same(&self, object: &Object, at: u64, want: u64) -> Result<Bytes, RangeError> {
        let span = Span::From {
            first: at,
            last: Some(at + want - 1),
        };
        let Opened { meta, body, .. } = self.upstream_open(&object.key, Some(span)).await?;
        if !meta.same_content(&meta_of(object)) {
            return Err(RangeError::Changed);
        }
        let bytes = read_within(body, want).await?;
        add(&self.counters.upstream_bytes_read, bytes.len() as u64);
        if bytes.len() as u64 != want {
            return Err(RangeError::Short);
        }
        Ok(bytes)
    }

    /// The read of `span` of `key` that the partial entry of `name` holds the first byte of (see
    /// the module), counted a hit; none if it does not.
    pub(in crate::server::local_cache) async fn open_partial(
        self: &Arc<Self>,
        key: &str,
        name: &Name,
        span: Span,
    ) -> Result<Option<Opened>, Error> {
        // An entry loaded from disk whose files do not match its sidecar is no hit.
        let checked = self.check_loaded_name(name).await;
        let found = locked(&self.index)
            .partials
            .get(&name.hex)
            .filter(|_| checked != Checked::Bad)
            .and_then(|entry| {
                let meta = meta_of(&entry.object);
                let Window::Part(range) = Window::of(Some(span), meta.size) else {
                    return None;
                };
                let (start, end) = (range.offset(), range.offset() + range.size());
                let gaps = entry.map.missing(start, end);
                let held = gaps.first().map_or(end, |(gap, _)| *gap);
                Some((meta, range, held, entry.serial))
            });
        let Some((meta, range, held, serial)) = found else {
            return Ok(None);
        };
        let start = range.offset();
        if held == start {
            return Ok(None);
        }
        let first = ByteRange::new(start, held - start);
        let opened = self.open_extent(key, name, Some(first)).await?;
        // The file opened is the entry's if the entry is still the one of its serial: one made
        // after it has a serial of its own.
        let current = locked(&self.index)
            .partials
            .get(&name.hex)
            .map(|entry| entry.serial);
        let Some(body) = opened.filter(|_| current == Some(serial)) else {
            return Ok(None);
        };
        let end = start + range.size();
        let body = if held == end {
            body
        } else {
            body.chain(self.rest_of(key, name, (&meta, serial), (held, end)))
                .boxed()
        };
        let window = Window::Part(range);
        Ok(Some(Opened { meta, window, body }))
    }

    /// `[from, end)` of `key` from the upstream, asked when the reader has had the held part
    /// before it, if the answer is of the entry's object `meta` (else an error, and the entry of
    /// `serial` is dropped); teed into the entry.
    fn rest_of(
        self: &Arc<Self>,
        key: &str,
        name: &Name,
        (meta, serial): (&Meta, u64),
        (from, end): (u64, u64),
    ) -> ReadBody {
        let (inner, key, name, meta) =
            (Arc::clone(self), key.to_owned(), name.clone(), meta.clone());
        let rest = async move {
            let seen = inner.forgets();
            let span = Span::From {
                first: from,
                last: Some(end - 1),
            };
            let opened = inner.upstream_open(&key, Some(span)).await?;
            if !opened.meta.same_content(&meta) {
                inner.drop_partial_of(&name.hex, serial);
                let text = format!("{key} changed while it was read");
                return Err(Error::Unavailable(text));
            }
            // A read-only cache gives the rest on and keeps nothing.
            let partial = Some((name, seen)).filter(|_| inner.read_write());
            let opened = inner.passed_on(&key, opened, None, partial).await?;
            Ok(opened.body)
        };
        stream::once(rest).try_flatten().boxed()
    }
}

/// Makes the data file of a new entry `hex`, of `size` bytes, readable by all as the entry
/// files are. The sidecar an entry of the name left (the index did not know it) is removed
/// first: it says the ranges of the file it was of are filled, and the file is now all zeros.
pub(super) fn make_data(root: &Path, hex: &str, size: u64) -> std::io::Result<()> {
    files::make(root, hex)?;
    files::remove_sidecars(root, hex)?;
    let path = data_of(root, hex);
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
    file.set_len(size)
}
