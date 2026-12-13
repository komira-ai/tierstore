//! The replay of lane files (6.4) and the format's compatibility (12.2): the fixture of version
//! 1, records of a kind this release does not know, and the cut rule at every byte and for
//! every damaged field.

use sha2::{Digest, Sha256};
use tierstore_journal::fake::{MemFs, Op};

use super::files::LaneName;
use super::format::{Header, Kind, Level, Outcome, Trailer, WriteMode, chunk_frame};
use super::lanes::{Lanes, RecordAt, Stored};
use super::replay::{Cut, Kept, Replay, Replayed, replay};
use super::testing::{config, keys, put, write};

/// The bytes of a lane file of version 1 as this release writes it: a create-only put at
/// `disk` of `hello` under `a/b` in group `g` with its length declared, a put given up (void),
/// and a delete of `a/b` at `page`.
const FIXTURE: &[u8] = include_bytes!("../../../tests/stored_formats/fixtures/outbox_lane_v1.bin");

/// The same three records with the put and the delete written under a claim of generation 7, the
/// delete of `a/c` instead, so that a release that replays it sends both: each of their headers
/// ends in that generation, 8 bytes more, and the void record's does not.
const FIXTURE_GENERATION: &[u8] =
    include_bytes!("../../../tests/stored_formats/fixtures/outbox_lane_v1_generation.bin");

const LANE: LaneName = LaneName(1);

/// The headers of the fixture's records, the put and the delete carrying `generation`, the delete
/// of `deleted`.
fn fixture_headers(generation: u64, deleted: &str) -> [Header; 3] {
    [
        Header {
            kind: Kind::Put,
            level: Level::Disk,
            mode: WriteMode::CreateOnly,
            key: "a/b".to_owned(),
            group: "g".to_owned(),
            declared_len: Some(5),
            generation,
        },
        put("void", Level::Page),
        Header {
            kind: Kind::Delete,
            level: Level::Page,
            mode: WriteMode::Plain,
            key: deleted.to_owned(),
            group: "g".to_owned(),
            declared_len: None,
            generation,
        },
    ]
}

/// A file system whose lane file 1 holds `bytes`, synced.
fn fs_with(bytes: &[u8]) -> MemFs<LaneName> {
    let fs = MemFs::default();
    fs.write_file(LANE, 0, bytes).unwrap();
    fs.sync_file(LANE).unwrap();
    fs.sync_names().unwrap();
    fs
}

/// A record's bytes, framed as this release frames them, with the header fields after the
/// magic and length given raw.
pub(super) fn raw_record(header_rest: &[u8], body: &[u8], seq: u64, outcome: Outcome) -> Vec<u8> {
    let mut header = b"TSOR".to_vec();
    header.extend_from_slice(&(header_rest.len() as u32).to_le_bytes());
    header.extend_from_slice(header_rest);
    let mut b = header.clone();
    if !body.is_empty() {
        b.extend_from_slice(&chunk_frame(body));
        b.extend_from_slice(body);
    }
    b.extend_from_slice(&[0; 8]);
    let sha256: [u8; 32] = Sha256::digest(body).into();
    b.extend(
        Trailer {
            seq,
            body_len: body.len() as u64,
            sha256,
            outcome,
        }
        .encode(crc32c::crc32c(&header)),
    );
    b
}

/// The header fields of a record of `kind` with `flags`, of version `version`, after which come
/// the fields of a put (which a reader of another kind does not read).
pub(super) fn raw_fields(version: u8, kind: u8, flags: u8) -> Vec<u8> {
    let encoded = put("k", Level::Page).encode().unwrap();
    let mut rest = encoded[8..].to_vec();
    rest[..3].copy_from_slice(&[version, kind, flags]);
    rest
}

/// Asserts that this release writes the fixture exactly (12.2), and reads it back: the put and
/// the delete in sequence order with their fields, sequence numbers, places, lengths and
/// SHA-256, and their bodies; the void record counted and invisible.
#[test]
fn a_lane_v1_fixture_replays() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(1, 1 << 20)).unwrap();
    let [first, void, delete] = fixture_headers(0, "a/b");
    write(&lanes, &first, b"hello");
    let mut w = lanes.begin(&void).unwrap();
    w.write(b"xy").unwrap();
    w.abort().unwrap();
    write(&lanes, &delete, b"");
    assert_eq!(
        fs.current(LANE).unwrap(),
        FIXTURE,
        "the bytes this release writes"
    );

    let fs = fs_with(FIXTURE);
    let found = replay(&fs).unwrap();
    let sha = |b: &[u8]| -> [u8; 32] { Sha256::digest(b).into() };
    let want = Replay {
        files: vec![LANE],
        records: vec![
            Replayed {
                header: first,
                stored: Stored {
                    seq: 1,
                    at: RecordAt {
                        file: LANE,
                        offset: 0,
                        body: 30,
                        len: 110,
                    },
                    body_len: 5,
                    sha256: sha(b"hello"),
                },
            },
            Replayed {
                header: delete,
                stored: Stored {
                    seq: 2,
                    at: RecordAt {
                        file: LANE,
                        offset: 217,
                        body: 247,
                        len: 97,
                    },
                    body_len: 0,
                    sha256: sha(b""),
                },
            },
        ],
        kept: Vec::new(),
        skipped: 0,
        voids: 1,
        cuts: Vec::new(),
        next_seq: 3,
        floor: 0,
        below_floor: 0,
    };
    assert_eq!(found, want);
    let (lanes, _) = Lanes::open(fs, config(1, 1 << 20)).unwrap();
    let bodies: Vec<Vec<u8>> = found
        .records
        .iter()
        .map(|r| lanes.body(&r.stored).read_all().unwrap())
        .collect();
    assert_eq!(bodies, [b"hello".to_vec(), Vec::new()]);
}

/// Asserts that the records of the fixture of version 1, written before a header had a generation,
/// read with generation 0: the put and the delete are the headers this release writes under no
/// claim.
#[test]
fn a_lane_record_without_a_generation_reads_as_0() {
    let found = replay(&fs_with(FIXTURE)).unwrap();
    let [first, _, delete] = fixture_headers(0, "a/b");
    let headers: Vec<&Header> = found.records.iter().map(|r| &r.header).collect();
    assert_eq!(headers, [&first, &delete]);
    assert_eq!(
        found
            .records
            .iter()
            .map(|r| r.header.generation)
            .collect::<Vec<_>>(),
        [0, 0]
    );
    assert!(found.kept.is_empty() && found.cuts.is_empty());
}

/// Asserts that this release writes the fixture of a lane written under a claim exactly, and
/// reads it back: the put and the delete of `a/c` carry generation 7, after their group, in headers 8
/// bytes longer, with the places, lengths and SHA-256 of their records and their bodies; the void
/// record carries none.
#[test]
fn a_lane_record_with_a_generation_reads() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(1, 1 << 20)).unwrap();
    let [first, void, delete] = fixture_headers(7, "a/c");
    write(&lanes, &first, b"hello");
    let mut w = lanes.begin(&void).unwrap();
    w.write(b"xy").unwrap();
    w.abort().unwrap();
    write(&lanes, &delete, b"");
    assert_eq!(
        fs.current(LANE).unwrap(),
        FIXTURE_GENERATION,
        "the bytes this release writes"
    );
    assert_eq!(FIXTURE_GENERATION.len(), FIXTURE.len() + 16);

    let fs = fs_with(FIXTURE_GENERATION);
    let found = replay(&fs).unwrap();
    let sha = |b: &[u8]| -> [u8; 32] { Sha256::digest(b).into() };
    let want = Replay {
        files: vec![LANE],
        records: vec![
            Replayed {
                header: first,
                stored: Stored {
                    seq: 1,
                    at: RecordAt {
                        file: LANE,
                        offset: 0,
                        body: 38,
                        len: 118,
                    },
                    body_len: 5,
                    sha256: sha(b"hello"),
                },
            },
            Replayed {
                header: delete,
                stored: Stored {
                    seq: 2,
                    at: RecordAt {
                        file: LANE,
                        offset: 225,
                        body: 263,
                        len: 105,
                    },
                    body_len: 0,
                    sha256: sha(b""),
                },
            },
        ],
        kept: Vec::new(),
        skipped: 0,
        voids: 1,
        cuts: Vec::new(),
        next_seq: 3,
        floor: 0,
        below_floor: 0,
    };
    assert_eq!(found, want);
    assert_eq!(
        found
            .records
            .iter()
            .map(|r| r.header.generation)
            .collect::<Vec<_>>(),
        [7, 7]
    );
    let (lanes, _) = Lanes::open(fs, config(1, 1 << 20)).unwrap();
    let bodies: Vec<Vec<u8>> = found
        .records
        .iter()
        .map(|r| lanes.body(&r.stored).read_all().unwrap())
        .collect();
    assert_eq!(bodies, [b"hello".to_vec(), Vec::new()]);
}

/// Asserts the rule for a record a reader cannot read (12.2): one of a kind it does not know is
/// passed over when its must-understand flag is clear and kept when it is set, as is one of a
/// later version; the records after either are read, and the next sequence number is past
/// every record found, read or not. A void record of an unknown kind is only void.
#[test]
fn a_record_of_an_unknown_kind_is_skipped_or_kept_by_its_flag() {
    let mut file = Vec::new();
    let mut offsets = Vec::new();
    for (fields, seq, outcome) in [
        (raw_fields(1, 9, 0), 5, Outcome::Live),
        (raw_fields(1, 9, 1), 6, Outcome::Live),
        (raw_fields(2, 1, 1), 7, Outcome::Live),
        (raw_fields(1, 9, 1), 0, Outcome::Void),
        (
            put("after", Level::Disk).encode().unwrap()[8..].to_vec(),
            3,
            Outcome::Live,
        ),
    ] {
        offsets.push(file.len() as u64);
        file.extend(raw_record(&fields, b"body", seq, outcome));
    }
    let found = replay(&fs_with(&file)).unwrap();
    assert_eq!(keys(&found), ["after"]);
    assert_eq!(found.skipped, 1);
    assert_eq!(found.voids, 1);
    let at = |i: usize, len: u64| RecordAt {
        file: LANE,
        offset: offsets[i],
        body: offsets[i] + 8 + raw_fields(1, 9, 1).len() as u64,
        len,
    };
    let len = offsets[2] - offsets[1];
    assert_eq!(
        found.kept,
        [
            Kept {
                at: at(1, len),
                version: 1,
                kind: 9,
                seq: 6
            },
            Kept {
                at: at(2, len),
                version: 2,
                kind: 1,
                seq: 7
            },
        ]
    );
    assert_eq!(found.next_seq, 8, "past the kept record 7");
    assert!(found.cuts.is_empty());
}

/// Asserts that a record whose CRC holds but whose outcome this release does not know is kept
/// with its own version and kind, not read and not dropped.
#[test]
fn a_record_with_an_outcome_this_release_does_not_know_is_kept() {
    let header = put("k", Level::Page).encode().unwrap();
    let mut record = header.clone();
    record.extend_from_slice(&[0; 8]);
    let mut trailer = Trailer {
        seq: 4,
        body_len: 0,
        sha256: [0; 32],
        outcome: Outcome::Live,
    }
    .encode(0);
    trailer.truncate(trailer.len() - 4);
    trailer[54] = 7;
    let crc = crc32c::crc32c_append(crc32c::crc32c(&header), &trailer);
    record.extend(trailer);
    record.extend_from_slice(&crc.to_le_bytes());
    let found = replay(&fs_with(&record)).unwrap();
    assert!(found.records.is_empty());
    assert_eq!(
        found.kept,
        [Kept {
            at: RecordAt {
                file: LANE,
                offset: 0,
                body: header.len() as u64,
                len: record.len() as u64,
            },
            version: 1,
            kind: 1,
            seq: 4,
        }]
    );
    assert_eq!(found.next_seq, 5);
}

/// Asserts the cut rule at every byte (6.4): a file of two records cut short anywhere replays
/// every record that ends before the cut and is cut at the first that does not, so a record is
/// never read from part of its bytes.
#[test]
fn a_lane_cut_at_any_byte_keeps_every_whole_record_before_it() {
    let mut file = raw_record(
        &put("one", Level::Disk).encode().unwrap()[8..],
        &[1; 300],
        1,
        Outcome::Live,
    );
    let first_end = file.len();
    file.extend(raw_record(
        &put("two", Level::Page).encode().unwrap()[8..],
        b"",
        2,
        Outcome::Live,
    ));
    for cut in 0..=file.len() {
        let found = replay(&fs_with(&file[..cut])).unwrap();
        let (want_keys, want_cut): (&[&str], Option<usize>) = match cut {
            0 => (&[], None),
            c if c < first_end => (&[], Some(0)),
            c if c == first_end => (&["one"], None),
            c if c < file.len() => (&["one"], Some(first_end)),
            _ => (&["one", "two"], None),
        };
        assert_eq!(keys(&found), want_keys, "cut at {cut}");
        assert_eq!(
            found.cuts,
            want_cut
                .map(|offset| vec![Cut {
                    file: LANE,
                    offset: offset as u64
                }])
                .unwrap_or_default(),
            "cut at {cut}"
        );
    }
}

/// Asserts that each kind of damage to a record's framing or checksums cuts the file at that
/// record, whatever follows it: a wrong magic, a header length below 3 or above the most a
/// reader takes, a chunk longer than 1 MiB, a chunk past the end of the file, an end of body
/// with a CRC, a wrong trailer magic or length, and a changed byte of the header or the trailer.
#[test]
fn a_damaged_frame_or_checksum_cuts_the_lane_at_its_record() {
    let good = raw_record(
        &put("k", Level::Disk).encode().unwrap()[8..],
        b"body",
        1,
        Outcome::Live,
    );
    let header_len = 8 + put("k", Level::Disk).encode().unwrap()[8..].len();
    let frame = header_len;
    let end_of_body = header_len + 8 + 4;
    let trailer = end_of_body + 8;
    let set = |at: usize, bytes: &[u8]| {
        let mut b = good.clone();
        b[at..at + bytes.len()].copy_from_slice(bytes);
        b
    };
    let cases = [
        ("magic", set(0, b"XSOR")),
        ("header length 2", set(4, &2u32.to_le_bytes())),
        (
            "header length over 64 KiB",
            set(4, &(64 * 1024 + 1u32).to_le_bytes()),
        ),
        (
            "chunk over 1 MiB",
            set(frame, &((1u32 << 20) + 1).to_le_bytes()),
        ),
        ("chunk past the end", set(frame, &100_000u32.to_le_bytes())),
        ("end of body with a CRC", set(end_of_body + 4, &[1])),
        ("trailer magic", set(trailer, b"XSOT")),
        ("trailer length 52", set(trailer + 4, &52u16.to_le_bytes())),
        (
            "trailer length over 4 KiB",
            set(trailer + 4, &4097u16.to_le_bytes()),
        ),
        ("a byte of the header", set(header_len - 1, b"j")),
        ("a byte of the sequence", set(trailer + 6, &[9])),
        (
            "the CRC",
            set(good.len() - 1, &[good[good.len() - 1] ^ 0xff]),
        ),
    ];
    let next = raw_record(
        &put("next", Level::Disk).encode().unwrap()[8..],
        b"",
        2,
        Outcome::Live,
    );
    for (what, mut damaged) in cases {
        assert_ne!(damaged, good, "{what}");
        damaged.extend_from_slice(&next);
        let found = replay(&fs_with(&damaged)).unwrap();
        assert!(found.records.is_empty(), "{what}");
        assert_eq!(
            found.cuts,
            [Cut {
                file: LANE,
                offset: 0
            }],
            "{what}"
        );
        assert_eq!(found.next_seq, 1, "{what}");
    }
}

/// Asserts that a body read back checks itself: a multi-chunk body reads back whole, chunk by
/// chunk; a changed byte, a frame longer than a chunk or than the body, a body shorter or longer
/// than its trailer says, another SHA-256, a file cut inside the body, and a read that fails are
/// each an error naming the file, the offset and the check; a reader that failed or ended reads
/// nothing more.
#[test]
fn a_body_read_back_checks_its_chunk_crcs_length_and_sha256() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(1, 1 << 30)).unwrap();
    let data = super::testing::body(3, (5 << 20) / 2);
    let stored = write(&lanes, &put("big", Level::Page), &data);
    let mut reader = lanes.body(&stored);
    let mut sizes = Vec::new();
    let mut all = Vec::new();
    while let Some(chunk) = reader.next_chunk().unwrap() {
        sizes.push(chunk.len());
        all.extend(chunk);
    }
    assert_eq!(sizes, [1 << 20, 1 << 20, 1 << 19]);
    assert_eq!(all, data);
    assert_eq!(reader.next_chunk().unwrap(), None, "an ended reader");

    let body_at = stored.at.body;
    let message = |r: Result<Vec<u8>, super::LaneError>| r.unwrap_err().to_string();
    let lane = stored.at.file;
    let prefix = format!("outbox: the body in lane file {lane}");

    fs.corrupt(lane, body_at + 8 + 5, 0x01);
    assert_eq!(
        message(lanes.body(&stored).read_all()),
        format!(
            "{prefix} at {}: a chunk does not match its CRC32C",
            body_at + 8
        )
    );
    fs.corrupt(lane, body_at + 8 + 5, 0x01);

    let cases = [
        (
            Stored {
                sha256: [0; 32],
                ..stored
            },
            format!(
                "{prefix} at {}: the body's SHA-256 is not its trailer's",
                body_at + 3 * 8 + data.len() as u64
            ),
        ),
        (
            Stored {
                body_len: stored.body_len + 1,
                ..stored
            },
            format!(
                "{prefix} at {}: the body's length is not its trailer's",
                body_at + 3 * 8 + data.len() as u64
            ),
        ),
        (
            Stored {
                body_len: 10,
                ..stored
            },
            format!("{prefix} at {body_at}: the body's length is not its trailer's"),
        ),
    ];
    for (record, want) in cases {
        assert_eq!(message(lanes.body(&record).read_all()), want);
    }

    let mut reader = lanes.body(&stored);
    fs.fail(Op::Read, Some(lane), 0, std::io::ErrorKind::Other);
    assert_eq!(
        reader.next_chunk().unwrap_err().to_string(),
        format!("outbox: read of lane file {lane}: injected Read failure")
    );

    let frame = fs.read_range(lane, body_at, 4).unwrap();
    fs.write_file(lane, body_at, &((1u32 << 20) + 1).to_le_bytes())
        .unwrap();
    let mut reader = lanes.body(&stored);
    assert_eq!(
        reader.next_chunk().unwrap_err().to_string(),
        format!("{prefix} at {body_at}: the body's length is not its trailer's")
    );
    assert_eq!(reader.next_chunk().unwrap(), None, "a reader that failed");
    fs.write_file(lane, body_at, &frame).unwrap();

    fs.resize_file(lane, body_at + 8 + 100).unwrap();
    assert_eq!(
        message(lanes.body(&stored).read_all()),
        format!("{prefix} at {}: the body is cut short", body_at + 8)
    );
}
