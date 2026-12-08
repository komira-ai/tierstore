//! The core in a process that took a connection over (`docs/design/virtual-build-fs.md` section
//! 7.1): the backing ids an earlier release registered on the connection, and the requests that
//! name file handles the process before gave out.
//!
//! The kernel keeps a file handle for as long as an open file lives, whichever process gave it. A
//! read or a release then arrives for a handle this core never made. Its number says so
//! (`handle`), and its inode says which file it was an open of (`ino.rs`), so the open is made
//! again on the first read that names it: an open of the tree's session if the file's tree is
//! served from the read path (`core/served.rs`; the frontend then reads it through the session),
//! else a cached open. A release of one that no read made again has nothing to end.

use super::super::backing::{Adopted, Guard, Saved};
use super::super::handle;
use super::{Core, Errno, Handle};
use crate::server::local_cache::opens::Source;
use crate::server::read_buffers::ReadBuffer;
use crate::tree_manifest::EntryKind;
use std::path::Path;

impl Core {
    /// Answers the opens of the blobs of `saved` (the lines of the file at `path`, which the
    /// process before kept) with the backing ids an earlier release registered for them, from now
    /// on; `wrap` makes the frontend's handle on an id. For a connection whose `INIT` an earlier
    /// release answered with passthrough; called once, before the first request is read.
    pub(in crate::server::treefs) fn adopt_backing(
        &self,
        path: &Path,
        saved: &[Saved],
        wrap: &dyn Fn(u32) -> Guard,
    ) {
        // Once only: a second call (a hand-over that did not complete) finds the ids it has.
        let _ = self.adopted.get_or_init(|| Adopted::new(path, saved, wrap));
    }

    /// The blobs answered with an id of an earlier release.
    #[cfg(test)]
    pub(in crate::server::treefs) fn adopted_ids(&self) -> usize {
        self.adopted.get().map_or(0, Adopted::len)
    }

    /// Whether `fh` was given out by a process before this one.
    pub(super) fn foreign(&self, fh: u64) -> bool {
        handle::generation_of(fh) != self.settings.generation
    }

    /// [`Core::read`] of the open `fh` of the file `ino`. A handle that an earlier process gave
    /// out is made again here ([`Core::adopt_open`]) on the first read: the page cache of the
    /// kernel is kept, and a read it misses reaches this process. A handle made again as an open
    /// of a served tree's session is read through the session by the frontend, not here.
    ///
    /// # Errors
    /// As [`Core::read`]; and those of an open for the handle that is made again, but that a read
    /// is never answered `ENOENT` or `ESTALE`: a handle whose tree is gone (its placement ended
    /// while the process was replaced) is `EIO`, said on stderr, as a read of an open file that
    /// fails; and so is a handle of a file of a tree read lazily that this process was not told of
    /// (`core/lazy.rs`): the kernel looks no path up again for an open file, so its reads fail
    /// until a lookup of the file's path tells this process of it.
    pub(in crate::server::treefs) fn read_open(
        &self,
        ino: u64,
        fh: u64,
        offset: u64,
        size: u32,
    ) -> Result<ReadBuffer, Errno> {
        self.adopt_open(ino, fh, offset)?;
        self.read(fh, offset, size)
    }

    /// Makes the open `fh` of the file `ino` again if an earlier process gave it out and no read
    /// made it again yet (`Core::read_reopens`), as [`Core::read_open`] does, and has the kernel
    /// drop what it kept of the file unless this process vouches for it (`pages.rs`); nothing for
    /// any other handle.
    ///
    /// # Errors
    /// Those of an open for the handle that is made again, but that it is never `ENOENT` or
    /// `ESTALE`: a handle whose tree is gone (its placement ended while the process was replaced),
    /// or of a file of a tree read lazily that this process was not told of, is `EIO`, said on
    /// stderr, as a read of an open file that fails. An `EIO` has the kernel drop the file.
    pub(in crate::server::treefs) fn adopt_open(
        &self,
        ino: u64,
        fh: u64,
        offset: u64,
    ) -> Result<(), Errno> {
        if self.handles.contains(fh) || !self.foreign(fh) {
            return Ok(());
        }
        let handle = self.reopen(ino).map_err(|error| match error {
            Errno::NoEnt => {
                let why =
                    "the file was opened by the process before this one, and its tree is gone";
                self.unreadable(ino, offset, why)
            }
            Errno::Stale => {
                let why = "the file was opened by the process before this one, in a tree read \
                           lazily, and no lookup of its path has reached this process since";
                self.unreadable(ino, offset, why)
            }
            Errno::Io => {
                // A fill that failed or was refused: what the kernel kept of the file is not
                // vouched for (`pages.rs`); the fill's failure is said where it is recorded.
                let _ = self.pages.doubt(ino);
                Errno::Io
            }
            error => error,
        })?;
        self.handles.insert_if_absent(fh, handle);
        // The pages the kernel kept of the file were read from the process before, which this one
        // does not vouch for (`pages.rs`).
        self.pages.distrust(ino);
        Ok(())
    }

    /// The open of the file `ino`, as an open of it would make it: of its tree's session if the
    /// tree is served from the read path (opened if it is not), of the read path's entry of its
    /// bytes in a tree of folder records, else a cached open.
    fn reopen(&self, ino: u64) -> Result<Handle, Errno> {
        let (loaded, number, entry) = self.entry_at(ino)?;
        // A file of a tree of folder records: read from the read path (`core/lazy.rs`).
        if let Some(lazy) = loaded.tree.lazily() {
            // A read of a handle of the process before: not an open, not counted.
            return self.lazy_open(lazy, ino, &entry, (self.now(), &mut Source::Cached));
        }
        #[cfg(target_os = "linux")]
        if let Some(served) = self.served(&loaded, entry.index, ino)? {
            return Ok(Handle::Served(served));
        }
        match &entry.kind {
            EntryKind::File { size: 0, .. } => Ok(Handle::Empty),
            EntryKind::File {
                digest,
                size,
                source,
                ..
            } => Ok(Handle::Cached {
                bytes: self.blob(
                    (&loaded, number),
                    &entry,
                    (digest, *size, source.as_ref()),
                    // A read of a handle of the process before: not an open, not counted.
                    (self.now(), &mut Source::Cached),
                )?,
                ino,
            }),
            _ => Err(Errno::Inval),
        }
    }
}

#[cfg(test)]
#[path = "adopt_tests.rs"]
mod tests;
