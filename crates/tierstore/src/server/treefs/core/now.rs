//! The opens that are answered now, on the reader that read them (`node_fs.rs`, `fetches.rs`): the
//! open of a file of a tree in memory. The core calls no cache to open a file of a tree it has a
//! session of (a file of a tree served from the read path is a handle that names the tree's
//! session, a file of no bytes reads nothing, `Core::file_handle`), so the opens that are parked
//! and made by [`Core::open_from`] on a thread of the fetches are the open of a file of a tree
//! that is not in memory, and the open of a file of a tree this process takes over into
//! its read path (`core/served.rs`): reading the tree, or taking it over, may ask the node's cache,
//! and no reader waits on that.
//!
//! The open is the one [`Core::open`] makes: the same handle.

use super::super::ino;
use super::{Core, Errno};

impl Core {
    /// The open of `ino`, for writing if `writing`, where it is answered with no request of the
    /// node's cache (module docs); none where it is not, which [`Core::open_from`] then makes.
    pub(in crate::server::treefs) fn open_now(
        &self,
        ino: u64,
        writing: bool,
    ) -> Option<Result<u64, Errno>> {
        if writing {
            return Some(Err(Errno::RoFs));
        }
        let (number, index) = ino::split(ino);
        if number == 0 || ino::is_placed_dir(ino) {
            return Some(Err(Errno::IsDir));
        }
        // A tree that is not in memory is read first, which may ask the node's cache.
        let loaded = self.in_memory(number)?;
        // A file of a tree this process takes over first is opened on a thread of the fetches.
        if self.takes_over(&loaded, index) {
            return None;
        }
        let opened = self.file_handle(&loaded, (number, index), ino, false);
        #[cfg(test)]
        if opened.is_ok() {
            self.note("open");
        }
        Some(opened.map(|handle| self.new_handle(handle)))
    }

    /// Whether a read of the handle `fh` must first make the open again, which may read the tree
    /// into memory: a handle an earlier process gave out that no read made again yet
    /// (`core/adopt.rs`).
    pub(in crate::server::treefs) fn read_reopens(&self, fh: u64) -> bool {
        !self.handles.contains(fh) && self.foreign(fh)
    }
}

#[cfg(test)]
#[path = "now_tests.rs"]
mod tests;
