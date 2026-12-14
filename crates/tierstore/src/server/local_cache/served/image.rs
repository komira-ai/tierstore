//! The image of a tree's list (`served.rs`): the sealed file it is mapped from, and why it could
//! not be opened.

use std::io::Write as _;

use rustix::fs::{MemfdFlags, SealFlags};
use tierstore_list::TreeListL2;
use tierstore_tree::TreeError;

use super::ServeError;

/// The bytes `list` holds, in a sealed memfd: the file the tree's image is mapped from. Sealed
/// against writes, shrinking and growing, so its mapping never faults.
pub(super) fn image_file(list: &TreeListL2<Vec<u8>>) -> std::io::Result<std::fs::File> {
    let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
    let fd = rustix::fs::memfd_create("tierstore-tree-list", flags)?;
    let mut file = std::fs::File::from(fd);
    file.write_all(list.bytes())?;
    let seals = SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL;
    rustix::fs::fcntl_add_seals(&file, seals)?;
    Ok(file)
}

/// Why the image of a tree's list could not be opened (`error`): the file could not be read or
/// mapped ([`ServeError::Image`], which may pass), or the list is not an image of the tree
/// ([`ServeError::List`]).
pub(super) fn image_error(error: TreeError) -> ServeError {
    match error {
        TreeError::Io { .. } => ServeError::Image(error.to_string()),
        other => ServeError::List(other.to_string()),
    }
}
