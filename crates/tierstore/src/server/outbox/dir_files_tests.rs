//! The lane files in a directory of the local file system, and their names.

use std::io::ErrorKind;

use tierstore_testkit::dir::TestDir;

use super::files::{DirLaneFiles, LaneFiles, LaneName};
use super::format::Level;
use super::lanes::Lanes;
use super::replay::replay;
use super::testing::{body, config, keys, put, write};

/// Asserts each call on a directory's lane files: a file is made once, written in place, read
/// back short only where it ends, synced; the listing holds lane files alone, in order; a call
/// on a missing file or directory is an error.
#[test]
fn lane_files_in_a_directory_are_made_written_read_synced_and_listed() {
    let dir = TestDir::under(std::env::temp_dir(), "tsoutbox-files");
    let files = DirLaneFiles::new(dir.path().to_path_buf());
    let (two, one) = (LaneName(2), LaneName(1));
    files.create(two).unwrap();
    assert_eq!(
        files.create(two).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    files.create(one).unwrap();
    for other in [
        "notes",
        "1.lane",
        "0000000000000000000x.lane",
        "00000000000000000003.lanes",
    ] {
        std::fs::write(dir.path().join(other), b"").unwrap();
    }
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    assert_eq!(files.list().unwrap(), [one, two]);
    assert_eq!(files.len(two).unwrap(), 0);
    files.write_at(two, 3, b"abc").unwrap();
    files.write_at(two, 0, b"x").unwrap();
    assert_eq!(files.len(two).unwrap(), 6);
    assert_eq!(files.read_at(two, 0, 6).unwrap(), b"x\0\0abc");
    assert_eq!(
        files.read_at(two, 4, 10).unwrap(),
        b"bc",
        "short where it ends"
    );
    assert_eq!(files.read_at(two, 9, 1).unwrap(), b"");
    files.sync_data(two).unwrap();
    files.sync_dir().unwrap();

    let missing = LaneName(7);
    assert_eq!(files.len(missing).unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(
        files.read_at(missing, 0, 1).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        files.write_at(missing, 0, b"x").unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        files.sync_data(missing).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    let gone = DirLaneFiles::new(dir.path().join("gone"));
    assert_eq!(gone.list().unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(gone.sync_dir().unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(
        replay(&gone).unwrap_err().to_string(),
        format!("outbox: the outbox directory: {}", gone.list().unwrap_err())
    );
}

/// Asserts that the lanes run on a directory: records of each level and a body of three chunks
/// are written, and a second open, as a restart, replays them with their bodies and writes into
/// files of its own.
#[test]
fn the_lanes_run_on_a_directory_and_a_restart_replays_them() {
    let dir = TestDir::under(std::env::temp_dir(), "tsoutbox-lanes");
    let files = DirLaneFiles::new(dir.path().to_path_buf());
    let (lanes, found) = Lanes::open(files.clone(), config(2, 1 << 30)).unwrap();
    assert!(found.records.is_empty());
    let big = body(5, (5 << 20) / 2);
    write(&lanes, &put("page", Level::Page), b"p");
    write(&lanes, &put("disk", Level::Disk), b"d");
    write(&lanes, &put("big", Level::Disk), &big);
    drop(lanes);
    let (lanes, found) = Lanes::open(files.clone(), config(2, 1 << 30)).unwrap();
    assert_eq!(keys(&found), ["page", "disk", "big"]);
    assert!(found.cuts.is_empty());
    let bodies: Vec<Vec<u8>> = found
        .records
        .iter()
        .map(|r| lanes.body(&r.stored).read_all().unwrap())
        .collect();
    assert_eq!(bodies, [b"p".to_vec(), b"d".to_vec(), big]);
    assert_eq!(
        files.list().unwrap(),
        (1..=8).map(LaneName).collect::<Vec<_>>()
    );
    let new = write(&lanes, &put("new", Level::Page), b"n");
    assert!(new.at.file.0 > 4, "a file of its own: {}", new.at.file);
}

/// Asserts the names of lane files: 20 digits and `.lane`, read back as written.
#[test]
fn a_lane_file_is_named_by_twenty_digits() {
    assert_eq!(LaneName(1).to_string(), "00000000000000000001.lane");
    assert_eq!(LaneName(u64::MAX).to_string(), "18446744073709551615.lane");
    for name in [LaneName(0), LaneName(1), LaneName(u64::MAX)] {
        assert_eq!(LaneName::parse(&name.to_string()), Some(name));
    }
    for other in [
        "1.lane",
        "00000000000000000001",
        "00000000000000000001.lane.tmp",
        "0000000000000000000a.lane",
        "+0000000000000000001.lane",
        "99999999999999999999.lane",
        "000000000000000000001.lane",
    ] {
        assert_eq!(LaneName::parse(other), None, "{other}");
    }
}
