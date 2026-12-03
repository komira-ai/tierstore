//! Crashes of the lanes on the crash-modelling file system (6.4): a kill of the process, a power
//! loss that drops, keeps or tears each write not yet synced, and the cut rule under both.

use tierstore_journal::fake::{Crash, Keep, MemFs};

use super::files::{LaneFiles, LaneName};
use super::format::Level;
use super::lanes::{Lanes, Stored};
use super::replay::{Cut, Replay};
use super::testing::{body, config, keys, put, reopen, write};

/// The keeps a power loss is tried with: none, every one, and 64 seeded choices.
fn keeps() -> impl Iterator<Item = Keep> {
    [Keep::Nothing, Keep::Everything]
        .into_iter()
        .chain((0..64).map(Keep::Seeded))
}

/// Asserts that every replayed record's body reads back whole and checked, as written.
fn assert_bodies<F: LaneFiles>(lanes: &Lanes<F>, found: &Replay, written: &[(String, Vec<u8>)]) {
    for r in &found.records {
        let (_, want) = written
            .iter()
            .find(|(key, _)| *key == r.header.key)
            .unwrap();
        assert_eq!(
            &lanes.body(&r.stored).read_all().unwrap(),
            want,
            "{}",
            r.header.key
        );
    }
}

/// Asserts that a kill of the process loses no `page` and no `disk` record (12.1): after n of
/// each, with bodies from empty to three chunks, and with a record half written
/// when the process died, a restart replays all 2n in commit order with their bodies, and cuts
/// only the lane file of the record that was half written, at that record. (That the copier
/// then copies each once is slice 3's.)
#[test]
fn a_kill_of_the_process_loses_no_page_or_disk_write() {
    let fs = MemFs::<LaneName>::default();
    let (lanes, _) = Lanes::open(fs.clone(), config(4, 1 << 30)).unwrap();
    let mut written = Vec::new();
    for i in 0..6u8 {
        for level in [Level::Page, Level::Disk] {
            let key = format!("{level:?}-{i}");
            let data = body(
                i,
                if i == 3 {
                    (5 << 20) / 2
                } else {
                    100 * usize::from(i)
                },
            );
            write(&lanes, &put(&key, level), &data);
            written.push((key, data));
        }
    }
    let mut half = lanes.begin(&put("half", Level::Disk)).unwrap();
    half.write(&body(9, (3 << 20) / 2)).unwrap();
    fs.die_after(0);
    drop(half);

    let (again, found) = reopen(&fs.crash(Crash::Process));
    let want: Vec<&str> = written.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys(&found), want);
    assert_eq!(
        found
            .records
            .iter()
            .map(|r| r.stored.seq)
            .collect::<Vec<_>>(),
        (1..=12).collect::<Vec<_>>()
    );
    assert_bodies(&again, &found, &written);
    let last = found.records.last().unwrap().stored.at;
    assert_eq!(
        found.cuts,
        [Cut {
            file: last.file,
            offset: last.end()
        }]
    );
}

/// Asserts what a power loss keeps (12.1): with the writes not yet synced dropped, kept or torn
/// as each keep chooses, every `disk` record and every `page` record before the last sync is
/// replayed; of the `page` records after it, a prefix in lane order; the lane is cut at its first
/// bad record, and only when bytes follow the last whole one; and no record is replayed whose
/// body does not read back whole.
#[test]
fn a_power_loss_keeps_every_disk_write_and_cuts_page_writes_after_the_last_sync() {
    let order = ["p1", "d1", "p2", "d2", "p3", "p4", "p5"];
    let mut cut_somewhere = false;
    for keep in keeps() {
        let fs = MemFs::<LaneName>::default();
        let (lanes, _) = Lanes::open(fs.clone(), config(1, 1 << 30)).unwrap();
        let mut written = Vec::new();
        let mut stored: Vec<Stored> = Vec::new();
        for (i, key) in order.into_iter().enumerate() {
            let level = if key.starts_with('d') {
                Level::Disk
            } else {
                Level::Page
            };
            let data = body(i as u8, 50 + 40 * i);
            stored.push(write(&lanes, &put(key, level), &data));
            written.push((key.to_owned(), data));
        }
        let after = fs.crash(Crash::Power(keep));
        let len = LaneFiles::len(&after, LaneName(1)).unwrap();
        let (again, found) = reopen(&after);
        let got = keys(&found);
        assert!(got.len() >= 4, "{keep:?}: every record up to d2: {got:?}");
        assert_eq!(got, order[..got.len()], "{keep:?}: a prefix");
        assert_bodies(&again, &found, &written);
        let whole_end = stored[got.len() - 1].at.end();
        let want_cut = (len > whole_end).then_some(Cut {
            file: LaneName(1),
            offset: whole_end,
        });
        assert_eq!(found.cuts, Vec::from_iter(want_cut), "{keep:?}");
        cut_somewhere |= want_cut.is_some();
        if keep == Keep::Nothing {
            assert_eq!(got, order[..4]);
        }
        if keep == Keep::Everything {
            assert_eq!(got, order);
        }
    }
    assert!(
        cut_somewhere,
        "some keep tore or dropped a record with bytes after it"
    );
}

/// Asserts that a record cannot be torn before a synced one (12.1): a group commit round syncs
/// every lane file written since the round before, so a `page` record, in the `disk` record's
/// own lane or in another lane, written before the round is durable once the `disk` record is
/// answered, whatever a power loss then drops, keeps or tears.
#[test]
fn a_torn_page_record_before_a_synced_one_cannot_occur() {
    for keep in keeps() {
        let fs = MemFs::<LaneName>::default();
        let (lanes, _) = Lanes::open(fs.clone(), config(2, 1 << 30)).unwrap();
        let mut other = lanes.begin(&put("other-lane", Level::Page)).unwrap();
        other.write(&body(1, 3000)).unwrap();
        let mut written = vec![("other-lane".to_owned(), body(1, 3000))];
        let same = write(&lanes, &put("same-lane", Level::Page), &body(2, 2000));
        written.push(("same-lane".to_owned(), body(2, 2000)));
        let other = other.commit().unwrap();
        assert_ne!(other.at.file, same.at.file);
        let disk = write(&lanes, &put("disk", Level::Disk), &body(3, 10));
        written.push(("disk".to_owned(), body(3, 10)));
        assert_eq!(disk.at.file, other.at.file);
        let (again, found) = reopen(&fs.crash(Crash::Power(keep)));
        assert_eq!(
            keys(&found),
            ["same-lane", "other-lane", "disk"],
            "{keep:?}"
        );
        assert!(found.cuts.is_empty(), "{keep:?}");
        assert_bodies(&again, &found, &written);
    }
}
