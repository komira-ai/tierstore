use super::*;

/// A little-endian 16-bit field of `bytes` at `at`.
fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

/// Asserts that the image is the size its boot sector says, and that the boot sector holds the
/// parameter block of a FAT12 volume as a formatter writes it: the jump, 512-byte sectors, 4
/// sectors a cluster, 1 reserved sector, 2 tables of 2 sectors, 512 root entries, 2048 sectors,
/// a fixed disk's media byte, the extended block's signature, serial, label and kind, and the
/// boot signature at its end.
#[test]
fn the_boot_sector_describes_a_fat12_volume_of_the_images_size() {
    let image = fat12();
    assert_eq!(image.len(), 2048 * 512);
    assert_eq!(
        image.len(),
        usize::from(u16_at(&image, 19)) * usize::from(u16_at(&image, 11))
    );
    assert_eq!(image[..3], [0xEB, 0x3C, 0x90]);
    assert_eq!(&image[3..11], b"MSDOS5.0");
    assert_eq!(u16_at(&image, 11), 512);
    assert_eq!(image[13], 4);
    assert_eq!(u16_at(&image, 14), 1);
    assert_eq!(image[16], 2);
    assert_eq!(u16_at(&image, 17), 512);
    assert_eq!(u16_at(&image, 19), 2048);
    assert_eq!(image[21], 0xF8);
    assert_eq!(u16_at(&image, 22), 2);
    assert_eq!(u16_at(&image, 24), 32);
    assert_eq!(u16_at(&image, 26), 2);
    assert_eq!(image[36..39], [0x80, 0x00, 0x29]);
    assert_eq!(image[39..43], 0x4D43_0007u32.to_le_bytes());
    assert_eq!(&image[43..54], b"MACCHECK   ");
    assert_eq!(&image[54..62], b"FAT12   ");
    assert_eq!(image[510..512], [0x55, 0xAA]);
}

/// Asserts that the volume's clusters are fewer than 4085, so that a reader takes it for FAT12 as
/// its parameter block says, and that each table has room for an entry of every cluster.
#[test]
fn the_cluster_count_makes_it_fat12_and_fits_the_tables() {
    let image = fat12();
    let root_sectors = u16_at(&image, 17) * 32 / 512;
    let tables = u16::from(image[16]) * u16_at(&image, 22);
    let data = u16_at(&image, 19) - u16_at(&image, 14) - tables - root_sectors;
    let clusters = data / u16::from(image[13]);
    assert_eq!(clusters, 502);
    assert!(clusters < 4085);
    // 12 bits an entry, and the two first entries that name no cluster.
    assert!((usize::from(clusters) + 2) * 3 / 2 <= usize::from(u16_at(&image, 22)) * 512);
}

/// Asserts that both tables start with the media byte and end of chain and are empty after it,
/// that the root directory's first entry is the volume label, and that every other byte of the
/// image is zero: the volume holds no file.
#[test]
fn the_tables_and_root_directory_are_those_of_an_empty_labelled_volume() {
    let image = fat12();
    for table in [512, 3 * 512] {
        assert_eq!(image[table..table + 3], [0xF8, 0xFF, 0xFF]);
        assert!(image[table + 3..table + 1024].iter().all(|&b| b == 0));
    }
    let root = 5 * 512;
    assert_eq!(&image[root..root + 11], b"MACCHECK   ");
    assert_eq!(image[root + 11], 0x08);
    assert!(image[root + 12..].iter().all(|&b| b == 0));
    assert!(image[62..510].iter().all(|&b| b == 0));
}
