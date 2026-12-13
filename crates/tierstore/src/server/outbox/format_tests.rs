//! The record format of a lane file, version 1: what is written, what a reader makes of it, and
//! what cannot be written.

use super::LaneError;
use super::format::{
    Decoded, HEADER_PREFIX_BYTES, Header, Kind, Level, MAX_NAME_BYTES, Outcome, ReadTrailer,
    Trailer, WriteMode, chunk_frame, decode_frame, decode_header, decode_trailer,
};

fn header() -> Header {
    Header {
        kind: Kind::Put,
        level: Level::Disk,
        mode: WriteMode::CreateOnly,
        key: "a/b".to_owned(),
        group: "g".to_owned(),
        declared_len: Some(5),
        generation: 0,
    }
}

/// The header's fields after the magic and the length: version, kind, flags, then those of a put
/// or a delete.
fn fields(kind: u8, level: u8, mode: u8, declared: u8, key: &[u8], group: &[u8]) -> Vec<u8> {
    let mut b = vec![1, kind, 1, level, mode, declared];
    b.extend_from_slice(&7u64.to_le_bytes());
    for name in [key, group] {
        b.extend_from_slice(&(name.len() as u16).to_le_bytes());
        b.extend_from_slice(name);
    }
    b
}

/// Asserts the bytes of a header, field by field, and that every kind, level, mode, declared
/// length and generation reads back as written; a reader passes over bytes after the fields it
/// knows, which follow the generation.
#[test]
fn a_header_reads_back_as_written_and_bytes_after_its_fields_are_passed_over() {
    let b = header().encode().unwrap();
    let mut want = b"TSOR".to_vec();
    want.extend_from_slice(&22u32.to_le_bytes());
    want.extend_from_slice(&[1, 1, 1, 2, 1, 1]);
    want.extend_from_slice(&5u64.to_le_bytes());
    want.extend_from_slice(&[3, 0]);
    want.extend_from_slice(b"a/b");
    want.extend_from_slice(&[1, 0]);
    want.extend_from_slice(b"g");
    assert_eq!(b, want);
    for kind in [Kind::Put, Kind::Delete] {
        for level in [Level::Page, Level::Disk] {
            for mode in [WriteMode::Plain, WriteMode::CreateOnly] {
                for declared_len in [None, Some(0), Some(u64::MAX)] {
                    for generation in [0, 1, u64::MAX] {
                        let h = Header {
                            kind,
                            level,
                            mode,
                            declared_len,
                            group: String::new(),
                            generation,
                            ..header()
                        };
                        let mut rest = h.encode().unwrap()[HEADER_PREFIX_BYTES..].to_vec();
                        assert_eq!(decode_header(&rest), Decoded::Record(h.clone()));
                        if generation != 0 {
                            rest.extend_from_slice(b"a field of a later release");
                            assert_eq!(decode_header(&rest), Decoded::Record(h));
                        }
                    }
                }
            }
        }
    }
}

/// Asserts that a header with a generation ends in it as a u64, after the group, with the
/// length of the header counting it, and reads back with it; and that generation 0, a record
/// written under no claim, encodes no byte for it, so it keeps the bytes of a release that had
/// no generation.
#[test]
fn a_header_with_a_generation_encodes_it_after_the_group_and_generation_0_encodes_nothing() {
    let without = header().encode().unwrap();
    assert_eq!(without.len(), HEADER_PREFIX_BYTES + 22);
    assert_eq!(&without[4..8], &22u32.to_le_bytes());

    let with = Header {
        generation: 0x0102_0304_0506_0708,
        ..header()
    };
    let b = with.encode().unwrap();
    assert_eq!(b.len(), without.len() + 8);
    assert_eq!(&b[4..8], &30u32.to_le_bytes());
    assert_eq!(&b[8..without.len()], &without[8..]);
    assert_eq!(&b[without.len()..], &0x0102_0304_0506_0708u64.to_le_bytes());
    assert_eq!(
        decode_header(&b[HEADER_PREFIX_BYTES..]),
        Decoded::Record(with)
    );
}

/// Asserts that a header whose bytes end 1 to 7 bytes after the group, too few for a generation,
/// reads as a record of generation 0, and is not kept unread as a header that does not read.
#[test]
fn a_header_with_1_to_7_bytes_after_the_group_reads_generation_0() {
    let encoded = header().encode().unwrap();
    for extra in 1..8 {
        let mut rest = encoded[HEADER_PREFIX_BYTES..].to_vec();
        rest.extend_from_slice(&[0xee; 7][..extra]);
        assert_eq!(decode_header(&rest), Decoded::Record(header()), "{extra}");
    }
}

/// Asserts the rule of the release before the generation, which this release keeps: a header
/// with its fields up to the group reads as a record whatever follows the group, with the fields
/// it knows as written; what follows it is the generation when it is 8 bytes or more, and
/// nothing a reader refuses.
#[test]
fn a_header_reads_as_a_record_whatever_follows_its_group() {
    let encoded = header().encode().unwrap();
    for tail in [vec![], vec![1; 3], vec![0; 8], vec![9; 8], vec![9; 40]] {
        let mut rest = encoded[HEADER_PREFIX_BYTES..].to_vec();
        rest.extend_from_slice(&tail);
        let generation = tail
            .first_chunk::<8>()
            .map_or(0, |bytes| u64::from_le_bytes(*bytes));
        assert_eq!(
            decode_header(&rest),
            Decoded::Record(Header {
                generation,
                ..header()
            }),
            "{tail:?}"
        );
    }
}

/// Asserts that a key or group the format cannot hold is refused by name, with the whole
/// message, and that the longest of each is written.
#[test]
fn a_header_the_format_cannot_hold_is_refused() {
    let long = "k".repeat(MAX_NAME_BYTES + 1);
    let cases = [
        (
            Header {
                key: String::new(),
                ..header()
            },
            "outbox: a record's key is empty",
        ),
        (
            Header {
                key: long.clone(),
                ..header()
            },
            "outbox: a key of 1025 bytes is longer than 1024",
        ),
        (
            Header {
                group: long,
                ..header()
            },
            "outbox: an order group of 1025 bytes is longer than 1024",
        ),
    ];
    for (h, message) in cases {
        let e = h.encode().unwrap_err();
        assert_eq!(e.to_string(), message);
    }
    let longest = Header {
        key: "k".repeat(MAX_NAME_BYTES),
        group: "g".repeat(MAX_NAME_BYTES),
        ..header()
    };
    let rest = longest.encode().unwrap()[HEADER_PREFIX_BYTES..].to_vec();
    assert_eq!(decode_header(&rest), Decoded::Record(longest));
    assert!(matches!(
        Header {
            key: String::new(),
            ..header()
        }
        .encode(),
        Err(LaneError::EmptyKey)
    ));
}

/// Asserts that a header with the must-understand flag clear is still kept when it is of a later
/// version, and when it is a put of version 1 whose fields do not read (cut short, or of a level
/// this release does not know); only a kind of version 1 this release does not know is passed
/// over. Catches a reader that passes over a record of a later version, or a damaged put or
/// delete, because its writer left the flag clear.
#[test]
fn a_header_with_its_flag_clear_is_kept_when_of_a_later_version_or_unreadable() {
    let unknown = |version, kind, must_understand| Decoded::Unknown {
        version,
        kind,
        must_understand,
    };
    let mut clear = fields(1, 1, 0, 0, b"k", b"");
    clear[2] = 0;
    let mut later = clear.clone();
    later[0] = 2;
    let mut bad_level = fields(1, 3, 0, 0, b"k", b"");
    bad_level[2] = 0;
    let mut other_kind = clear.clone();
    other_kind[1] = 9;
    let cases = [
        (later, unknown(2, 1, true)),
        (clear[..clear.len() - 3].to_vec(), unknown(1, 1, true)),
        (bad_level, unknown(1, 1, true)),
        (other_kind, unknown(1, 9, false)),
    ];
    for (i, (rest, want)) in cases.into_iter().enumerate() {
        assert_eq!(decode_header(&rest), want, "case {i}");
    }
}

/// Asserts which headers a reader keeps and which it passes over: only a kind it does not know,
/// of version 1, with the must-understand flag clear, is passed over; a later version (its flag
/// set or clear), or a put or delete whose fields do not read, is kept.
#[test]
fn a_header_this_release_cannot_read_is_kept_unless_its_kind_is_unknown_and_its_flag_clear() {
    let unknown = |version, kind, must_understand| Decoded::Unknown {
        version,
        kind,
        must_understand,
    };
    let good = fields(1, 1, 0, 0, b"k", b"");
    let mut later = good.clone();
    later[0] = 2;
    let mut later_clear = later.clone();
    later_clear[2] = 0;
    let mut skip = good.clone();
    skip[1] = 9;
    skip[2] = 0;
    let mut keep = skip.clone();
    keep[2] = 1;
    let cases = [
        (later, unknown(2, 1, true)),
        (later_clear, unknown(2, 1, true)),
        (skip, unknown(1, 9, false)),
        (keep, unknown(1, 9, true)),
        (fields(1, 3, 0, 0, b"k", b""), unknown(1, 1, true)),
        (fields(2, 1, 2, 0, b"k", b""), unknown(1, 2, true)),
        (fields(1, 1, 0, 2, b"k", b""), unknown(1, 1, true)),
        (fields(1, 1, 0, 0, b"\xff", b""), unknown(1, 1, true)),
        (good[..good.len() - 3].to_vec(), unknown(1, 1, true)),
        (good[..4].to_vec(), unknown(1, 1, true)),
        (good[..5].to_vec(), unknown(1, 1, true)),
        (good[..6].to_vec(), unknown(1, 1, true)),
        (good[..10].to_vec(), unknown(1, 1, true)),
        (good[..15].to_vec(), unknown(1, 1, true)),
        (good[..18].to_vec(), unknown(1, 1, true)),
    ];
    for (i, (rest, want)) in cases.into_iter().enumerate() {
        assert_eq!(decode_header(&rest), want, "case {i}");
    }
    let Decoded::Record(h) = decode_header(&fields(2, 2, 0, 1, b"k", b"grp")) else {
        panic!("a delete reads");
    };
    assert_eq!(
        (h.kind, h.level, h.mode, h.declared_len, h.group.as_str()),
        (Kind::Delete, Level::Disk, WriteMode::Plain, Some(7), "grp")
    );
}

/// Asserts the bytes of a trailer and that it reads back, its CRC covering the header and the
/// trailer; an outcome this release does not know reads as `None`.
#[test]
fn a_trailer_reads_back_and_its_crc_covers_the_header_and_itself() {
    let trailer = Trailer {
        seq: 0x0102,
        body_len: 5,
        sha256: [7; 32],
        outcome: Outcome::Live,
    };
    let b = trailer.encode(0xdead_beef);
    assert_eq!(&b[..4], b"TSOT");
    assert_eq!(&b[4..6], &53u16.to_le_bytes());
    assert_eq!(b.len(), 6 + 53);
    assert_eq!(&b[6..14], &0x0102u64.to_le_bytes());
    assert_eq!(&b[14..22], &5u64.to_le_bytes());
    assert_eq!(&b[22..54], &[7; 32]);
    assert_eq!(b[54], 1);
    let crc = crc32c::crc32c_append(0xdead_beef, &b[..55]);
    assert_eq!(&b[55..], &crc.to_le_bytes());
    let read = decode_trailer(&b[6..b.len() - 4]);
    assert_eq!(
        read,
        ReadTrailer {
            seq: 0x0102,
            body_len: 5,
            sha256: [7; 32],
            outcome: Some(Outcome::Live)
        }
    );
    let void = Trailer {
        outcome: Outcome::Void,
        ..trailer
    }
    .encode(0);
    assert_eq!(void[54], 2);
    assert_eq!(decode_trailer(&void[6..]).outcome, Some(Outcome::Void));
    let mut odd = void[6..].to_vec();
    odd[48] = 9;
    assert_eq!(decode_trailer(&odd).outcome, None);
}

/// Asserts a chunk's frame: its length and CRC32C, and all zeros for the empty chunk that ends a
/// body.
#[test]
fn a_chunk_frame_is_its_length_and_crc32c() {
    let frame = chunk_frame(b"hello");
    assert_eq!(&frame[..4], &5u32.to_le_bytes());
    assert_eq!(&frame[4..], &crc32c::crc32c(b"hello").to_le_bytes());
    assert_eq!(decode_frame(&frame), (5, crc32c::crc32c(b"hello")));
    assert_eq!(chunk_frame(b""), [0; 8]);
}
