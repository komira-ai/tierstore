//! The disk image step 7 of the check attaches at the mount point (`check::covered`): an empty FAT12
//! volume of [`SECTORS`] sectors, written as a plain file by the check itself and attached with
//! `hdiutil attach -imagekey diskimage-class=CRawDiskImage`.
//!
//! The check does not make it with `hdiutil create -fs`: a farm Mac job's sandbox refuses that
//! (`hdiutil: create failed - Operation not permitted`), while it lets the job attach an image that
//! is already there at a directory below its run directory. Writing the volume's bytes is plain
//! file I/O, which the job may do; the bytes are those a FAT formatter writes for an empty volume
//! (the boot sector with its BIOS parameter block, two file allocation tables and the root
//! directory holding the volume's label), so macOS mounts it as `msdos`, a file system that is not
//! tierstore's. The rest of the volume, its data area, is zeros.

/// The bytes of a sector.
const SECTOR: u16 = 512;

/// The sectors of the volume: 1 MiB.
const SECTORS: u16 = 2048;

/// The sectors of a cluster.
const PER_CLUSTER: u8 = 4;

/// The sectors before the first file allocation table: the boot sector.
const RESERVED: u16 = 1;

/// The file allocation tables, and the sectors of each.
const FATS: u8 = 2;
const FAT_SECTORS: u16 = 2;

/// The entries of the root directory, 32 bytes each.
const ROOT_ENTRIES: u16 = 512;

/// The media descriptor of a fixed disk.
const MEDIA: u8 = 0xF8;

/// The volume's serial number: fixed, so the image is the same in every run.
const SERIAL: u32 = 0x4D43_0007;

/// The volume's label, as the boot sector and the root directory hold it: 11 bytes, padded with
/// spaces.
const LABEL: &[u8; 11] = b"MACCHECK   ";

/// The image: an empty FAT12 volume labelled [`LABEL`], [`SECTORS`] sectors of [`SECTOR`] bytes.
pub(crate) fn fat12() -> Vec<u8> {
    let mut image = vec![0u8; bytes(SECTORS)];
    boot_sector(&mut image[..bytes(1)]);
    for fat in 0..u16::from(FATS) {
        let at = bytes(RESERVED + fat * FAT_SECTORS);
        // The first two entries: the media descriptor, then end of chain (0xFF8 and 0xFFF, packed
        // as FAT12 packs two entries in three bytes).
        image[at..at + 3].copy_from_slice(&[MEDIA, 0xFF, 0xFF]);
    }
    let root = bytes(RESERVED + u16::from(FATS) * FAT_SECTORS);
    image[root..root + 11].copy_from_slice(LABEL);
    // The entry's attribute: a volume label.
    image[root + 11] = 0x08;
    image
}

/// The bytes of `sectors` sectors.
fn bytes(sectors: u16) -> usize {
    usize::from(sectors) * usize::from(SECTOR)
}

/// Writes the boot sector of the volume into `sector`.
fn boot_sector(sector: &mut [u8]) {
    let mut put = |at: usize, bytes: &[u8]| sector[at..at + bytes.len()].copy_from_slice(bytes);
    // A jump over the parameter block, and the name of the system that formatted it.
    put(0, &[0xEB, 0x3C, 0x90]);
    put(3, b"MSDOS5.0");
    // The BIOS parameter block.
    put(11, &SECTOR.to_le_bytes());
    put(13, &[PER_CLUSTER]);
    put(14, &RESERVED.to_le_bytes());
    put(16, &[FATS]);
    put(17, &ROOT_ENTRIES.to_le_bytes());
    put(19, &SECTORS.to_le_bytes());
    put(21, &[MEDIA]);
    put(22, &FAT_SECTORS.to_le_bytes());
    // Sectors per track and heads, which a disk image does not have but a formatter writes.
    put(24, &32u16.to_le_bytes());
    put(26, &2u16.to_le_bytes());
    // The extended parameter block: a fixed disk, its serial number, label and file system kind.
    put(36, &[0x80, 0x00, 0x29]);
    put(39, &SERIAL.to_le_bytes());
    put(43, LABEL);
    put(54, b"FAT12   ");
    put(510, &[0x55, 0xAA]);
}

#[cfg(test)]
#[path = "image_tests.rs"]
mod tests;
