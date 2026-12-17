//! The S3 front's large objects: a GET that misses goes to the fetch engine
//! (`docs/design/fetch-cache-serve.md`, section 9; section 18, row T12).
//!
//! A cache serves its objects from `obj/`, filled whole. With a [`LargeObjects`] attached
//! ([`LocalCache::route_large`]), a GET through the S3 front ([`Backend::open_read`]) of a key the
//! cache keeps, which neither `obj/` nor an entry by extents holds, asks first the front's book of
//! the objects it has met what the object is. An object the book does not know is not asked of
//! the upstream before the read: the read sends its own GET, as the path of `obj/` does, and the
//! answer says the object's size. Only an answer over `whole_fill_limit` is followed by `LOCATE`
//! (one call of the engine's [`Upstream`]); the GET is then dropped and the read is the engine's.
//! So a small object that misses costs its GET alone, with no round trip before it, and a large
//! one a GET's first answer and a `LOCATE`, once: the book knows it after that.
//! - **Small** (at most `whole_fill_limit`, [`CacheConfig::whole_limit`]): nothing changes; the
//!   read takes the path of `obj/`.
//! - **Large**: the object is the pack `PackId = (key, ETag)` with no cell digests, `ETag` being
//!   the generation the book holds or `LOCATE` names (every location carries one, 10.6). The read
//!   is served from that pack's entry through the [`Engine`], which sends the generation as
//!   `If-Match` on every part from the first: no part starts without it. An overwrite between two
//!   reads is a `412` to the engine's parts: the fill fails and no byte of the other object is
//!   served.
//! - **Not routable**: a location without a size, or of a generation whose tag the upstream no
//!   longer remembers, and a `LOCATE` that fails or finds no object after the GET was answered.
//!   The read takes the path of `obj/`, with the GET's answer it holds.
//!
//! A ranged GET is served from the `present` cells of the pack's entry, which may be partial (a
//! `Partial` entry of section 9). A cell that is present is read at once, and the engine is not
//! asked for it. The cells of the read that are not present are ensured at `demand` class a
//! window at a time ([`AHEAD_CELLS`]) and waited for. Every cell is checked again after its read
//! (the reader protocol of 5.1), and the cells go out in order. A cell that went away between its
//! look and its read is waited for again.
//!
//! A present cell is read into a buffer of the path's pool of read buffers
//! ([`crate::server::read_buffers`], `local_cache.read_buffers` of them, [`READ_BUFFERS`] by
//! default): a read takes two at its first read of a cell, the piece the body holds back and the
//! next, and keeps them to its end, and a read that finds none free waits for them. So the
//! buffers of the reads in flight are at most the pool's, and a read allocates none of its own.
//! `/metricz` shows the buffers held, `tierstore_cache_read_buffers_in_use`, and the reads that
//! waited for theirs, `tierstore_cache_read_buffer_waits_total`.
//!
//! What the client is told: the object's size and `ETag` come from the same answer as the bytes,
//! before the first byte. The `ETag` is the one a HEAD of the key shows: the cold store's own
//! entity tag without its quotes, as the upstream remembers it for the generation
//! ([`LargeObjects::with_tags`]; a multipart upload's `<hex>-<parts>` too), so that a client's
//! `If-Match` with the tag of a HEAD names the object a GET serves. A generation whose tag the
//! upstream no longer remembers is not routed: its read takes the path of `obj/`. A path with no
//! such lookup (the fakes of the tests) shows the generation's 32 lowercase hex digits.
//!
//! A key that is not in the upstream is the `404` of the read's own GET. A `LOCATE` asked after the
//! GET found the object large that misses definitively (the object went away meanwhile) is
//! remembered for [`MISS_TTL`] (10.6 step 4), so a `LOCATE` of the key within it is not asked
//! again; that miss, a miss that is not definitive and an error of `LOCATE` leave the read with the
//! GET's answer it holds. A fill of the engine that fails or is lost is a `503`, and the book
//! forgets the object, so the next read asks again. A write of the key through this cache (a
//! put, a delete, a completed upload) forgets what the book knew of it too.

mod book;
mod budget_shown;
mod cells;
mod committed;
mod entries_open;
mod fetch_budget;
mod fetch_limits;
pub(in crate::server) mod leftovers;
mod limits;
mod pass;
pub(crate) mod stack;
pub(crate) mod upstream;
mod wants_text;

#[cfg(test)]
mod admission_room_tests;
#[cfg(test)]
mod answer_tests;
#[cfg(test)]
mod book_tests;
#[cfg(test)]
mod budget_shown_tests;
#[cfg(test)]
mod cells_tests;
#[cfg(test)]
mod check_tests;
#[cfg(test)]
mod committed_tests;
#[cfg(test)]
mod fetch_budget_tests;
#[cfg(test)]
mod first_take_tests;
#[cfg(test)]
mod front_tests;
#[cfg(test)]
mod hand_over_tests;
#[cfg(test)]
mod held_closed_tests;
#[cfg(test)]
mod held_kind_tests;
#[cfg(test)]
mod held_once_tests;
#[cfg(test)]
mod held_sweep_tests;
#[cfg(test)]
mod idle_tests;
#[cfg(test)]
mod leftovers_tests;
#[cfg(test)]
mod limits_tests;
#[cfg(test)]
mod named_tests;
#[cfg(test)]
mod open_bound_tests;
#[cfg(test)]
mod overlap_tests;
#[cfg(test)]
mod pass_tests;
#[cfg(test)]
mod placement_holds_tests;
#[cfg(test)]
mod pooled_tests;
#[cfg(test)]
mod routing_tests;
#[cfg(test)]
mod stack_gauges_tests;
#[cfg(test)]
mod stack_tests;
#[cfg(test)]
mod sweep_tests;
#[cfg(test)]
pub(in crate::server) mod testing;
#[cfg(test)]
mod upstream_tests;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::stream::{self, StreamExt as _};
use tierstore_fetch_api::engine::{Engine, PackSpec};
use tierstore_fetch_api::entry::EntryStore;
use tierstore_fetch_api::ids::{ClientId, HolderId, PackId, PackKey, PackRoot};
use tierstore_fetch_api::page::CELL_SHIFT;
use tierstore_fetch_api::upstream::{Located, Upstream};
use tierstore_format::ids::Generation;

use super::stream::eager;
use super::{Inner, LocalCache, locked};
use crate::server::read_buffers::{self, ReadBuffers};
use crate::{Error, Meta, Opened, ReadBody, Span, Window};

pub(crate) use book::KNOWN_LIMIT;
use book::{Book, Known};
use cells::Cells;

/// The families of the read path on a cache that runs none: the fetch engine's wants, none
/// wanted, none held, none declined, and the bound the engine would have (`wants_text`); and the
/// entry store's open entries, none open or refused, beside the limit the process's budget of
/// descriptors would give them (`entries_open`); and the bytes held by each kind of holder, none
/// (`served/holders.rs`).
pub(super) fn no_read_path() -> String {
    let mut text = wants_text::render(&tierstore_fetch::Stats {
        wants_limit: tierstore_fetch::MOST_WANTS,
        ..tierstore_fetch::Stats::default()
    });
    text.push_str(&entries_open::render(tierstore_entry::inproc::OpenCounts {
        open: 0,
        limit: tierstore_entry::inproc::entries_limit(&limits::process()),
        refused: 0,
    }));
    text.push_str(&super::served::render_held_by_kind([0, 0]));
    text
}

/// The bytes of a cell (1 MiB).
const CELL: u64 = 1 << CELL_SHIFT;

/// How many cells of a read are ensured ahead of the one being served: a read of a whole object
/// of many GiB asks the engine for 64 MiB at a time, so a slow client does not pull the object
/// into the cache much faster than it reads it.
pub(crate) const AHEAD_CELLS: u32 = 64;

/// How long a definitive miss is answered `404` without asking again (10.6 step 4).
pub(crate) const MISS_TTL: Duration = Duration::from_secs(5);

/// The bit every client of the S3 front has set, so that none of its clients is a mount's (4.5: the
/// deficit round robin runs across clients).
pub(crate) const S3_CLIENT: u64 = 1 << 63;

/// How many times a cell is waited for when it went away between its wait and its read.
const READ_TRIES: u32 = 3;

/// The buffers of the pool the reads of present cells take when the file leaves out
/// `local_cache.read_buffers`: 128 cells of 1 MiB, 128 MiB, for 64 reads at once (each holds
/// two). The farm's nodes run about one large read at a time, and at most 512 reads of the S3 front
/// run at once: the pool holds the buffers of 64 of them, and the others wait.
pub(crate) const READ_BUFFERS: usize = 128;

/// The families of the pool on `/metricz`: the buffers held now, and the reads that waited.
const BUFFERS_IN_USE: &str = "tierstore_cache_read_buffers_in_use";
const BUFFER_WAITS: &str = "tierstore_cache_read_buffer_waits_total";

/// What the S3 front's large objects are served with: the engine, the upstream it reads and the
/// entry store it fills.
#[derive(Clone)]
pub struct LargeParts {
    /// The fetch engine: every part of a large object goes through it.
    pub engine: Arc<dyn Engine>,
    /// The engine's upstream: the front's `LOCATE`.
    pub upstream: Arc<dyn Upstream>,
    /// The engine's entry store, from which the front reads the `present` cells.
    pub store: Arc<dyn EntryStore>,
    /// The holder whose hold keeps an entry while the front reads it (7).
    pub holder: HolderId,
}

/// The entity tag the upstream gave the generation of a key, without quotes, if it remembers it.
pub(crate) type TagOf = Arc<dyn Fn(&str, Generation) -> Option<String> + Send + Sync>;

/// Whether a read asks the upstream (`LOCATE`) what an object is that the book does not know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    /// The book alone, before the read's GET: an object it does not know is not routed.
    Book,
    /// The book, else `LOCATE`: once the read's GET said the object is large.
    Upstream,
}

/// An object `LOCATE` routed to the engine, once the read's own GET was answered
/// (`Inner::locate_answered`); its read is the engine's.
pub(super) struct Routed {
    large: Arc<LargeObjects>,
    known: Known,
    epoch: u64,
}

impl Routed {
    /// The read of `span` of `key` through the engine. An error is the engine's: its first cell
    /// could not be served.
    pub(super) async fn read(self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        self.large.cells_of(key, span, self.known, self.epoch).await
    }
}

/// What the large-object path did, counted.
#[derive(Default)]
pub(crate) struct LargeCounters {
    routed: AtomicU64,
    small: AtomicU64,
    unroutable: AtomicU64,
    known: AtomicU64,
    locates: AtomicU64,
    misses: AtomicU64,
    unavailable: AtomicU64,
    fill_failures: AtomicU64,
}

/// The counts of [`LargeCounters`] at one moment.
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LargeCounts {
    /// Reads served through the engine.
    pub routed: u64,
    /// Reads of small objects, sent to the path of `obj/`.
    pub small: u64,
    /// Reads of an object the front could not route (a location without a size or a source).
    pub unroutable: u64,
    /// Reads whose object the book knew.
    pub known: u64,
    /// `LOCATE` calls.
    pub locates: u64,
    /// Reads answered `404` from a definitive miss, asked or remembered.
    pub misses: u64,
    /// Reads answered `503` before their first byte: a miss that is not definitive, or an error
    /// of `LOCATE`.
    pub unavailable: u64,
    /// Reads whose fill failed or was lost while they waited.
    pub fill_failures: u64,
}

#[cfg(test)]
impl LargeCounters {
    /// The counts now.
    #[must_use]
    pub(crate) fn counts(&self) -> LargeCounts {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        LargeCounts {
            routed: get(&self.routed),
            small: get(&self.small),
            unroutable: get(&self.unroutable),
            known: get(&self.known),
            locates: get(&self.locates),
            misses: get(&self.misses),
            unavailable: get(&self.unavailable),
            fill_failures: get(&self.fill_failures),
        }
    }
}

fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

/// The S3 front's path for large objects (see the module).
pub struct LargeObjects {
    parts: LargeParts,
    book: Mutex<Book>,
    clients: AtomicU64,
    counters: LargeCounters,
    /// The buffers the reads of present cells take ([`Self::with_read_buffers`]).
    buffers: Arc<ReadBuffers>,
    /// The families of the read path it is served by, once [`stack`] built one.
    exported: std::sync::OnceLock<Arc<stack::Exported>>,
    /// The entity tags of the generations ([`Self::with_tags`]).
    tags: Option<TagOf>,
}

impl LargeObjects {
    /// The path over `parts`, with an empty book that holds at most [`KNOWN_LIMIT`] objects and
    /// as many misses.
    #[must_use]
    pub fn new(parts: LargeParts) -> Self {
        Self::with_limit(parts, KNOWN_LIMIT)
    }

    /// The path over `parts`, with a book of at most `limit` objects and as many misses (at
    /// least one of each): past it, the least recently used is forgotten.
    #[must_use]
    pub(crate) fn with_limit(parts: LargeParts, limit: usize) -> Self {
        Self {
            parts,
            book: Mutex::new(Book::new(limit)),
            clients: AtomicU64::new(0),
            counters: LargeCounters::default(),
            buffers: ReadBuffers::new(READ_BUFFERS),
            exported: std::sync::OnceLock::new(),
            tags: None,
        }
    }

    /// The same path, showing its clients the entity tag `tags` gives each generation (see the
    /// module); with none, the generation's 32 hex digits.
    #[must_use]
    pub(crate) fn with_tags(mut self, tags: Option<TagOf>) -> Self {
        self.tags = tags;
        self
    }

    /// The same path, its reads of present cells taking their buffers from a pool of `buffers`
    /// (at least the two a read holds; [`READ_BUFFERS`] until this is called).
    #[must_use]
    pub(crate) fn with_read_buffers(mut self, buffers: usize) -> Self {
        self.buffers = ReadBuffers::new(buffers.max(cells::LANE));
        self
    }

    /// Shows the families of `exported` on `/metricz` after the cache's own counters (once).
    pub(crate) fn export(&self, exported: Arc<stack::Exported>) {
        let _ = self.exported.set(exported);
    }

    /// The text of the families of the pool of read buffers, then of the read path, if one is
    /// exported (the engine's wants and the open entries among them), or else those at 0 with
    /// their bounds, as a cache with no read path shows them.
    #[must_use]
    pub(crate) fn metrics(&self) -> String {
        let mut text = read_buffers::render(&self.buffers, BUFFERS_IN_USE, BUFFER_WAITS);
        match self.exported.get() {
            Some(exported) => text.push_str(&exported.render()),
            None => text.push_str(&no_read_path()),
        }
        text
    }

    /// What the path did.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn counters(&self) -> &LargeCounters {
        &self.counters
    }

    /// A client of its own for one read (4.5).
    fn client(&self) -> ClientId {
        ClientId(S3_CLIENT | self.clients.fetch_add(1, Ordering::Relaxed))
    }

    /// Forgets what the book knows of `key`: its generation, and a miss.
    pub(super) fn forget(&self, key: &str) {
        locked(&self.book).forget(key);
    }

    /// What the book says of `key` at `now`, and its epoch: the object, if it knows it, else
    /// `None`. With [`Ask::Upstream`] a miss it remembers is `NotFound`; with [`Ask::Book`] it is
    /// `None`, since the read's own GET says whether the object is there. Nothing is asked of the
    /// upstream.
    fn booked(&self, key: &str, now: u64, ask: Ask) -> Result<(Option<Known>, u64), Error> {
        let mut book = locked(&self.book);
        let epoch = book.epoch();
        if let Some(known) = book.known(key) {
            bump(&self.counters.known);
            return Ok((Some(known), epoch));
        }
        if ask == Ask::Upstream && book.missed(key, now) {
            bump(&self.counters.misses);
            return Err(Error::NotFound(key.to_owned()));
        }
        Ok((None, epoch))
    }

    /// What `key` is, at `now` (milliseconds of the cache's clock): `None` for a location without
    /// a size, or of a generation whose tag the upstream does not remember, which is not for the
    /// engine.
    /// Also the book's epoch before any call: what the call finds is put in the book only if no
    /// write forgot anything meanwhile.
    async fn identify(&self, key: &str, now: u64) -> Result<(Option<Known>, u64), Error> {
        let (known, epoch) = self.booked(key, now, Ask::Upstream)?;
        if known.is_some() {
            return Ok((known, epoch));
        }
        bump(&self.counters.locates);
        let answer = self.parts.upstream.locate(&PackKey(key.to_owned())).await;
        let location = match answer {
            Ok(Located::Found(location)) => location,
            Ok(Located::DefinitiveMiss) => {
                let until = now.saturating_add(millis(MISS_TTL));
                locked(&self.book).miss_at(key, until, epoch);
                bump(&self.counters.misses);
                return Err(Error::NotFound(key.to_owned()));
            }
            Ok(Located::NotDefinitive(why)) => {
                bump(&self.counters.unavailable);
                return Err(Error::Unavailable(format!(
                    "{key}: the storage tier's answer is not definitive yet ({why:?})"
                )));
            }
            Err(error) => {
                bump(&self.counters.unavailable);
                return Err(Error::Unavailable(format!("{key}: LOCATE failed: {error}")));
            }
        };
        let Some(size) = location.size else {
            return Ok((None, epoch));
        };
        let tag = match &self.tags {
            None => location.generation.to_string(),
            Some(tags) => match tags(key, location.generation) {
                Some(tag) => tag,
                None => return Ok((None, epoch)),
            },
        };
        let known = Known {
            generation: location.generation,
            size,
            tag,
            modified: now,
        };
        Ok((Some(known), epoch))
    }

    /// The read of `span` of `key` through the engine, or `None` when the object is not one for
    /// it (small, or not routable). `limit` is the cache's `whole_fill_limit`, `now` its clock.
    /// The tests' way in; the cache's reads go through [`Self::open_as`].
    #[cfg(test)]
    async fn open(
        self: &Arc<Self>,
        key: &str,
        span: Option<Span>,
        limit: u64,
        now: u64,
    ) -> Result<Option<Opened>, Error> {
        self.open_as(key, span, (limit, now), Ask::Upstream).await
    }

    /// The read of `span` of `key` through the engine, or `None` when the object is not one for
    /// it (small, not routable, or with [`Ask::Book`] not known to the book, which is counted
    /// nowhere). `limit` is the cache's `whole_fill_limit`, `now` its clock; `LOCATE` is asked
    /// of an object the book does not know only with [`Ask::Upstream`].
    async fn open_as(
        self: &Arc<Self>,
        key: &str,
        span: Option<Span>,
        (limit, now): (u64, u64),
        ask: Ask,
    ) -> Result<Option<Opened>, Error> {
        let found = match ask {
            Ask::Book => self.booked(key, now, Ask::Book)?,
            Ask::Upstream => self.identify(key, now).await?,
        };
        self.route(key, span, (limit, ask), found).await
    }

    /// The read of `span` of `key` through the engine, given what the book or `LOCATE` found of it
    /// (`found`, with the book's epoch before the call), or `None` when the object is not one for
    /// it (see [`Self::open_as`]). An error is the engine's: its first cell could not be served.
    async fn route(
        self: &Arc<Self>,
        key: &str,
        span: Option<Span>,
        (limit, ask): (u64, Ask),
        (known, epoch): (Option<Known>, u64),
    ) -> Result<Option<Opened>, Error> {
        match self.routable(known, limit, ask) {
            Some(known) => self.cells_of(key, span, known, epoch).await.map(Some),
            None => Ok(None),
        }
    }

    /// What the book or `LOCATE` found of an object, if the engine serves it: known, and over
    /// `limit`. One that is not is counted: a size over nothing as not routable (only after
    /// `LOCATE`, [`Ask::Upstream`]), a size at most `limit` as small.
    fn routable(&self, known: Option<Known>, limit: u64, ask: Ask) -> Option<Known> {
        let Some(known) = known else {
            if ask == Ask::Upstream {
                bump(&self.counters.unroutable);
            }
            return None;
        };
        if known.size <= limit {
            bump(&self.counters.small);
            return None;
        }
        bump(&self.counters.routed);
        Some(known)
    }

    /// The read of `span` of the object `known` through the engine, the book told of it at
    /// `epoch`. An error is the engine's: its first cell could not be served.
    async fn cells_of(
        self: &Arc<Self>,
        key: &str,
        span: Option<Span>,
        known: Known,
        epoch: u64,
    ) -> Result<Opened, Error> {
        let size = known.size;
        let window = Window::of(span, size);
        let range = match window {
            Window::Whole => Some((0, size)),
            Window::Part(range) => Some((range.offset(), range.offset() + range.size())),
            Window::Unsatisfiable => None,
        };
        locked(&self.book).learn_at(key, known.clone(), epoch);
        let body: ReadBody = match range {
            Some(range) => {
                let cells = Cells::new(self.clone(), known.spec(key), range, self.client());
                eager(cells.stream()).await?
            }
            None => stream::empty().boxed(),
        };
        Ok(Opened {
            meta: known.meta(),
            window,
            body,
        })
    }
}

/// `duration` in milliseconds.
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl Known {
    /// The pack of the object: `(key, ETag)` with no cell digests (section 9).
    fn spec(&self, key: &str) -> PackSpec {
        PackSpec {
            id: PackId {
                key: PackKey(key.to_owned()),
                root: PackRoot::Etag(self.generation),
            },
            size: self.size,
            digests: None,
        }
    }

    /// What the front tells the client of it.
    fn meta(&self) -> Meta {
        Meta {
            size: self.size,
            tag: self.tag.clone(),
            modified: self.modified,
            write_token: None,
            stub: None,
            generation: None,
        }
    }
}

impl LocalCache {
    /// Routes the S3 front's GETs of large objects that miss to `large` (see the module
    /// `large`). Once only: whether this call attached it (`false` if one was attached already).
    pub fn route_large(&self, large: Arc<LargeObjects>) -> bool {
        self.inner.large.set(large).is_ok()
    }

    /// Serves the trees the mount provider prepares from an L2 sidecar from `served` (see the
    /// module `served`). Once only: whether this call attached it.
    pub(in crate::server) fn serve_trees(&self, served: Arc<super::served::ServedTrees>) -> bool {
        self.inner.served.set(served).is_ok()
    }

    /// The trees served from the read path, if they are attached.
    pub(in crate::server) fn served(&self) -> Option<&Arc<super::served::ServedTrees>> {
        self.inner.served.get()
    }

    /// The large-object path, if one is attached.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn large(&self) -> Option<&Arc<LargeObjects>> {
        self.inner.large.get()
    }
}

impl Inner {
    /// The read of `span` of `key` through the engine, if a large-object path is attached, the
    /// cache keeps the key and holds none of it, and the book knows the object as large (or a
    /// miss); else `None`, and the read takes the path of `obj/`, whose GET may still find the
    /// object large ([`Self::locate_answered`]). Nothing is asked of the upstream here.
    pub(super) async fn open_large(
        &self,
        key: &str,
        span: Option<Span>,
    ) -> Result<Option<Opened>, Error> {
        let Some(large) = self.large.get() else {
            return Ok(None);
        };
        let Some(name) = self.served_name(key) else {
            return Ok(None);
        };
        {
            let index = locked(&self.index);
            if index.get(&name.hex).is_some() || index.partials.get(&name.hex).is_some() {
                return Ok(None);
            }
        }
        let now = self.clock.now();
        let limits = (self.config.whole_limit, now);
        large.open_as(key, span, limits, Ask::Book).await
    }

    /// Whether the engine serves the read of a key the cache holds none of, once the answer to
    /// the read's own GET says the object has `size` bytes, over `whole_fill_limit`: `LOCATE`, as
    /// for an object the book knows. `None` (the read goes on with the GET's answer) without a
    /// large-object path, for a small object or a key the cache does not keep, and when `LOCATE`
    /// does not route the object: small or gone by then, not routable, or failed. The read itself
    /// is [`Routed::read`], which the caller asks once it has let go of the GET's answer: that
    /// answer holds a connection of the upstream, body unread, and the engine's first cell may be
    /// long in coming.
    pub(super) async fn locate_answered(&self, key: &str, size: u64) -> Option<Routed> {
        let large = self.large.get()?;
        self.served_name(key)?;
        let limit = self.config.whole_limit;
        if size <= limit {
            bump(&large.counters.small);
            return None;
        }
        // What `LOCATE` could not say leaves the read with the GET's answer it holds.
        let (known, epoch) = large.identify(key, self.clock.now()).await.ok()?;
        let known = large.routable(known, limit, Ask::Upstream)?;
        Some(Routed {
            large: Arc::clone(large),
            known,
            epoch,
        })
    }

    /// Forgets what the large-object path knows of `key`, if one is attached.
    pub(super) fn forget_large(&self, key: &str) {
        if let Some(large) = self.large.get() {
            large.forget(key);
        }
    }
}
