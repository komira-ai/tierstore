//! Reading a file of a placement: its bytes are `size` bytes of a pack, from an offset, and they
//! are read through the cache's own read of the pack's key ([`Backend::open_read`]), the read the
//! S3 front makes of any object: from `obj/` for a pack the cache holds, or fills as the bytes
//! pass, and through the fetch engine for a pack too large for `obj/`. Nothing is kept for the
//! file: the cache keeps what its own read keeps of the pack.
//!
//! The S3 front reads a file by placement and path: [`TreeStore::open_file`] resolves the path
//! and holds the placement, and [`OpenFile::body`] reads the bytes. The bytes are hashed as they
//! stream and checked against the file's SHA-256 when the last arrives: a pack that does not hold
//! them ends the body with an error, after the bytes that were given.

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use sha2::{Digest as _, Sha256};

use super::super::LocalCache;
use super::read::{FileSpan, ReadError, Resolved};
use super::{PlacementId, ReadHold, TreeStore};
use crate::{Backend as _, Error, Mode, ReadBody, Span, TreeDigest};

/// Why a file of a placement was not opened.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    /// The path was not answered: see [`ReadError`].
    #[error(transparent)]
    Read(#[from] ReadError),
    /// The path is a directory or a symbolic link, which have no bytes to read; what it is.
    #[error("not a file")]
    NotAFile(Resolved),
}

/// A file of a placement, open for reading.
pub struct OpenFile {
    /// The file's mode.
    pub mode: Mode,
    /// Its length.
    pub size: u64,
    /// The SHA-256 of its bytes.
    pub sha256: TreeDigest,
    /// Where its bytes are in their pack; none exactly when the file is empty.
    pub span: Option<FileSpan>,
    /// The hold of the placement: it is not taken away while this is kept, or the body it gives.
    pub hold: ReadHold,
    /// The cache the pack is read through.
    cache: LocalCache,
}

impl std::fmt::Debug for OpenFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenFile")
            .field("mode", &self.mode)
            .field("size", &self.size)
            .field("sha256", &self.sha256)
            .field("span", &self.span)
            .field("hold", &self.hold)
            .finish_non_exhaustive()
    }
}

impl TreeStore {
    /// The file `path` of the placement `id`, open for reading: the placement is held from before
    /// the path is resolved.
    ///
    /// # Errors
    /// [`FetchError::Read`] with [`ReadError::NoPlacement`] for a placement that is not alive (and
    /// the other [`ReadError`]s for the path), and [`FetchError::NotAFile`] for a directory or a
    /// link.
    pub fn open_file(&self, id: &PlacementId, path: &str) -> Result<OpenFile, FetchError> {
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
        Ok(OpenFile {
            mode,
            size,
            sha256,
            span,
            hold,
            cache: self.shared.cache.clone(),
        })
    }
}

impl OpenFile {
    /// The `len` bytes of the file from `start`, as the chunks they are read in. The file's whole
    /// range of its pack is read and hashed, whatever part of it is asked for, and the body ends
    /// with an error, after the bytes asked for, if the pack gave fewer or more bytes than the
    /// file has or they do not hash to its SHA-256. The placement is held until the body is
    /// dropped. A file with no bytes gives an empty body.
    ///
    /// # Errors
    /// What the cache's read of the pack's key gives when it is opened: the pack is not there, the
    /// upstream or the engine does not answer.
    pub async fn body(self, start: u64, len: u64) -> Result<ReadBody, Error> {
        let Some(span) = self.span else {
            return Ok(stream::empty().boxed());
        };
        let last = span.offset.saturating_add(self.size.saturating_sub(1));
        let want = Span::From {
            first: span.offset,
            last: Some(last),
        };
        let opened = self.cache.open_read(&span.pack, Some(want)).await?;
        let file = (self.size, self.sha256);
        let pack = (span.pack, span.offset);
        Ok(verified(opened.body, file, (start, len), pack, self.hold))
    }
}

/// The bytes `window` (from, and how many) of the file `file` (its length and SHA-256) that
/// `chunks` gives, which are all of the file's range of `pack` (its key and the file's offset in
/// it), as the chunks they come in: each is hashed, those of the window are given on, and the end
/// of `chunks` is the end of the body or the error that the bytes are not the file's. A chunk that
/// fails ends the body with its error. The body holds `hold` until it is dropped.
pub(super) fn verified(
    chunks: ReadBody,
    file: (u64, TreeDigest),
    window: (u64, u64),
    pack: (String, u64),
    hold: ReadHold,
) -> ReadBody {
    let reading = Reading {
        chunks,
        hasher: Sha256::new(),
        seen: 0,
        window: (window.0, window.0.saturating_add(window.1)),
        file,
        pack,
        _hold: hold,
    };
    stream::try_unfold(reading, Reading::next).boxed()
}

/// The read of a file's range of its pack: what is hashed and what is given on.
struct Reading {
    /// The pack's bytes from the file's offset, to its end.
    chunks: ReadBody,
    /// The hash of the bytes the pack has given.
    hasher: Sha256,
    /// How many bytes the pack has given.
    seen: u64,
    /// The bytes of the file to give on: from, and to (not included).
    window: (u64, u64),
    /// The file's length and SHA-256.
    file: (u64, TreeDigest),
    /// The pack's key and the file's offset in it, for what is said of a failure.
    pack: (String, u64),
    /// The hold of the placement, kept until the body is dropped.
    _hold: ReadHold,
}

impl Reading {
    /// The next bytes of the window, or the end of the body: an error if the pack's bytes are not
    /// the file's.
    async fn next(mut self) -> Result<Option<(Bytes, Self)>, Error> {
        loop {
            let Some(chunk) = self.chunks.next().await else {
                return self.end().map(|()| None);
            };
            let chunk = chunk?;
            let at = self.seen;
            self.seen += chunk.len() as u64;
            self.hasher.update(&chunk);
            let (from, to) = (self.window.0.max(at), self.window.1.min(self.seen));
            if from < to {
                // Both ends are within the chunk, which memory holds.
                let (lo, hi) = (from - at, to - at);
                let piece = chunk.slice(lo as usize..hi as usize);
                return Ok(Some((piece, self)));
            }
        }
    }

    /// Whether the bytes the pack gave are the file.
    fn end(self) -> Result<(), Error> {
        let (size, sha256) = self.file;
        let (pack, offset) = &self.pack;
        if self.seen != size {
            return Err(Error::Other(format!(
                "the pack {pack} gave {} bytes from {offset} for a file of {size}",
                self.seen
            )));
        }
        if TreeDigest::from_bytes(self.hasher.finalize().into()) != sha256 {
            return Err(Error::Other(format!(
                "the {size} bytes of the pack {pack} from {offset} do not hash to {sha256}"
            )));
        }
        Ok(())
    }
}
