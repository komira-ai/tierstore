//! The outbox's floor file, the replay below it, the files beside it in a directory, and the read
//! of a window of a body.

use std::io::ErrorKind;

use tierstore_journal::fake::MemFs;
use tierstore_testkit::dir::TestDir;

use super::LaneError;
use super::files::{DirLaneFiles, LaneFiles, LaneName};
use super::floor::{self, FloorError};
use super::format::{CHUNK_BYTES, Level};
use super::lanes::Lanes;
use super::replay::replay;
use super::testing::{body, config, keys, put, write};

const FIXTURE: &[u8] = include_bytes!("../../../tests/stored_formats/fixtures/outbox_floor_v1.bin");

/// The fixture is the floor 42 as this release writes it, and this release reads it.
#[test]
fn an_outbox_floor_v1_fixture_reads_and_is_what_this_release_writes() {
    assert_eq!(floor::encode(42), FIXTURE);
    assert_eq!(floor::decode(FIXTURE), Ok(42));
}

/// A floor of a later version with fields between the floor and the CRC reads as its floor.
#[test]
fn a_floor_of_a_later_version_with_more_fields_reads() {
    let mut bytes = b"TSOF".to_vec();
    bytes.push(2);
    bytes.extend_from_slice(&7_u64.to_le_bytes());
    bytes.extend_from_slice(b"later fields");
    let crc = crc32c::crc32c(&bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
    assert_eq!(floor::decode(&bytes), Ok(7));
}

/// A file too short, without the magic, or whose CRC does not match is not a floor, and a replay
/// over it refuses to go on.
#[test]
fn a_floor_file_that_does_not_read_refuses_the_replay() {
    assert_eq!(floor::decode(&FIXTURE[..16]), Err(FloorError::NotAFloor));
    let mut other = FIXTURE.to_vec();
    other[0] = b'X';
    assert_eq!(floor::decode(&other), Err(FloorError::NotAFloor));
    let mut flipped = FIXTURE.to_vec();
    flipped[6] ^= 1;
    assert_eq!(floor::decode(&flipped), Err(FloorError::Crc));

    let fs = MemFs::<LaneName>::default();
    fs.write_floor(&flipped).unwrap();
    let refused = replay(&fs).unwrap_err();
    assert!(
        matches!(refused, LaneError::Floor(FloorError::Crc)),
        "{refused:?}"
    );
    assert_eq!(
        refused.to_string(),
        "outbox: the outbox's floor file does not match its CRC32C"
    );
}

/// The records below the floor have passed: a replay drops them and counts them, keeps the rest,
/// and numbers the next record after both; a floor above every record (their files removed)
/// still numbers the next record from it.
#[test]
fn a_replay_drops_the_records_below_the_floor() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(1, 1 << 20)).unwrap();
    for key in ["a", "b", "c"] {
        write(&lanes, &put(key, Level::Disk), b"bytes");
    }
    fs.write_floor(&floor::encode(3)).unwrap();
    let found = replay(&fs).unwrap();
    assert_eq!(keys(&found), ["c"]);
    assert_eq!((found.floor, found.below_floor, found.next_seq), (3, 2, 4));

    let bare = MemFs::<LaneName>::default();
    bare.write_floor(&floor::encode(10)).unwrap();
    let found = replay(&bare).unwrap();
    assert_eq!(
        (found.records.len(), found.floor, found.next_seq),
        (0, 10, 10)
    );
}

/// A window of a body gives exactly its bytes, from one chunk or across chunks, at the start or
/// the end, or none; it checks the chunks it reads and no other.
#[test]
fn a_window_of_a_body_reads_only_its_bytes_and_checks_the_chunks_it_reads() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(1, 1 << 30)).unwrap();
    let whole = body(9, CHUNK_BYTES * 2 + CHUNK_BYTES / 2);
    let stored = write(&lanes, &put("big", Level::Page), &whole);
    let chunk = CHUNK_BYTES as u64;
    let read = |first: u64, len: u64| -> Result<Vec<u8>, LaneError> {
        let mut reader = lanes.body_window(&stored, first, len);
        let mut out = Vec::new();
        while let Some(bytes) = reader.next_chunk()? {
            out.extend(bytes);
        }
        Ok(out)
    };
    let len = whole.len() as u64;
    for (first, n) in [
        (0, 10),
        (5, 100),
        (chunk - 3, 7),
        (chunk - 1, chunk + 2),
        (len - 4, 4),
        (0, len),
        (chunk, 0),
    ] {
        let (from, to) = (first as usize, (first + n) as usize);
        assert_eq!(read(first, n).unwrap(), whole[from..to], "{first}+{n}");
    }

    // The first chunk's bytes start after the header and the chunk's own frame.
    let first_chunk = stored.at.body + 8;
    fs.corrupt(LaneName(1), first_chunk + 1, 0xff);
    assert_eq!(
        read(chunk * 2, 10).unwrap(),
        whole[CHUNK_BYTES * 2..CHUNK_BYTES * 2 + 10]
    );
    let failed = read(0, 10).unwrap_err();
    assert!(matches!(failed, LaneError::Body { .. }), "{failed:?}");
    let past = read(len - 2, 10).unwrap_err();
    assert!(matches!(past, LaneError::Body { .. }), "{past:?}");
}

/// In a directory: the directory is made with its parents, the floor is absent until written,
/// then replaced whole with no new file left beside it and not listed as a lane file; a lane file
/// is removed; and a floor that cannot be read is an error.
#[test]
fn the_floor_in_a_directory_is_replaced_whole_and_a_lane_file_removed() {
    let dir = TestDir::under(std::env::temp_dir(), "tsoutbox-floor");
    let files = DirLaneFiles::new(dir.path().join("deep").join("outbox"));
    assert_eq!(files.list().unwrap_err().kind(), ErrorKind::NotFound);
    files.make_dir().unwrap();
    files.make_dir().unwrap();
    assert_eq!(files.read_floor().unwrap(), None);
    files.write_floor(&floor::encode(5)).unwrap();
    files.write_floor(&floor::encode(9)).unwrap();
    assert_eq!(files.read_floor().unwrap(), Some(floor::encode(9)));
    let names: Vec<String> = std::fs::read_dir(dir.path().join("deep").join("outbox"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, ["floor"]);
    files.create(LaneName(1)).unwrap();
    assert_eq!(files.list().unwrap(), [LaneName(1)]);
    files.remove(LaneName(1)).unwrap();
    assert_eq!(files.list().unwrap(), []);
    assert_eq!(
        files.remove(LaneName(1)).unwrap_err().kind(),
        ErrorKind::NotFound
    );

    let blocked = DirLaneFiles::new(
        dir.path()
            .join("deep")
            .join("outbox")
            .join("floor")
            .join("x"),
    );
    assert!(blocked.make_dir().is_err());

    let odd = DirLaneFiles::new(dir.path().join("odd"));
    std::fs::create_dir_all(dir.path().join("odd").join("floor")).unwrap();
    assert!(odd.read_floor().is_err());
}
