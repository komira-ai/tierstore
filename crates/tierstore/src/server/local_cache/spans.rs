//! The check of a span against the digest of the file it holds, before its first read in a
//! process, and the span the scrub hashes again.
//!
//! A file of a tree is a span of a cached pack: `size` bytes of the pack's file in `obj/` or in
//! `extents-v1/` from the span's offset. The cache records a span as held by its index and its
//! sidecars, and a record says nothing of the bytes: a range whose writes the drive lost after
//! the process wrote them (a writeback error nobody synced to hear, a loop device over a full
//! file system) reads as zeros of the file's size, and is recorded as held across restarts.
//! So a range is served by [`LocalCache::check_span`] only once this process has seen its bytes
//! hash to the file's SHA-256 (`span_checks`): a fill of this process hashed them as they passed
//! and synced them before it recorded them, and any other range is read from the disk and hashed
//! here, once, before the read that asked for it is answered. A range that does not hash to the
//! digest is never served: its entry (the whole pack's, since the rest of a file whose writes
//! were lost is as suspect) is dropped, counted in `tierstore_cache_span_mismatches_total` and
//! named on the standard error stream, and the caller fills the span again from the upstream.
//!
//! The scrub walks the spans of the tree store's trees at its rate as well ([`ScrubSpan`],
//! [`SpanSource`]), after the objects of each round, and drops what does not match in the same
//! way.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use sha2::{Digest as _, Sha256};

use super::metrics::{add, bump};
use super::scrub::identity;
use super::{Inner, LocalCache, Span, locked};

/// The bytes read at once when a span is hashed.
const CHUNK: u64 = 1 << 20;

/// Why a span the cache holds was not given.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SpanError {
    /// The bytes did not hash to the digest of the file; the entry of the pack was dropped (if
    /// nothing else was filling it), so that the span fills again.
    #[error("the span's bytes do not hash to its file's digest")]
    Mismatch,
    /// The bytes could not be read: what the system said. Nothing was dropped.
    #[error("the span could not be read: {0}")]
    Unreadable(String),
}

/// A span of a pack and the SHA-256 of the file it holds, as the scrub walks them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) struct ScrubSpan {
    /// The key of the pack.
    pub pack: Arc<str>,
    pub offset: u64,
    /// The size of the file, above 0.
    pub len: u64,
    /// The SHA-256 of the file, as sixty-four lower-case hex digits.
    pub sha256: String,
}

/// Where the walk of the spans is: the tree and the place of a file in it, opaque to the cache.
pub(in crate::server) type SpanCursor = ([u8; 32], u64);

/// What gives the scrub the spans to hash: up to `most` spans after `after` (from the start for
/// none), each with the place it is at; none past the last.
pub(in crate::server) type SpanSource =
    Arc<dyn Fn(Option<SpanCursor>, usize) -> Vec<(SpanCursor, ScrubSpan)> + Send + Sync>;

/// The source of the spans of the scrub, set by the tree store over the cache.
#[derive(Default)]
pub(in crate::server::local_cache) struct SpanWalk(Mutex<Option<SpanSource>>);

impl std::fmt::Debug for SpanWalk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set = locked(&self.0).is_some();
        f.debug_tuple("SpanWalk").field(&set).finish()
    }
}

impl SpanWalk {
    /// The spans after `after`, at most `most`; none if no source is set.
    pub(in crate::server::local_cache) fn after(
        &self,
        after: Option<SpanCursor>,
        most: usize,
    ) -> Vec<(SpanCursor, ScrubSpan)> {
        let source = locked(&self.0).clone();
        source.map(|source| source(after, most)).unwrap_or_default()
    }
}

/// Which entry a span was found in when its check started: what a mismatch drops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    /// The pack whole in `obj/`.
    Whole,
    /// The entry by extents of this serial.
    Partial(u64),
}

/// What the hash of a span found: its digest, the bytes read, and the identity of the file,
/// kept open until a drop is decided (its inode is not given to another file while it is).
struct Hashed {
    digest: String,
    read: u64,
    identity: (u64, u64),
    _file: File,
}

/// The SHA-256 of the `len` bytes of `file` from `offset`, as lower-case hex, and the bytes read:
/// fewer than `len` if the file ends first, whose digest then is not the file's. None if `stop`
/// was set before a chunk; `chunk` runs after each chunk. A read the system interrupted is an
/// error, as any other: a `pread` of a file on a local disk is not interrupted.
pub(in crate::server::local_cache) fn hash_range(
    file: &File,
    (offset, len): (u64, u64),
    stop: &AtomicBool,
    chunk: &dyn Fn(),
) -> io::Result<Option<(String, u64)>> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; usize::try_from(CHUNK.min(len)).unwrap_or(0)];
    let mut read = 0;
    while read < len {
        if stop.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let want = usize::try_from(CHUNK.min(len - read)).unwrap_or(0);
        let got = match file.read_at(&mut buffer[..want], offset + read) {
            Ok(0) => break,
            Ok(got) => got,
            Err(error) => return Err(error),
        };
        hasher.update(&buffer[..got]);
        read += got as u64;
        chunk();
    }
    Ok(Some((hex::encode(hasher.finalize()), read)))
}

/// The file at `path`, open, and its identity: what a drop of the whole object compares with the
/// file on the path.
fn open_identified(path: &Path) -> io::Result<(File, (u64, u64))> {
    let file = File::open(path)?;
    let identity = identity(&file.metadata()?);
    Ok((file, identity))
}

/// [`hash_range`] of the file at `path`, kept open.
fn hash_at(path: &Path, range: (u64, u64)) -> io::Result<Hashed> {
    let (file, identity) = open_identified(path)?;
    let never = AtomicBool::new(false);
    let (digest, read) = hash_range(&file, range, &never, &|| {})?.unwrap_or_default();
    Ok(Hashed {
        digest,
        read,
        identity,
        _file: file,
    })
}

impl LocalCache {
    /// The span of `[offset, offset + len)` of the pack, as [`span_of`](Self::span_of) gives it,
    /// once this process has seen its bytes hash to `sha256` (the SHA-256 of the file the span
    /// holds, as sixty-four lower-case hex digits): at once if it filled or checked them before,
    /// else after they are read from the disk and hashed here. None if the cache does not hold
    /// the span.
    ///
    /// # Errors
    /// [`SpanError::Mismatch`] if the bytes do not hash to `sha256`: the entry of the pack was
    /// dropped, the mismatch counted and named on the standard error stream, and a fill of the
    /// span gets it again from the upstream. [`SpanError::Unreadable`] if they could not be read.
    pub async fn check_span(
        &self,
        pack: &str,
        range: (u64, u64),
        sha256: &str,
    ) -> Result<Option<Span>, SpanError> {
        self.span_checked(pack, range, sha256, true).await
    }

    /// [`check_span`](Self::check_span) that hashes the bytes from the disk whatever this process
    /// did with them: the check of a span filled again after it did not match, which a drive that
    /// loses what it said it took would otherwise give as the fill left it.
    ///
    /// # Errors
    /// As [`check_span`](Self::check_span).
    pub(in crate::server) async fn hash_span(
        &self,
        pack: &str,
        range: (u64, u64),
        sha256: &str,
    ) -> Result<Option<Span>, SpanError> {
        self.span_checked(pack, range, sha256, false).await
    }

    /// The check of both: `trusted` says whether a range this process filled or checked before
    /// is given with no hash.
    async fn span_checked(
        &self,
        pack: &str,
        (offset, len): (u64, u64),
        sha256: &str,
        trusted: bool,
    ) -> Result<Option<Span>, SpanError> {
        let inner = &self.inner;
        // A pack the cache does not keep has no span.
        let Some((span, name)) = self.span_of(pack, offset, len).zip(inner.cacheable(pack)) else {
            return Ok(None);
        };
        let end = offset + len;
        let (token, held) = {
            let mut index = locked(&inner.index);
            if trusted && index.span_checks.covers(&name.hex, offset, end) {
                return Ok(Some(span));
            }
            let held = if span.whole {
                Some(Held::Whole)
            } else {
                index
                    .partials
                    .get(&name.hex)
                    .map(|entry| Held::Partial(entry.serial))
            };
            (index.span_checks.token(&name.hex), held)
        };
        let path = span.path.clone();
        let hashed = crate::blocking::work(move || hash_at(&path, (offset, len))).await;
        let hashed = match hashed {
            Ok(Ok(hashed)) => hashed,
            Ok(Err(error)) => return Err(SpanError::Unreadable(error.to_string())),
            Err(error) => return Err(SpanError::Unreadable(error.to_string())),
        };
        let counters = &inner.extents.counters;
        bump(&counters.span_checks);
        add(&counters.span_check_bytes, hashed.read);
        if hashed.digest == sha256 {
            let _ = locked(&inner.index)
                .span_checks
                .note(&name.hex, token, (offset, end));
            return Ok(Some(span));
        }
        inner.drop_span(&name.hex, held, hashed.identity);
        bump(&counters.span_mismatches[0]);
        tracing::warn!(
            "tierstore: the span {offset}+{len} of {pack} does not hash to {sha256}, the digest of \
             the file it holds: the pack's entry is dropped and the span fills again"
        );
        Err(SpanError::Mismatch)
    }

    /// Sets what gives the scrub the spans to hash after the objects of each round: the tree
    /// store's trees.
    pub(in crate::server) fn set_span_source(&self, source: SpanSource) {
        *locked(&self.inner.extents.spans.0) = Some(source);
    }
}

impl Inner {
    /// Drops the entry of `hex` that a span did not match in: the entry by extents of the
    /// serial, or the whole object if its data file is still the file of `identity` (the one
    /// hashed, kept open meanwhile) and no fill of it runs.
    fn drop_span(&self, hex: &str, held: Option<Held>, identity: (u64, u64)) {
        match held {
            Some(Held::Partial(serial)) => self.drop_partial_of(hex, serial),
            Some(Held::Whole) => {
                let _ = self.drop_if_unchanged(hex, Some(identity));
            }
            None => {}
        }
    }

    /// Hashes `span` again for the scrub, and drops its entry if it does not match. A span the
    /// cache does not hold, of an entry a fill writes to or loaded from the saved index and not
    /// checked since (its first read checks it), is left.
    pub(super) fn scrub_span(
        &self,
        span: &ScrubSpan,
        stop: &AtomicBool,
        chunk: &dyn Fn(),
    ) -> super::scrub::Verdict {
        use super::scrub::Verdict;
        let Some(name) = self.cacheable(&span.pack) else {
            return Verdict::Left;
        };
        let end = span.offset.saturating_add(span.len);
        let found = {
            let mut index = locked(&self.index);
            let whole = index
                .get(&name.hex)
                .filter(|entry| entry.verified && end <= entry.size)
                .is_some();
            let partial = index
                .partials
                .get(&name.hex)
                .filter(|e| e.verified && e.filling == 0 && e.map.covers(span.offset, end))
                .map(|entry| entry.serial);
            let path = if whole {
                Some((
                    super::layout::data_path(&self.config.path, &name.hex),
                    Held::Whole,
                ))
            } else {
                partial.map(|serial| (self.extent_path(&name.hex), Held::Partial(serial)))
            };
            path.map(|(path, held)| (path, held, index.span_checks.token(&name.hex)))
        };
        let Some((path, held, token)) = found else {
            return Verdict::Left;
        };
        if held == Held::Whole && self.filling(&name.hex) {
            return Verdict::Left;
        }
        let Ok((file, identity)) = open_identified(&path) else {
            return Verdict::Left;
        };
        let (digest, read) = match hash_range(&file, (span.offset, span.len), stop, chunk) {
            Ok(Some(hashed)) => hashed,
            Ok(None) => return Verdict::Stopped,
            Err(_) => {
                bump(&self.counters.scrub_errors);
                return Verdict::Left;
            }
        };
        bump(&self.extents.counters.scrubbed_spans);
        if digest == span.sha256 {
            let range = (span.offset, end);
            let _ = locked(&self.index)
                .span_checks
                .note(&name.hex, token, range);
            return Verdict::Intact(read);
        }
        self.drop_span(&name.hex, Some(held), identity);
        bump(&self.extents.counters.span_mismatches[1]);
        tracing::warn!(
            "tierstore: scrub: the span {}+{} of {} does not hash to {}, the digest of the file \
             it holds: the pack's entry is dropped",
            span.offset,
            span.len,
            span.pack,
            span.sha256
        );
        Verdict::Dropped(read)
    }
}
