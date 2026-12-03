//! The bytes of the bench's objects: pseudo-random, the same for the same key, and readable at
//! any offset, so that a read is checked against its key without the object held beside it.

/// The seed of the object under `key`: FNV-1a of its name.
pub(super) fn seed_of(key: &str) -> u64 {
    key.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The `index`th 8 bytes of the object of `seed` (SplitMix64 of its place).
fn word(seed: u64, index: u64) -> u64 {
    let mut z = seed.wrapping_add(index.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The byte at `offset` of the object of `seed`.
fn byte(seed: u64, offset: u64) -> u8 {
    word(seed, offset / 8).to_le_bytes()[(offset % 8) as usize]
}

/// The `len` bytes of the object of `seed`.
pub(super) fn object(seed: u64, len: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(len + 8);
    let mut index = 0u64;
    while bytes.len() < len {
        bytes.extend_from_slice(&word(seed, index).to_le_bytes());
        index += 1;
    }
    bytes.truncate(len);
    bytes
}

/// The offset of the first byte of `piece`, which lies at `offset` of the object of `seed`, that
/// is not the object's; none when it is the object's bytes.
pub(super) fn first_wrong(seed: u64, offset: u64, piece: &[u8]) -> Option<u64> {
    // The bytes up to the next word, whole words, and the rest.
    let head = ((8 - offset % 8) % 8) as usize;
    let head = head.min(piece.len());
    let (start, rest) = piece.split_at(head);
    let words = rest.chunks_exact(8);
    let tail = words.remainder();
    let at = |from: u64, bytes: &[u8]| {
        let wrong = bytes
            .iter()
            .zip(from..)
            .find(|(got, pos)| **got != byte(seed, *pos));
        wrong.map(|(_, pos)| pos)
    };
    if let Some(wrong) = at(offset, start) {
        return Some(wrong);
    }
    let mut from = offset + head as u64;
    for chunk in words {
        let expected = word(seed, from / 8).to_le_bytes();
        if chunk != expected {
            return at(from, chunk);
        }
        from += 8;
    }
    at(from, tail)
}

#[cfg(test)]
#[path = "data_tests.rs"]
mod tests;
