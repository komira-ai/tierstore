//! Making a file of a placement readable: the span of the cached pack that holds its bytes, filled
//! from the upstream first if the cache does not hold it. The S3 front reads a file by placement
//! and path ([`TreeStore::open_file`]), which resolves the path and makes its span readable with
//! [`TreeStore::fetch_span`]; a caller that already knows a file's span calls the second alone.
//! A span is given only once this process has seen its bytes hash to the file's digest (it
//! filled them, or hashed them from the disk at this first ask); one that does not is dropped and
//! filled again, never served.

use super::super::{PartsWant, RangeError, RangePart, RangeWant, Span, SpanError};
use super::read::{FileSpan, ReadError, Resolved};
use super::{PlacementId, ReadHold, TreeStore};
use crate::{Mode, TreeDigest};

/// Why a file of a placement was not made readable.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    /// The path was not answered: see [`ReadError`].
    #[error(transparent)]
    Read(#[from] ReadError),
    /// The path is a directory or a symbolic link, which have no bytes to read; what it is.
    #[error("not a file")]
    NotAFile(Resolved),
    /// The cache could not fill the range from the upstream: see [`RangeError`].
    #[error("fill: {0}")]
    Fill(#[from] RangeError),
    /// The range was filled, and was gone from the cache when it was looked for (evicted, or
    /// replaced by a write through the cache, in between).
    #[error("the filled range is no longer in the cache")]
    Lost,
    /// The span the cache held, or filled again after it did not hash to the file's digest, does
    /// not hash to it or could not be read: see [`SpanError`]. Nothing of it is served.
    #[error("span: {0}")]
    Span(#[from] SpanError),
}

/// A file of a placement, readable: its bytes are `size` bytes of `span`'s file from its offset.
#[derive(Debug)]
pub struct OpenFile {
    /// The file's mode.
    pub mode: Mode,
    /// Its length.
    pub size: u64,
    /// The SHA-256 of its bytes.
    pub sha256: TreeDigest,
    /// Where its bytes are in the cache; none exactly when the file is empty.
    pub span: Option<Span>,
    /// The hold of the placement: it is not taken away while this is kept.
    pub hold: ReadHold,
}

impl TreeStore {
    /// The file `path` of the placement `id`, with its bytes in the cache: the placement is held
    /// from before the path is resolved, and the span is filled if the cache does not hold it.
    ///
    /// # Errors
    /// [`FetchError::Read`] with [`ReadError::NoPlacement`] for a placement that is not alive (and
    /// the other [`ReadError`]s for the path), [`FetchError::NotAFile`] for a directory or a link,
    /// and what [`fetch_span`](Self::fetch_span) gives.
    pub async fn open_file(&self, id: &PlacementId, path: &str) -> Result<OpenFile, FetchError> {
        let hold = self
            .open_read(id)
            .map_err(|_| FetchError::Read(ReadError::NoPlacement))?;
        let resolved = self.resolve(id, path)?;
        let Resolved::File {
            mode,
            size,
            sha256,
            span,
        } = resolved
        else {
            return Err(FetchError::NotAFile(resolved));
        };
        let span = match span {
            Some(span) => Some(self.fetch_span(&span, size, &sha256).await?),
            None => None,
        };
        Ok(OpenFile {
            mode,
            size,
            sha256,
            span,
            hold,
        })
    }

    /// Where the `size` bytes (above 0) at `span` are in the cache, filled from the upstream and
    /// checked against `sha256` first if the cache does not hold them. A span the cache holds and
    /// this process has not seen hash to `sha256` is hashed first ([`LocalCache::check_span`]);
    /// one that does not match is dropped and filled again, its pack pinned again for the trees
    /// that hold it, and its fill hashed from the disk before it is given.
    ///
    /// # Errors
    /// [`FetchError::Fill`] if the fill failed, [`FetchError::Lost`] if the range was gone from
    /// the cache once filled, [`FetchError::Span`] if the span could not be read or did not hash
    /// to `sha256` once filled again.
    ///
    /// [`LocalCache::check_span`]: super::super::LocalCache::check_span
    pub async fn fetch_span(
        &self,
        span: &FileSpan,
        size: u64,
        sha256: &TreeDigest,
    ) -> Result<Span, FetchError> {
        let cache = &self.shared.cache;
        let hex = sha256.to_string();
        let range = (span.offset, size);
        let dropped = match cache.check_span(&span.pack, range, &hex).await {
            Ok(Some(held)) => return Ok(held),
            Ok(None) => false,
            Err(SpanError::Mismatch) => true,
            Err(other) => return Err(other.into()),
        };
        let want = RangeWant {
            pack: &span.pack,
            known: None,
            offset: span.offset,
            len: size,
            sha256: &hex,
        };
        cache.fill_range(&want).await?;
        let held = if dropped {
            cache.hash_span(&span.pack, range, &hex).await?
        } else {
            cache.check_span(&span.pack, range, &hex).await?
        };
        let held = held.ok_or(FetchError::Lost)?;
        if dropped {
            self.shared.pin_pack(&span.pack);
        }
        Ok(held)
    }

    /// Fills the `parts` of `pack`, each `(offset, size above 0, SHA-256)`, in one read from the
    /// first part's start to the last part's end, each part checked against its digest and kept
    /// if it holds; the bytes between the parts are read and not kept. An open of a file whose
    /// span is one of the parts, while this runs, waits for it and then finds the span held.
    ///
    /// # Errors
    /// [`FetchError::Fill`] if not every part was kept (those that were stay kept).
    pub async fn fetch_parts(
        &self,
        pack: &str,
        parts: &[(u64, u64, TreeDigest)],
    ) -> Result<(), FetchError> {
        let hexes: Vec<String> = parts.iter().map(|(_, _, sha)| sha.to_string()).collect();
        let parts: Vec<RangePart<'_>> = parts
            .iter()
            .zip(&hexes)
            .map(|((offset, len, _), sha256)| RangePart {
                offset: *offset,
                len: *len,
                sha256,
            })
            .collect();
        let want = PartsWant {
            pack,
            known: None,
            parts: &parts,
        };
        Ok(self.shared.cache.fill_parts(&want).await?)
    }

    /// Whether the `size` bytes (above 0) at `offset` of `pack` are in the cache.
    #[must_use]
    pub fn span_held(&self, pack: &str, offset: u64, size: u64) -> bool {
        self.shared.cache.span_of(pack, offset, size).is_some()
    }

    /// The file of the cache that holds the `size` bytes (above 0) at `offset` of `pack`, and
    /// where they start in it, if the cache holds them now, counted as used: what
    /// [`TreeStore::fetch_span`] answers for a span held, with nothing filled and nothing waited
    /// for.
    #[must_use]
    pub(in crate::server) fn held_span(&self, pack: &str, offset: u64, size: u64) -> Option<Span> {
        self.shared.cache.checked_span(pack, offset, size)
    }
}
