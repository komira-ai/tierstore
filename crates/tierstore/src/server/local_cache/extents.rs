//! Cache entries by extents: an object of which only some ranges are in the cache, the S3 front's
//! partial entries of the objects it reads by ranges (`docs/design/hot-tier-at-store-speed.md`,
//! section 8).
//!
//! An entry by extents is a sparse file of the object's full size, with a sidecar that lists the
//! ranges that are filled (module `files` has the layout of the directory `extents-v1`). It is no
//! object of the cache's index: `Index::get` never answers for it, so a read of the key by the
//! ordinary paths finds no entry and cannot be given a hole.
//!
//! - The S3 front's range reads make the entries, checked by the object's size and tag (module
//!   `front`): a range that misses is teed into the entry, the cells around it are filled after
//!   the answer, and a read whose first byte the entry holds is served from it, the rest (if any)
//!   from the upstream. The fills of cells take a permit of the pool of
//!   `fill_socket_concurrency` (waited for up to `fill_socket_wait`) and never one of
//!   `max_concurrent_fills`.
//! - An ordinary ranged read of the key is served from the entry if the range is held (and
//!   no `revalidate_after` is set for the key); the entry is never read for a range it does not
//!   hold.
//! - An entry that is filled whole is moved into `obj/` under the same name, as an ordinary
//!   object: the file is hashed once, hard-linked and its name in `extents-v1/` removed.
//! - The entries count, by the bytes they have filled, in the cache's bytes: in the budget, in
//!   the critical mark of a fill and in the eviction pass, which removes the least recently used
//!   of whole objects and entries together, and skips one a fill writes to. An entry that a write
//!   or a delete through the cache says is gone is removed.
//! - At start the directory is scanned: an entry whose file has not the size its sidecar says,
//!   has no range, or is whole in `obj/` too is removed, and the rest is read back with its
//!   ranges. A start that loads the saved index (`saved_index`) reads none of them: an entry it
//!   loads takes the ranges its sidecar says at its first use, before any of them is served or
//!   filled (`loaded`). A read-only cache reads none: the holder of the lock owns the directory.
//! - A mounted tree is read through the read path (`packs-v2/`), never from this directory: an
//!   entry a release before made of the ranges of a pack is an entry like any other, served to a
//!   ranged read of the pack's key (the S3 front's read of a placed tree's file is one, whose
//!   bytes are checked against the file's digest) and evicted.
//!
//! What a power cut can leave: the cache does not sync, so a sidecar may list a range whose
//! bytes did not reach the disk. The data is written before the sidecar, so a crash of the
//! process cannot. An entry that has no range at the end of its last fill is removed.

mod counts;
mod error;
pub(super) mod files;
mod fill;
mod front;
pub(super) mod map;
mod read;
pub(super) mod table;

#[cfg(test)]
mod files_tests;
#[cfg(test)]
mod map_tests;
#[cfg(test)]
mod read_tests;
#[cfg(test)]
mod table_tests;
#[cfg(test)]
mod testing;

pub(super) use fill::ExtentState;
pub(super) use front::RangeTee;
pub(super) use read::{build_index, scan};
pub(super) use table::ExtentTable;
