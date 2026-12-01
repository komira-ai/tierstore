//! The epoch of the machine's boot: the word that tells a table of tree numbers, and a handle, of
//! this boot's mount from one of an earlier boot's (`docs/design/virtual-build-fs.md` section 7.5).
//! A reboot takes the NFS mount with it, so a table of an earlier boot belongs to a mount no
//! client holds; a restart of the server keeps the boot, and so the table and the handles. The
//! boot's identity comes from [`BootSource`].

use super::error::NfsError;
use crate::server::boot_source::BootSource;

/// The epoch of the boot `source` names: a hash of its identity that is never 0 (0 is the epoch
/// of a table that has none).
///
/// # Errors
/// [`NfsError::Boot`]: the identity could not be read, or is empty.
pub(super) fn epoch(source: &BootSource) -> Result<u32, NfsError> {
    let id = source.identity().map_err(NfsError::Boot)?;
    Ok(epoch_of(&id))
}

/// The 32-bit FNV-1a hash of `id`, and 1 where that is 0.
fn epoch_of(id: &str) -> u32 {
    let hash = id.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    hash.max(1)
}

#[cfg(test)]
#[path = "boot_tests.rs"]
mod tests;
