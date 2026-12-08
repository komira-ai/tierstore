//! Reads by inode (`docs/design/virtual-build-fs.md` section 6): for a frontend whose protocol has
//! no open and no release, as NFS has none. [`Core::blob_file`] gives a file's blob as the cache
//! file, filled first if the cache does not hold it, and keeps nothing open: no handle; the
//! frontend keeps the descriptor as long as it likes and reads it with [`read_file`].
//! [`Core::readdir_after`] lists a directory from the last inode a client saw. FUSE's opens and
//! handles stay in `core.rs` and `core/adopt.rs`.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt as _;
use std::sync::Arc;

#[cfg(any(target_os = "linux", test))]
use crate::server::read_buffers::ReadBuffer;
use crate::tree_manifest::EntryKind;

use super::opens::Timing;
use super::{Core, DirItem, Entry, Errno, TREE_TTL, ino};

/// The bytes of a file of a tree: `size` bytes of `file` from `base`. The file is the cache file
/// of the blob, from 0, or the file of the pack the file is a span of, from the span's offset.
#[derive(Debug)]
pub(in crate::server::treefs) struct FileBytes {
    /// The file that holds the bytes, shared by every handle of it (`core/blob.rs`).
    pub file: Arc<File>,
    /// Where the first byte is in it.
    pub base: u64,
    /// How many bytes there are.
    pub size: u64,
}

impl FileBytes {
    /// The whole of `file`, the cache file of a blob of `size` bytes.
    pub(in crate::server::treefs) fn whole(file: Arc<File>, size: u64) -> Self {
        Self {
            file,
            base: 0,
            size,
        }
    }

    /// Reads up to `size` bytes at `offset`; fewer at the end, none past it. The read names its
    /// offset (`pread`): the handles that share the descriptor share no position in it.
    ///
    /// # Errors
    /// What the system said of a read that fails, and `UnexpectedEof` where the file that holds
    /// the bytes ends before them.
    pub(in crate::server::treefs) fn read(&self, offset: u64, size: usize) -> io::Result<Vec<u8>> {
        read_file(
            &self.file,
            self.base.saturating_add(offset),
            self.wanted(offset, size),
        )
    }

    /// [`FileBytes::read`] into `into`, a buffer of the pool, which holds the bytes read: a
    /// buffer read into before is written over with no allocation.
    ///
    /// # Errors
    /// As [`FileBytes::read`].
    #[cfg(any(target_os = "linux", test))]
    pub(in crate::server::treefs) fn read_into(
        &self,
        offset: u64,
        size: usize,
        into: &mut ReadBuffer,
    ) -> io::Result<()> {
        let at = self.base.saturating_add(offset);
        fill_from(&self.file, at, into.fill(self.wanted(offset, size)))
    }

    /// The bytes a read of `size` at `offset` asks for: none past the end.
    fn wanted(&self, offset: u64, size: usize) -> usize {
        // At most `size`, a `usize`.
        self.size.saturating_sub(offset).min(size as u64) as usize
    }
}

/// Reads `size` bytes of `file` at `offset`: the caller asks only for bytes the file holds.
///
/// # Errors
/// What the system said of a read that fails, and `UnexpectedEof` where the file ends first.
pub(in crate::server::treefs) fn read_file(
    file: &File,
    offset: u64,
    size: usize,
) -> io::Result<Vec<u8>> {
    let mut data = vec![0u8; size];
    fill_from(file, offset, &mut data)?;
    Ok(data)
}

/// Reads `file` at `offset` into `data` until it is full. The bytes asked for are inside the size
/// of the blob, so a file that ends first is shorter than its blob (a cache file or pack cut
/// short): it is an error, not a short read, since the kernel takes a short answer inside a
/// file's size as its end and reads the rest of its page as zeros.
///
/// # Errors
/// What the system said of a read that fails, and `UnexpectedEof` where the file ends first.
fn fill_from(file: &File, offset: u64, data: &mut [u8]) -> io::Result<()> {
    let mut have = 0;
    while have < data.len() {
        let got = file.read_at(&mut data[have..], offset + have as u64)?;
        if got == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "the file ended at {have} of the {} bytes asked for at {offset}",
                    data.len()
                ),
            ));
        }
        have += got;
    }
    Ok(())
}

impl Core {
    /// Reads up to `size` bytes at `offset` of the file `ino`; fewer at its end, none past it. A
    /// blob the cache does not hold is filled first through the cache; a fill that fails
    /// is `Errno::Io` and is recorded on the attachments of the tree, as for an open.
    ///
    /// The bytes are asked for by the manifest's size, so that a request for more than the file
    /// has allocates no more than the file has.
    ///
    /// # Errors
    /// [`Errno::IsDir`] for a directory, [`Errno::Inval`] for a link, [`Errno::NoEnt`] for an
    /// inode no tree has, [`Errno::Io`] for a blob that cannot be had or read.
    #[cfg(test)]
    pub(in crate::server::treefs) fn read_ino(
        &self,
        ino: u64,
        offset: u64,
        size: u32,
    ) -> Result<Vec<u8>, Errno> {
        use super::Kind;
        self.note("read_ino");
        let attr = self.getattr(ino)?.attr;
        match attr.kind {
            Kind::Dir => return Err(Errno::IsDir),
            Kind::Symlink => return Err(Errno::Inval),
            Kind::File => {}
        }
        let wanted = attr.size.saturating_sub(offset).min(u64::from(size));
        if wanted == 0 {
            return Ok(Vec::new());
        }
        // A file of a tree of folder records is read from the read path (`core/lazy.rs`).
        if ino::is_lazy(ino) {
            let file = self
                .lazy_file(ino, &mut self.open_begins())?
                .ok_or(Errno::Io)?;
            return self
                .fills
                .read_object(&file, offset, wanted)
                .map_err(|why| self.unreadable(ino, offset, &why));
        }
        let (bytes, _) = self
            .blob_file(ino, &mut self.open_begins())?
            .ok_or(Errno::Io)?;
        // `wanted` is at most `size`, a `u32`.
        bytes
            .read(offset, wanted as usize)
            .map_err(|error| self.unreadable(ino, offset, &error.to_string()))
    }

    /// The bytes of the file `ino` and its length, filled first through the cache if the
    /// cache does not hold them; `None` for a file of no bytes, which has no blob. A frontend
    /// that keeps descriptors open reads them with [`FileBytes::read`], and does not come back for
    /// as long as it keeps the descriptor. The fills are answered by `fs.fetch_timeout` after the
    /// `begun` of `timing`, whose `source` is set where the node is asked for the bytes
    /// (`core/opens.rs`).
    ///
    /// # Errors
    /// As [`Core::read_ino`], but for the bytes.
    pub(in crate::server::treefs) fn blob_file(
        &self,
        ino: u64,
        timing: &mut Timing,
    ) -> Result<Option<(FileBytes, u64)>, Errno> {
        #[cfg(test)]
        self.note("blob_file");
        let (loaded, number, entry) = self.entry_at(ino)?;
        let (digest, length, source) = match &entry.kind {
            EntryKind::Dir { .. } => return Err(Errno::IsDir),
            EntryKind::Symlink { .. } => return Err(Errno::Inval),
            EntryKind::File {
                digest,
                size: length,
                source,
                ..
            } => (digest, *length, source),
        };
        if length == 0 {
            return Ok(None);
        }
        let blob = (digest, length, source.as_ref());
        let opening = (timing.begun, &mut timing.source);
        let file = self.blob((&loaded, number), &entry, blob, opening)?;
        Ok(Some((file, length)))
    }

    /// The inode of the parent of `ino`: the root of the mount for itself and for `trees/`'s
    /// parent, `trees/` for the root of a tree, and for a placed tree's root the directory above
    /// its location (`core/placed.rs`).
    ///
    /// # Errors
    /// [`Errno::NoEnt`] for an inode no tree and no namespace has.
    pub(in crate::server::treefs) fn parent(&self, ino: u64) -> Result<u64, Errno> {
        #[cfg(test)]
        self.note("parent");
        let (number, index) = ino::split(ino);
        if ino::is_placed_dir(ino) {
            return self.placed_parent(ino);
        }
        if let Some(at) = self.lazy_at(ino) {
            return Ok(Self::lazy_parent(&at?));
        }
        if number == 0 {
            return match ino {
                ino::ROOT | ino::TREES => Ok(ino::ROOT),
                _ => Err(Errno::NoEnt),
            };
        }
        let loaded = self.tree(number)?;
        let entry = loaded.tree.entry(index).ok_or(Errno::NoEnt)?;
        Ok(entry.parent.map_or_else(
            || self.root_parent(&loaded.tree),
            |parent| ino::of(number, parent),
        ))
    }

    /// Gives the entries of the directory `ino` whose inode number is above `after` (0 for all),
    /// in ascending order of inode number, to `sink` until it answers false; `.` and `..` are not
    /// among them. The inode numbers of a directory's entries ascend in their order, so that the
    /// last inode a client saw is its place in the listing, whatever the entries were then. A
    /// directory of a lazy tree, whose numbers do not ascend, gives its entries in the order of
    /// their names after the one numbered `after` (`core/lazy.rs`).
    ///
    /// # Errors
    /// As [`Core::opendir`]: [`Errno::Acces`] for the namespace's directories.
    pub(in crate::server::treefs) fn readdir_after(
        &self,
        ino: u64,
        after: u64,
        sink: &mut dyn FnMut(DirItem) -> bool,
    ) -> Result<(), Errno> {
        #[cfg(test)]
        self.note("readdir_after");
        self.opendir(ino)?;
        if let Some(at) = self.lazy_at(ino) {
            return self.lazy_readdir_after(&at?, after, sink);
        }
        let (number, index) = ino::split(ino);
        let loaded = self.tree(number)?;
        let kids = loaded.tree.children(index);
        let first = kids.partition_point(|kid| ino::of(number, kid) <= after);
        let entries = kids.from(first).filter_map(|kid| loaded.tree.entry(kid));
        for entry in entries {
            let item = DirItem {
                name: entry.name.to_string(),
                entry: Entry {
                    attr: self.attr_of(number, &loaded.tree, &entry),
                    ttl: TREE_TTL,
                },
            };
            if !sink(item) {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "pooled_tests.rs"]
mod pooled_tests;
#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
