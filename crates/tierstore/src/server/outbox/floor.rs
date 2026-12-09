//! The floor of an outbox (`docs/stored-formats.md`, "Outbox floor file"): a sequence number
//! below which every record has passed (`docs/design/ack-levels.md` 5.2: its copy was made or
//! found the same, a delete cancelled it, or its upstream delete was acknowledged). It is how a
//! passing is written (6.4): a replay drops the records below it, so a restart copies again only
//! the records at or above it.
//!
//! It also decides when a lane file may be removed: only once every record in it is below the
//! floor that is on the disk. A removed file can then hold no record that a replay would need to
//! order against one it still finds: every record of a key that a later replay copies is at or
//! above the floor, and so are the key's later records, whose files are therefore still there.
//!
//! The file is `floor` in the outbox directory, replaced whole by a rename
//! ([`super::files::LaneFiles::write_floor`]). Version 1, little-endian: the magic `TSOF`, the
//! version (u8, 1), the floor (u64) and the CRC32C of the bytes before it (u32). A later version
//! may add fields between the floor and the CRC: a reader takes the floor and passes over them.

/// The magic of the floor file.
const MAGIC: [u8; 4] = *b"TSOF";
/// The version this release writes.
const VERSION: u8 = 1;
/// The bytes of a floor file of version 1.
const V1_BYTES: usize = 4 + 1 + 8 + 4;

/// Why a floor file does not read: a start refuses to go on, since a floor lower than the one
/// written could bring back records whose later records were removed with their files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum FloorError {
    /// The file is shorter than a floor of version 1, or does not start with the magic.
    #[error("the outbox's floor file is not a floor file")]
    NotAFloor,
    /// The CRC does not match.
    #[error("the outbox's floor file does not match its CRC32C")]
    Crc,
}

/// The bytes of the floor file that says every record below `floor` has passed.
pub(crate) fn encode(floor: u64) -> Vec<u8> {
    if !super::BUILT {
        return Vec::new();
    }
    let mut b = Vec::with_capacity(V1_BYTES);
    b.extend_from_slice(&MAGIC);
    b.push(VERSION);
    b.extend_from_slice(&floor.to_le_bytes());
    let crc = crc32c::crc32c(&b);
    b.extend_from_slice(&crc.to_le_bytes());
    b
}

/// The floor the bytes of a floor file give.
pub(crate) fn decode(bytes: &[u8]) -> Result<u64, FloorError> {
    if !super::BUILT || bytes.len() < V1_BYTES || bytes[..4] != MAGIC {
        return Err(FloorError::NotAFloor);
    }
    let (covered, crc) = bytes.split_at(bytes.len() - 4);
    let crc = u32::from_le_bytes([crc[0], crc[1], crc[2], crc[3]]);
    if crc32c::crc32c(covered) != crc {
        return Err(FloorError::Crc);
    }
    let mut floor = [0; 8];
    floor.copy_from_slice(&bytes[5..13]);
    Ok(u64::from_le_bytes(floor))
}
