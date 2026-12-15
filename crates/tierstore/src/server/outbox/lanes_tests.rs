//! The lanes (6.1): sequence numbers, the wait for a free lane, the move to a new file made
//! ahead of need, void records, a restart, and a write or a file that fails.

use std::io::ErrorKind;

use tierstore_journal::fake::{Crash, Keep, MemFs, Op};

use super::files::LaneName;
use super::format::{Header, Kind, Level};
use super::lanes::{LaneConfig, Lanes};
use super::replay::Cut;
use super::testing::{body, config, keys, put, reopen, write};

/// Asserts that sequence numbers are given in commit order, not in the order records began,
/// across lanes, from 1; that a void record takes none; and that a restart goes on from one past
/// the highest.
#[test]
fn the_sequence_is_commit_order_across_lanes_and_a_void_record_takes_none() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(2, 1 << 30)).unwrap();
    let mut a = lanes.begin(&put("a", Level::Page)).unwrap();
    let mut b = lanes.begin(&put("b", Level::Page)).unwrap();
    a.write(b"aa").unwrap();
    b.write(b"bb").unwrap();
    let b = b.commit().unwrap();
    let a = a.commit().unwrap();
    assert_eq!((b.seq, a.seq), (1, 2));
    assert_ne!(a.at.file, b.at.file, "two lanes, two files");
    let mut v = lanes.begin(&put("void", Level::Page)).unwrap();
    v.write(b"vv").unwrap();
    v.abort().unwrap();
    assert_eq!(write(&lanes, &put("c", Level::Disk), b"cc").seq, 3);

    let (again, found) = reopen(&fs.crash(Crash::Process));
    assert_eq!(keys(&found), ["b", "a", "c"]);
    assert_eq!(found.voids, 1);
    assert_eq!(found.next_seq, 4);
    assert_eq!(write(&again, &put("d", Level::Page), b"").seq, 4);
}

/// Asserts that with every lane taken a writer waits for one, and takes the lane given back:
/// its record follows the other's in the same file.
#[test]
fn a_put_waits_for_a_free_lane() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs, config(1, 1 << 30)).unwrap();
    let mut first = lanes.begin(&put("first", Level::Page)).unwrap();
    first.write(b"1").unwrap();
    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| write(&lanes, &put("second", Level::Page), b"2"));
        while lanes.waiting() == 0 {
            std::thread::yield_now();
        }
        assert!(!waiter.is_finished(), "no lane is free");
        let first = first.commit().unwrap();
        let second = waiter.join().unwrap();
        assert_eq!(second.at.file, first.at.file);
        assert_eq!(second.at.offset, first.at.end());
    });
    assert_eq!(lanes.waiting(), 0);
}

/// Asserts that a lane moves to a new file once its file passed `lane_bytes` after a record,
/// taking a spare made at the start with no directory sync on the put's path, and that a `disk`
/// record in it survives a power loss (its name was synced ahead), as does the record before it
/// in the lane's earlier file, which the same round synced; with no spare left the put makes one
/// and syncs the directory itself; `prepare` makes spares up to the number of lanes in one
/// directory sync.
#[test]
fn a_lane_past_lane_bytes_moves_to_a_spare_made_ahead_and_prepare_makes_more() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(1, 150)).unwrap();
    assert_eq!(fs.names(), [LaneName(1), LaneName(2)], "a lane and a spare");
    assert_eq!(fs.count(Op::SyncDir, None), 1);
    let one = write(&lanes, &put("one", Level::Page), &[1; 200]);
    assert_eq!(one.at.file, LaneName(1));
    let two = write(&lanes, &put("two", Level::Disk), b"2");
    assert_eq!((two.at.file, two.at.offset), (LaneName(2), 0));
    assert!(
        two.at.end() < 150,
        "a small record leaves the lane in its file"
    );
    assert_eq!(fs.count(Op::SyncDir, None), 1, "the spare was made ahead");
    let after = fs.crash(Crash::Power(Keep::Nothing));
    assert_eq!(keys(&reopen(&after).1), ["one", "two"]);

    let three = write(&lanes, &put("three", Level::Page), &[3; 200]);
    assert_eq!(three.at.file, LaneName(2), "under the bound before it");
    let four = write(&lanes, &put("four", Level::Page), b"4");
    assert_eq!(four.at.file, LaneName(3), "made by the put");
    assert_eq!(fs.count(Op::SyncDir, None), 2);
    assert_eq!(lanes.prepare().unwrap(), 1);
    assert_eq!(lanes.prepare().unwrap(), 0, "as many spares as lanes");
    assert_eq!(fs.count(Op::SyncDir, None), 3, "one sync for the spare");
    write(&lanes, &put("five", Level::Page), &[5; 200]);
    let six = write(&lanes, &put("six", Level::Page), b"6");
    assert_eq!(six.at.file, LaneName(4));
    assert_eq!(fs.count(Op::SyncDir, None), 3);
}

/// Asserts that a live record's lane file is among the files a sync of those written covers by
/// the time its committer is told of the record (`then`, where the outbox frees the write's slot
/// and a hand-over waiting for the slots goes on to sync): a sync made there keeps the `page`
/// record through a power loss. Catches a lane file marked written only after the committer was
/// told, which a hand-over syncing in between misses, passing the cache lock with the record
/// only in the page cache. A void record (its claim lapsed) is counted among none: nothing of it
/// is synced.
#[test]
fn a_sync_once_the_committer_is_told_of_a_record_keeps_it_through_a_power_loss() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(1, 1 << 30)).unwrap();
    let mut void = lanes.begin(&put("void", Level::Page)).unwrap();
    void.write(b"body").unwrap();
    let mut dirty = None;
    void.commit_gated(
        || false,
        |_, live| dirty = Some((live, lanes.commit().dirty())),
    )
    .unwrap();
    assert_eq!(dirty, Some((false, 0)));
    let mut writer = lanes.begin(&put("told", Level::Page)).unwrap();
    writer.write(b"body").unwrap();
    let mut synced = None;
    writer
        .commit_gated(
            || true,
            |_, live| synced = Some((live, lanes.sync_written())),
        )
        .unwrap();
    assert!(matches!(synced, Some((true, Ok(())))));
    let after = fs.crash(Crash::Power(Keep::Nothing));
    assert_eq!(keys(&reopen(&after).1), ["told"]);
}

/// Asserts that a body that fails leaves a `void` record (12.1): given up, dropped with its
/// client gone, longer or shorter than its request declared, or a delete given a body; none is
/// replayed or takes a sequence number, and the next record follows it in the lane.
#[test]
fn a_body_that_fails_is_void_and_invisible() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(1, 1 << 30)).unwrap();

    let mut given_up = lanes.begin(&put("given-up", Level::Disk)).unwrap();
    given_up.write(&body(1, (3 << 20) / 2)).unwrap();
    given_up.abort().unwrap();

    let mut gone = lanes.begin(&put("gone", Level::Page)).unwrap();
    gone.write(b"xy").unwrap();
    drop(gone);

    let declared = |len| Header {
        declared_len: Some(len),
        ..put("declared", Level::Page)
    };
    let mut short = lanes.begin(&declared(10)).unwrap();
    short.write(b"abc").unwrap();
    assert_eq!(
        short.commit().unwrap_err().to_string(),
        "outbox: a body of 3 bytes where the request declared 10"
    );
    let mut long = lanes.begin(&declared(2)).unwrap();
    assert_eq!(
        long.write(b"abc").unwrap_err().to_string(),
        "outbox: a body of 3 bytes where the request declared 2"
    );
    drop(long);

    let delete = Header {
        kind: Kind::Delete,
        ..put("deleted", Level::Page)
    };
    let mut with_body = lanes.begin(&delete).unwrap();
    assert_eq!(
        with_body.write(b"x").unwrap_err().to_string(),
        "outbox: a delete record has no body"
    );
    drop(with_body);

    let live = write(&lanes, &put("live", Level::Page), b"live");
    assert_eq!(live.seq, 1, "no void record took a number");
    let (lanes, found) = reopen(&fs.crash(Crash::Process));
    assert_eq!(keys(&found), ["live"]);
    assert_eq!(found.voids, 5);
    assert!(found.cuts.is_empty(), "every void record reads whole");
    assert_eq!(found.records[0].stored, live);
    assert_eq!(lanes.body(&live).read_all().unwrap(), b"live");
    assert_eq!(
        fs.count(Op::SyncData, Some(LaneName(1))),
        0,
        "a void record waits for no round"
    );
}

/// Asserts that a start writes into new files only: after a process that died inside a record
/// left a cut tail, the next records go to files numbered after every file there, so a later
/// replay still finds them.
#[test]
fn a_restart_writes_into_new_files_never_after_a_cut() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(1, 1 << 30)).unwrap();
    let one = write(&lanes, &put("one", Level::Page), b"1");
    let mut dying = lanes.begin(&put("dying", Level::Page)).unwrap();
    dying.write(&body(2, (3 << 20) / 2)).unwrap();
    fs.die_after(0);
    drop(dying);
    let crashed = fs.crash(Crash::Process);
    let (again, found) = reopen(&crashed);
    assert_eq!(keys(&found), ["one"]);
    let cut = [Cut {
        file: LaneName(1),
        offset: one.at.end(),
    }];
    assert_eq!(found.cuts, cut);
    assert_eq!(
        crashed.names(),
        [1, 2, 3, 4].map(LaneName),
        "a lane and a spare of its own"
    );
    let three = write(&again, &put("three", Level::Disk), b"3");
    assert_eq!(three.at.file, LaneName(3));
    let (_, found) = reopen(&crashed.crash(Crash::Process));
    assert_eq!(keys(&found), ["one", "three"]);
    assert_eq!(found.cuts, cut);
}

/// Asserts that a write that fails fails its record, which can then only be given up, and
/// breaks its lane: the lane's next record starts a new file. A failure to make a file or to
/// sync the directory is an error of the put or of `prepare`, and the lane is given back.
#[test]
fn a_write_or_a_file_that_fails_breaks_the_record_and_its_lane() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(1, 1 << 30)).unwrap();
    fs.fail(Op::WriteAt, None, 0, ErrorKind::Other);
    let mut w = lanes.begin(&put("lost", Level::Page)).unwrap();
    w.write(b"x").unwrap();
    assert_eq!(
        w.commit().unwrap_err().to_string(),
        "outbox: write of lane file 00000000000000000001.lane: injected WriteAt failure"
    );
    let next = write(&lanes, &put("next", Level::Page), b"n");
    assert_eq!(
        next.at.file,
        LaneName(2),
        "the broken lane moved to the spare"
    );

    let mut w = lanes.begin(&put("chunk", Level::Page)).unwrap();
    fs.fail(Op::WriteAt, None, 0, ErrorKind::Other);
    assert!(
        w.write(&body(4, 1 << 20)).is_err(),
        "the full chunk's write"
    );
    let failed = "outbox: the record has ended, or an earlier write of it failed";
    assert_eq!(w.write(b"more").unwrap_err().to_string(), failed);
    assert_eq!(w.commit().unwrap_err().to_string(), failed);

    fs.fail(Op::SetLen, None, 0, ErrorKind::Other);
    assert_eq!(
        lanes
            .begin(&put("no file", Level::Page))
            .err()
            .unwrap()
            .to_string(),
        "outbox: create of lane file 00000000000000000003.lane: injected SetLen failure"
    );
    fs.fail(Op::SyncDir, None, 0, ErrorKind::Other);
    assert_eq!(
        lanes.prepare().unwrap_err().to_string(),
        "outbox: the outbox directory: injected SyncDir failure"
    );
    let after = write(&lanes, &put("after", Level::Page), b"a");
    assert_eq!(
        after.at.file,
        LaneName(5),
        "the lane was given back, and moves on"
    );
    assert_eq!(lanes.prepare().unwrap(), 1);

    let (_, found) = reopen(&fs.crash(Crash::Process));
    assert_eq!(keys(&found), ["next", "after"]);
    fs.fail(Op::SyncDir, None, 0, ErrorKind::Other);
    assert_eq!(
        Lanes::open(fs.clone(), config(1, 1 << 30))
            .err()
            .unwrap()
            .to_string(),
        "outbox: the outbox directory: injected SyncDir failure"
    );
}

/// Asserts the shape of the lanes when the configuration names none (section 14): 16 lanes,
/// each moving to a new file past 64 MiB.
#[test]
fn the_lanes_are_sixteen_of_64_mib_by_default() {
    assert_eq!(LaneConfig::default(), config(16, 64 << 20));
}
