//! The core in a process that took a connection over (`docs/design/virtual-build-fs.md` section
//! 7.1): the requests that name file handles the process before gave out.
//!
//! The kernel keeps a file handle for as long as an open file lives, whichever process gave it. A
//! read or a release then arrives for a handle this core never made. Its number says so
//! (`handle`), and its inode says which file it was an open of (`ino.rs`), so the open is made
//! again on the first read that names it ([`Core::reopen_foreign`]): a handle that names the
//! tree's session if the tree has one or is taken over into this process's read path
//! (`core/served.rs`), and `EIO` if it has none, as an open of the file now would be. A release
//! of a handle that no read made again has nothing to end.

use super::super::handle;
use super::super::ino;
use super::{Core, Errno};

impl Core {
    /// Whether `fh` was given out by a process before this one.
    pub(super) fn foreign(&self, fh: u64) -> bool {
        handle::generation_of(fh) != self.settings.generation
    }

    /// Makes the open of the file `ino` again as the handle `fh`, if an earlier process gave `fh`
    /// out and no read made it again yet: the handle of an open of the file now, so that the page
    /// cache of the kernel is kept and a read it misses reaches this process. Nothing is done for
    /// a handle of this process, or one made again.
    ///
    /// # Errors
    /// Those of an open of the file, but that a read is never answered `ENOENT`: a handle whose
    /// tree is gone (its placement ended while the process was replaced) is `EIO`, said on
    /// stderr, as a read of an open file that fails. A file of a tree with no session is `EIO`.
    pub(in crate::server::treefs) fn reopen_foreign(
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
                let why = "the file was opened by the process before this one, and its tree is \
                           gone";
                self.unreadable(ino, offset, why)
            }
            error => error,
        })?;
        self.handles.insert_if_absent(fh, handle);
        Ok(())
    }

    /// The handle of the open of the file `ino`, as an open of it would make it.
    fn reopen(&self, ino: u64) -> Result<super::Handle, Errno> {
        let (number, index) = ino::split(ino);
        let loaded = self.tree(number)?;
        self.file_handle(&loaded, (number, index), ino, true)
    }
}

#[cfg(test)]
#[path = "adopt_tests.rs"]
mod tests;
