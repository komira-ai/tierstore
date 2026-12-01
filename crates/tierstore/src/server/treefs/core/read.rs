//! Requests by inode (`docs/design/virtual-build-fs.md` section 6): for a frontend whose protocol
//! has no open and no release, as NFS has none. [`Core::parent`] gives the inode of a parent and
//! [`Core::readdir_after`] lists a directory from the last inode a client saw. The bytes of a file
//! are the session's (`core/served.rs`). FUSE's opens and handles are in `core.rs` and
//! `core/adopt.rs`.

use super::{Core, DirItem, Entry, Errno, TREE_TTL, ino};

impl Core {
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
    /// last inode a client saw is its place in the listing, whatever the entries were then.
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
#[path = "read_tests.rs"]
mod tests;
