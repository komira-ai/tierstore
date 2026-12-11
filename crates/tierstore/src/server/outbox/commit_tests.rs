//! The group commit (6.2): what a `page` and a `disk` record wait for, rounds shared by the
//! writers that arrive while one runs, and a sync that fails.

use std::io::ErrorKind;
use std::sync::Arc;

use tierstore_journal::fake::{Crash, Keep, MemFs, Op};

use super::commit::Round;
use super::files::LaneName;
use super::format::Level;
use super::lanes::Lanes;
use super::testing::{HeldSyncs, config, keys, put, reopen, write};

/// Asserts that a `page` record is answered with no sync, and a `disk` record alone pays one
/// sync of its lane file, in one round; that round also makes the `page` record before it
/// durable, and no later one.
#[test]
fn one_disk_writer_alone_pays_one_sync_and_a_page_writer_none() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(4, 1 << 30)).unwrap();
    let page = write(&lanes, &put("page", Level::Page), b"p");
    assert_eq!(fs.count(Op::SyncData, Some(page.at.file)), 0);
    assert_eq!(lanes.commit().finished(), 0);
    assert_eq!(lanes.commit().dirty(), 1);
    let disk = write(&lanes, &put("disk", Level::Disk), b"d");
    assert_eq!(
        disk.at.file, page.at.file,
        "the lane given back is taken again"
    );
    assert_eq!(fs.count(Op::SyncData, Some(disk.at.file)), 1);
    assert_eq!(lanes.commit().finished(), 1);
    assert_eq!(lanes.commit().dirty(), 0);
    assert!(fs.is_durable(page.at.file, 0, disk.at.end()));
    let later = write(&lanes, &put("later", Level::Page), b"l");
    assert!(!fs.is_durable(later.at.file, later.at.offset, later.at.len));
    let (_, found) = reopen(&fs.crash(Crash::Power(Keep::Nothing)));
    assert_eq!(keys(&found), ["page", "disk"]);
    write(&lanes, &put("again", Level::Disk), b"a");
    assert_eq!(
        fs.count(Op::SyncData, Some(disk.at.file)),
        2,
        "a round each"
    );
    assert_eq!(lanes.commit().finished(), 2);
    lanes
        .commit()
        .wait(lanes.files(), Round(1))
        .expect("a round that finished is waited for at once");
}

/// Asserts the group commit's rounds with the syncs held: a `disk` record written while a round
/// runs waits for the next round, not the running one, and the records of two writers that
/// arrive during a round share the next one, which syncs each of their files once, in
/// parallel; no round runs before the one before it ended.
#[test]
fn a_disk_put_that_arrives_during_a_round_waits_for_the_next_and_shares_it() {
    let held = HeldSyncs::new(MemFs::default());
    held.hold();
    let (lanes, _) = Lanes::open(held, config(3, 1 << 30)).unwrap();
    std::thread::scope(|scope| {
        let first = scope.spawn(|| write(&lanes, &put("first", Level::Disk), b"1"));
        let in_round_one = lanes.files().wait_started(1);
        let mut b = lanes.begin(&put("b", Level::Disk)).unwrap();
        let mut c = lanes.begin(&put("c", Level::Disk)).unwrap();
        b.write(b"b").unwrap();
        c.write(b"c").unwrap();
        let b = scope.spawn(move || b.commit().unwrap());
        let c = scope.spawn(move || c.commit().unwrap());
        while lanes.commit().dirty() < 2 {
            std::thread::yield_now();
        }
        assert_eq!(lanes.commit().finished(), 0, "round one is still held");
        lanes.files().release(1);
        let first = first.join().unwrap();
        assert_eq!(in_round_one, [first.at.file]);
        let started = lanes.files().wait_started(3);
        assert!(!b.is_finished() && !c.is_finished(), "round two is held");
        assert_eq!(lanes.commit().finished(), 1);
        lanes.files().release(2);
        let (b, c) = (b.join().unwrap(), c.join().unwrap());
        let mut round_two = started[1..].to_vec();
        round_two.sort();
        let mut files = vec![b.at.file, c.at.file];
        files.sort();
        assert_eq!(round_two, files, "each file of the round synced once");
        assert_ne!(b.at.file, c.at.file);
        assert_eq!(lanes.commit().finished(), 2);
    });
}

/// Asserts that a sync that fails fails every writer of its round and of the rounds after it,
/// the one that ran it and one that waited, with the whole message; that a record begun before
/// is not committed (it ends void) and no record begins after; and that a round that finished
/// before the failure is still waited for.
#[test]
fn a_failed_sync_fails_its_round_and_the_lanes_take_no_more_records() {
    let (lanes, _) = Lanes::open(HeldSyncs::new(MemFs::default()), config(3, 1 << 30)).unwrap();
    let held = lanes.files();
    write(&lanes, &put("good", Level::Disk), b"g");
    held.hold();
    let mut before = lanes.begin(&put("before", Level::Page)).unwrap();
    before.write(b"x").unwrap();
    let failed = std::thread::scope(|scope| {
        let leader = scope.spawn(|| write_err(&lanes, "leader"));
        let synced = held.wait_started(2);
        let follower = scope.spawn(|| write_err(&lanes, "follower"));
        while lanes.commit().dirty() < 1 {
            std::thread::yield_now();
        }
        held.fs.fail(Op::SyncData, None, 0, ErrorKind::Other);
        held.release(2);
        let failed = format!(
            "outbox: the sync of lane file {} failed (injected SyncData failure); the outbox \
             takes no record until it restarts",
            synced[1]
        );
        assert_eq!(leader.join().unwrap(), failed);
        assert_eq!(follower.join().unwrap(), failed, "it never ran its round");
        assert_eq!(
            held.wait_started(2),
            synced,
            "no round ran after the failure"
        );
        failed
    });
    assert_eq!(before.commit().err().unwrap().to_string(), failed);
    assert_eq!(
        lanes
            .begin(&put("after", Level::Page))
            .err()
            .unwrap()
            .to_string(),
        failed
    );
    lanes.commit().wait(lanes.files(), Round(1)).unwrap();
    let (_, found) = reopen(&held.fs.crash(Crash::Process));
    assert_eq!(keys(&found), ["good", "leader", "follower"]);
    assert_eq!(found.voids, 1, "the record begun before the failure");
}

/// Asserts that a sync that panics is a sync that failed: the writer of its round is answered
/// with the failure, with the whole message, rather than waiting for a round that never ends,
/// and no record begins after it.
#[test]
fn a_sync_that_panics_fails_its_round() {
    let (lanes, _) = Lanes::open(HeldSyncs::new(MemFs::default()), config(1, 1 << 30)).unwrap();
    lanes.files().panic_syncs();
    let mut w = lanes.begin(&put("panics", Level::Disk)).unwrap();
    w.write(b"p").unwrap();
    let file = LaneName(1);
    let failed = format!(
        "outbox: the sync of lane file {file} failed (the sync panicked); the outbox takes no \
         record until it restarts"
    );
    assert_eq!(w.commit().unwrap_err().to_string(), failed);
    assert_eq!(
        lanes
            .begin(&put("after", Level::Page))
            .err()
            .unwrap()
            .to_string(),
        failed
    );
}

/// Writes a `disk` record of `key`; the error of its round.
fn write_err<F: super::files::LaneFiles>(lanes: &Arc<Lanes<F>>, key: &str) -> String {
    let mut w = lanes.begin(&put(key, Level::Disk)).unwrap();
    w.write(key.as_bytes()).unwrap();
    w.commit().unwrap_err().to_string()
}

/// 6.5: what a hand-over syncs. `sync_written` makes every lane file written so far durable,
/// `page` records included, in one round that syncs each file once, so a power loss after it keeps
/// them; with nothing written since, it starts no round. Catches a hand-over that leaves `page`
/// records only in the page cache.
#[test]
fn sync_written_makes_every_page_record_durable_in_one_round() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(2, 1 << 30)).unwrap();
    lanes.sync_written().unwrap();
    assert_eq!(lanes.commit().finished(), 0, "nothing was written");
    let mut a = lanes.begin(&put("a", Level::Page)).unwrap();
    let mut b = lanes.begin(&put("b", Level::Page)).unwrap();
    a.write(b"a").unwrap();
    b.write(b"b").unwrap();
    let (a, b) = (a.commit().unwrap(), b.commit().unwrap());
    assert_ne!(a.at.file, b.at.file, "two lanes");
    assert!(!fs.is_durable(a.at.file, a.at.offset, a.at.len));

    lanes.sync_written().unwrap();
    assert_eq!(lanes.commit().finished(), 1);
    assert_eq!(fs.count(Op::SyncData, Some(a.at.file)), 1);
    assert_eq!(fs.count(Op::SyncData, Some(b.at.file)), 1);
    lanes.sync_written().unwrap();
    assert_eq!(lanes.commit().finished(), 1, "nothing written since");
    let (_, found) = reopen(&fs.crash(Crash::Power(Keep::Nothing)));
    assert_eq!(keys(&found), ["a", "b"]);
}

/// 6.5: a `sync_written` that finds a round running which covers every write waits for that round
/// and starts none of its own; and once a sync has failed, it fails as every later record does.
#[test]
fn sync_written_waits_for_the_round_running_and_fails_after_a_failed_sync() {
    let held = HeldSyncs::new(MemFs::default());
    held.hold();
    let (lanes, _) = Lanes::open(held, config(1, 1 << 30)).unwrap();
    std::thread::scope(|scope| {
        let disk = scope.spawn(|| write(&lanes, &put("disk", Level::Disk), b"d"));
        let _ = lanes.files().wait_started(1);
        let syncing = scope.spawn(|| lanes.sync_written());
        while lanes.commit().waiting() == 0 {
            std::thread::yield_now();
        }
        assert_eq!(lanes.commit().finished(), 0, "the round is held");
        lanes.files().release(1);
        let _ = disk.join().unwrap();
        syncing.join().unwrap().unwrap();
    });
    assert_eq!(lanes.commit().finished(), 1, "one round, the writer's");
    assert_eq!(lanes.files().wait_started(1).len(), 1, "one sync");

    lanes.files().panic_syncs();
    lanes.files().release(10);
    let failed = write_err(&lanes, "panics");
    assert_eq!(lanes.sync_written().unwrap_err().to_string(), failed);
}
