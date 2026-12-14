//! The outbox index's behaviour (`docs/design/ack-levels.md` 6.3, 7.3 and 7.5; slice 2 of section
//! 16): freeing and compaction of lane files, tombstones, key order, the `max_records` bound, and
//! the record states that freeing and compaction depend on.

use tierstore_outbox_index::{
    COMPACT_LIVE_DIVISOR, Compaction, IndexError, Kind, LaneId, Location, Lookup, OutboxIndex,
    Record, RecordView, Seq, State,
};

fn at(lane: u64, offset: u64, len: u64) -> Location {
    Location {
        lane: LaneId(lane),
        offset,
        len,
    }
}

fn put(key: &str, seq: u64, location: Location) -> Record {
    Record {
        key: key.to_string(),
        seq: Seq(seq),
        kind: Kind::Put,
        location,
        generation: 0,
    }
}

fn put_at(key: &str, seq: u64, location: Location, generation: u64) -> Record {
    Record {
        generation,
        ..put(key, seq, location)
    }
}

fn delete(key: &str, seq: u64, location: Location) -> Record {
    Record {
        kind: Kind::Delete,
        ..put(key, seq, location)
    }
}

fn index() -> OutboxIndex {
    OutboxIndex::new(1_000)
}

fn live(seq: u64, location: Location) -> Option<Lookup> {
    Some(Lookup::Live {
        seq: Seq(seq),
        location,
    })
}

#[test]
fn a_lane_file_is_freed_when_its_records_pass_and_compacted_when_few_remain() {
    let mut ix = index();
    // Lane 1: three puts, then sealed. It is freed by the pass of the last of them.
    for (seq, key) in [(1, "k/a"), (2, "k/b"), (3, "k/c")] {
        ix.insert(put(key, seq, at(1, (seq - 1) * 100, 100)))
            .unwrap();
    }
    assert_eq!(ix.seal(LaneId(1), 300), Ok(None));
    assert_eq!(ix.pass(Seq(1)), Ok(None));
    assert_eq!(ix.pass(Seq(2)), Ok(None));
    assert_eq!(ix.pass(Seq(3)), Ok(Some(LaneId(1))));
    assert!(ix.is_empty());

    // Lane 2: a put whose copy found other bytes (kept), and one that passes. The lane is left
    // holding one kept record, so it is compacted: the record is written forward into lane 3, the
    // current lane, and keeps its sequence number.
    ix.insert(put("k/d", 4, at(2, 0, 4_000))).unwrap();
    ix.insert(put("k/e", 5, at(2, 4_000, 4_000))).unwrap();
    assert_eq!(ix.seal(LaneId(2), 8_000), Ok(None));
    ix.insert(put("k/f", 6, at(3, 0, 100))).unwrap();
    assert_eq!(ix.start_copy(Seq(4)), Ok(at(2, 0, 4_000)));
    ix.keep(Seq(4)).unwrap();
    assert_eq!(ix.pass(Seq(5)), Ok(None));

    let plan = ix.plan_compaction().unwrap();
    assert_eq!(
        plan,
        Compaction {
            lane: LaneId(2),
            records: vec![(Seq(4), at(2, 0, 4_000))],
        }
    );
    assert_eq!(
        ix.finish_compaction(vec![(Seq(4), at(3, 100, 4_000))]),
        Ok(Some(LaneId(2)))
    );
    assert_eq!(
        ix.get(Seq(4)),
        Some(RecordView {
            key: "k/d",
            seq: Seq(4),
            kind: Kind::Put,
            location: at(3, 100, 4_000),
            generation: 0,
            state: State::Kept,
        })
    );
    assert_eq!(ix.lookup("k/d"), live(4, at(3, 100, 4_000)));
    assert_eq!(ix.plan_compaction(), None);

    // The operator drops the kept record and lane 3's other record passes: lane 3, still open, is
    // not freed until its writer seals it.
    assert_eq!(ix.pass(Seq(4)), Ok(None));
    assert_eq!(ix.pass(Seq(6)), Ok(None));
    assert_eq!(ix.seal(LaneId(3), 4_100), Ok(Some(LaneId(3))));
    assert!(ix.is_empty());
}

#[test]
fn a_lane_is_freed_only_once_sealed_and_a_sealed_lane_takes_no_record() {
    let mut ix = index();
    ix.insert(put("a", 1, at(1, 0, 10))).unwrap();
    ix.insert(put("b", 2, at(1, 10, 10))).unwrap();
    // Every record of an open lane passes: nothing is freed, since the writer still appends to it.
    assert_eq!(ix.pass(Seq(1)), Ok(None));
    assert_eq!(ix.pass(Seq(2)), Ok(None));
    // Its seal frees it at once, as it does a lane whose records were all void.
    assert_eq!(ix.seal(LaneId(1), 20), Ok(Some(LaneId(1))));
    assert_eq!(ix.seal(LaneId(9), 64), Ok(Some(LaneId(9))));

    ix.insert(put("c", 3, at(2, 0, 10))).unwrap();
    assert_eq!(ix.seal(LaneId(2), 10), Ok(None));
    assert_eq!(
        ix.seal(LaneId(2), 10),
        Err(IndexError::LaneSealed { lane: LaneId(2) })
    );
    assert_eq!(
        ix.insert(put("d", 4, at(2, 10, 10))),
        Err(IndexError::LaneSealed { lane: LaneId(2) })
    );
    assert_eq!(
        ix.restore(put("d", 4, at(2, 10, 10))),
        Err(IndexError::LaneSealed { lane: LaneId(2) })
    );
    assert_eq!(ix.len(), 1);
    assert_eq!(ix.lookup("d"), None);
    assert_eq!(ix.pass(Seq(3)), Ok(Some(LaneId(2))));
}

#[test]
fn a_tombstone_hides_its_key_until_the_delete_passes() {
    let mut ix = index();
    ix.insert(put("k", 1, at(1, 0, 10))).unwrap();
    assert_eq!(ix.lookup("k"), live(1, at(1, 0, 10)));
    ix.insert(delete("k", 2, at(1, 10, 5))).unwrap();
    assert_eq!(ix.lookup("k"), Some(Lookup::Tombstone { seq: Seq(2) }));
    // The put passes (cancelled by the delete): the tombstone still answers for the key.
    assert_eq!(ix.pass(Seq(1)), Ok(None));
    assert_eq!(ix.lookup("k"), Some(Lookup::Tombstone { seq: Seq(2) }));
    // The upstream acknowledged the delete: the outbox says nothing more of the key.
    assert_eq!(ix.pass(Seq(2)), Ok(None));
    assert_eq!(ix.lookup("k"), None);

    // Put, delete, put: the newest record answers.
    ix.insert(put("j", 3, at(1, 15, 10))).unwrap();
    ix.insert(delete("j", 4, at(1, 25, 5))).unwrap();
    ix.insert(put("j", 5, at(1, 30, 10))).unwrap();
    assert_eq!(ix.lookup("j"), live(5, at(1, 30, 10)));
    assert_eq!(ix.pass(Seq(3)), Ok(None));
    assert_eq!(ix.pass(Seq(4)), Ok(None));
    assert_eq!(ix.lookup("j"), live(5, at(1, 30, 10)));
}

#[test]
fn the_records_of_one_key_pass_oldest_first() {
    let mut ix = index();
    ix.insert(put("k", 1, at(1, 0, 10))).unwrap();
    ix.insert(put("k", 2, at(1, 10, 10))).unwrap();
    assert_eq!(
        ix.pass(Seq(2)),
        Err(IndexError::OutOfKeyOrder {
            seq: Seq(2),
            key: "k".to_string(),
            older: Seq(1),
        })
    );
    assert_eq!(ix.len(), 2);
    assert_eq!(ix.lookup("k"), live(2, at(1, 10, 10)));
    assert_eq!(ix.pass(Seq(1)), Ok(None));
    assert_eq!(ix.lookup("k"), live(2, at(1, 10, 10)));
    assert_eq!(ix.pass(Seq(2)), Ok(None));
    assert_eq!(ix.lookup("k"), None);
}

#[test]
fn a_range_lists_the_keys_under_a_prefix_in_key_order_with_their_newest_records() {
    let mut ix = index();
    ix.insert(put("a/3", 1, at(1, 0, 10))).unwrap();
    ix.insert(put("b/1", 2, at(1, 10, 10))).unwrap();
    ix.insert(put("a/1", 3, at(1, 20, 10))).unwrap();
    ix.insert(put("a", 4, at(1, 30, 10))).unwrap();
    ix.insert(put("a/2", 5, at(1, 40, 10))).unwrap();
    ix.insert(delete("a/3", 6, at(1, 50, 5))).unwrap();

    let under_a: Vec<_> = ix.range("a/", None).collect();
    assert_eq!(
        under_a,
        vec![
            (
                "a/1",
                Lookup::Live {
                    seq: Seq(3),
                    location: at(1, 20, 10)
                }
            ),
            (
                "a/2",
                Lookup::Live {
                    seq: Seq(5),
                    location: at(1, 40, 10)
                }
            ),
            ("a/3", Lookup::Tombstone { seq: Seq(6) }),
        ]
    );
    assert_eq!(keys(&ix, "a/", Some("a/1")), vec!["a/2", "a/3"]);
    assert_eq!(keys(&ix, "a/", Some("a/3")), Vec::<&str>::new());
    // A start before the prefix starts at the prefix.
    assert_eq!(keys(&ix, "a/", Some("0")), vec!["a/1", "a/2", "a/3"]);
    assert_eq!(keys(&ix, "", None), vec!["a", "a/1", "a/2", "a/3", "b/1"]);
    assert_eq!(keys(&ix, "c", None), Vec::<&str>::new());
}

/// The count under a claimable prefix (`docs/design/write-behind-ownership.md` 4.2 and 7) is every
/// record not passed of every key under it: each put and delete of a key, a kept one too, and
/// nothing of a key outside it, however close its name.
#[test]
fn the_records_under_a_prefix_count_every_record_of_every_key_under_it() {
    let mut ix = index();
    assert_eq!(ix.records_under("t/p/"), 0);
    ix.insert(put("t/p/a", 1, at(1, 0, 10))).unwrap();
    ix.insert(put("t/p/a", 2, at(1, 10, 10))).unwrap();
    ix.insert(delete("t/p/b", 3, at(1, 20, 5))).unwrap();
    ix.insert(put("t/p/c/d", 4, at(1, 25, 10))).unwrap();
    // Outside the prefix: a key of a longer name beside it, the prefix's own name without its
    // slash, and a key before it.
    ix.insert(put("t/pq/a", 5, at(1, 35, 10))).unwrap();
    ix.insert(put("t/p", 6, at(1, 45, 10))).unwrap();
    ix.insert(put("t/o/a", 7, at(1, 55, 10))).unwrap();
    assert_eq!(ix.records_under("t/p/"), 4);
    assert_eq!(ix.records_under("t/"), 7);
    assert_eq!(ix.records_under(""), 7);
    assert_eq!(ix.records_under("u/"), 0);

    // A kept record has not passed: it still counts.
    ix.start_copy(Seq(4)).unwrap();
    ix.keep(Seq(4)).unwrap();
    assert_eq!(ix.records_under("t/p/"), 4);
    // A record that passed does not.
    ix.pass(Seq(1)).unwrap();
    assert_eq!(ix.records_under("t/p/"), 3);
    ix.pass(Seq(2)).unwrap();
    ix.pass(Seq(3)).unwrap();
    ix.pass(Seq(4)).unwrap();
    assert_eq!(ix.records_under("t/p/"), 0);
    assert_eq!(ix.records_under("t/"), 3);
}

fn keys<'a>(ix: &'a OutboxIndex, prefix: &'a str, after: Option<&'a str>) -> Vec<&'a str> {
    ix.range(prefix, after).map(|(key, _)| key).collect()
}

#[test]
fn a_new_record_past_max_records_is_refused_and_a_replayed_one_is_not() {
    let mut ix = OutboxIndex::new(2);
    assert_eq!(ix.max_records(), 2);
    assert!(ix.is_empty());
    ix.insert(put("a", 1, at(1, 0, 10))).unwrap();
    ix.insert(delete("b", 2, at(1, 10, 5))).unwrap();
    // Tombstones count: the index holds two records, its bound.
    assert_eq!(
        ix.insert(put("c", 3, at(1, 15, 10))),
        Err(IndexError::Full { max_records: 2 })
    );
    assert_eq!(ix.len(), 2);
    assert_eq!(ix.lookup("c"), None);

    // Replay indexes every acknowledged record, past the bound.
    ix.restore(put("c", 3, at(1, 15, 10))).unwrap();
    assert_eq!(ix.len(), 3);
    assert_eq!(ix.lookup("c"), live(3, at(1, 15, 10)));
    assert_eq!(
        ix.insert(put("d", 4, at(1, 25, 10))),
        Err(IndexError::Full { max_records: 2 })
    );
    // A new record is taken again only once the index is below its bound.
    assert_eq!(ix.pass(Seq(1)), Ok(None));
    assert_eq!(
        ix.insert(put("d", 4, at(1, 25, 10))),
        Err(IndexError::Full { max_records: 2 })
    );
    assert_eq!(ix.pass(Seq(2)), Ok(None));
    ix.insert(put("d", 4, at(1, 25, 10))).unwrap();
    assert_eq!(ix.len(), 2);
}

#[test]
fn a_sequence_number_is_indexed_once() {
    let mut ix = index();
    ix.insert(put("a", 1, at(1, 0, 10))).unwrap();
    assert_eq!(
        ix.insert(put("b", 1, at(1, 10, 10))),
        Err(IndexError::DuplicateSeq { seq: Seq(1) })
    );
    // Replay meets a record twice when a compaction was cut short: the first copy stays.
    assert_eq!(
        ix.restore(put("a", 1, at(2, 0, 10))),
        Err(IndexError::DuplicateSeq { seq: Seq(1) })
    );
    assert_eq!(ix.lookup("b"), None);
    assert_eq!(ix.get(Seq(1)).map(|r| r.location), Some(at(1, 0, 10)));
    assert_eq!(ix.len(), 1);
}

#[test]
fn a_record_moves_through_its_copy_states_and_refuses_a_change_from_the_wrong_one() {
    let mut ix = index();
    ix.insert(delete("k", 1, at(1, 0, 5))).unwrap();
    assert_eq!(ix.get(Seq(1)).map(|r| r.state), Some(State::Waiting));
    assert_eq!(ix.get(Seq(1)).map(|r| r.kind), Some(Kind::Delete));
    assert_eq!(ix.start_copy(Seq(1)), Ok(at(1, 0, 5)));
    assert_eq!(
        ix.start_copy(Seq(1)),
        Err(IndexError::WrongState {
            seq: Seq(1),
            state: State::Copying,
            wanted: State::Waiting,
        })
    );
    // A failure that can pass: waiting again, and copied again.
    assert_eq!(ix.fail_copy(Seq(1)), Ok(()));
    assert_eq!(
        ix.fail_copy(Seq(1)),
        Err(IndexError::WrongState {
            seq: Seq(1),
            state: State::Waiting,
            wanted: State::Copying,
        })
    );
    assert_eq!(
        ix.keep(Seq(1)),
        Err(IndexError::WrongState {
            seq: Seq(1),
            state: State::Waiting,
            wanted: State::Copying,
        })
    );
    assert_eq!(ix.start_copy(Seq(1)), Ok(at(1, 0, 5)));
    assert_eq!(ix.keep(Seq(1)), Ok(()));
    assert_eq!(ix.get(Seq(1)).map(|r| r.state), Some(State::Kept));
    // A kept record is never copied again by itself; the operator's drop passes it.
    assert_eq!(
        ix.start_copy(Seq(1)),
        Err(IndexError::WrongState {
            seq: Seq(1),
            state: State::Kept,
            wanted: State::Waiting,
        })
    );
    assert_eq!(ix.lookup("k"), Some(Lookup::Tombstone { seq: Seq(1) }));
    assert_eq!(ix.pass(Seq(1)), Ok(None));
    assert_eq!(ix.get(Seq(1)), None);

    let unknown = Err(IndexError::UnknownSeq { seq: Seq(1) });
    assert_eq!(ix.start_copy(Seq(1)), unknown.clone().map(|()| at(0, 0, 0)));
    assert_eq!(ix.fail_copy(Seq(1)), unknown.clone());
    assert_eq!(ix.keep(Seq(1)), unknown.clone());
    assert_eq!(ix.pass(Seq(1)), unknown.map(|()| None));
}

#[test]
fn a_sealed_lane_is_compacted_only_when_its_live_records_are_few_or_all_kept() {
    let file = 1_600;
    let few = file / COMPACT_LIVE_DIVISOR;
    // Live bytes at the share: compacted.
    let mut ix = index();
    ix.insert(put("a", 1, at(1, 0, few))).unwrap();
    ix.seal(LaneId(1), file).unwrap();
    assert_eq!(ix.plan_compaction().map(|c| c.lane), Some(LaneId(1)));

    // One byte more, none kept: not compacted, the copier frees it soon enough.
    let mut ix = index();
    ix.insert(put("a", 1, at(1, 0, few + 1))).unwrap();
    ix.seal(LaneId(1), file).unwrap();
    assert_eq!(ix.plan_compaction(), None);
    // Lane 2 is all of it live, but all of it kept: compacted, whatever its share of the file.
    ix.insert(put("b", 2, at(2, 0, few))).unwrap();
    ix.seal(LaneId(2), few).unwrap();
    ix.start_copy(Seq(2)).unwrap();
    assert_eq!(ix.plan_compaction(), None);
    ix.keep(Seq(2)).unwrap();
    assert_eq!(ix.plan_compaction().map(|c| c.lane), Some(LaneId(2)));

    // An open lane is never compacted, however little of it is live.
    let mut ix = index();
    ix.insert(put("a", 1, at(1, 0, 1))).unwrap();
    assert_eq!(ix.plan_compaction(), None);
}

#[test]
fn a_lane_with_a_copy_in_flight_is_not_compacted() {
    let mut ix = index();
    ix.insert(put("a", 1, at(1, 0, 10))).unwrap();
    ix.insert(put("b", 2, at(1, 10, 10))).unwrap();
    ix.seal(LaneId(1), 1_600).unwrap();
    ix.start_copy(Seq(1)).unwrap();
    assert_eq!(ix.plan_compaction(), None);
    ix.fail_copy(Seq(1)).unwrap();
    assert_eq!(
        ix.plan_compaction(),
        Some(Compaction {
            lane: LaneId(1),
            records: vec![(Seq(1), at(1, 0, 10)), (Seq(2), at(1, 10, 10))],
        })
    );
}

#[test]
fn one_lane_is_compacted_at_a_time_and_is_not_freed_before_its_compaction_ends() {
    let mut ix = index();
    ix.insert(put("a", 1, at(1, 0, 10))).unwrap();
    ix.seal(LaneId(1), 1_600).unwrap();
    ix.insert(put("b", 2, at(2, 0, 10))).unwrap();
    ix.seal(LaneId(2), 1_600).unwrap();

    assert_eq!(ix.plan_compaction().map(|c| c.lane), Some(LaneId(1)));
    assert_eq!(ix.plan_compaction(), None);
    // Its last record passes while the compaction reads the lane: the file stays.
    assert_eq!(ix.pass(Seq(1)), Ok(None));
    // The compaction ends with its write forward of the record dead: the lane is freed now.
    assert_eq!(
        ix.finish_compaction(vec![(Seq(1), at(3, 0, 10))]),
        Ok(Some(LaneId(1)))
    );
    assert_eq!(ix.get(Seq(1)), None);
    assert_eq!(ix.plan_compaction().map(|c| c.lane), Some(LaneId(2)));
}

#[test]
fn a_record_that_passed_or_started_copying_during_compaction_stays_where_it_was() {
    let mut ix = index();
    for seq in 1..=3 {
        ix.insert(put(&format!("k/{seq}"), seq, at(1, seq * 10, 10)))
            .unwrap();
    }
    ix.seal(LaneId(1), 1_600).unwrap();
    ix.insert(put("open", 4, at(3, 0, 10))).unwrap();
    let plan = ix.plan_compaction().unwrap();
    assert_eq!(plan.records.len(), 3);

    assert_eq!(ix.pass(Seq(1)), Ok(None));
    assert_eq!(ix.start_copy(Seq(2)), Ok(at(1, 20, 10)));
    let moves = vec![
        (Seq(1), at(3, 10, 10)),
        (Seq(2), at(3, 20, 10)),
        (Seq(3), at(3, 30, 10)),
        // A record of another lane, and a second move of one already moved: neither moves.
        (Seq(4), at(3, 40, 10)),
        (Seq(3), at(3, 50, 10)),
    ];
    // Lane 1 still holds the record being copied: not freed.
    assert_eq!(ix.finish_compaction(moves), Ok(None));
    assert_eq!(ix.get(Seq(4)).map(|r| r.location), Some(at(3, 0, 10)));
    assert_eq!(ix.get(Seq(1)), None);
    assert_eq!(ix.get(Seq(2)).map(|r| r.location), Some(at(1, 20, 10)));
    assert_eq!(ix.get(Seq(3)).map(|r| r.location), Some(at(3, 30, 10)));
    assert_eq!(ix.lookup("k/3"), live(3, at(3, 30, 10)));
    // Its copy lands: lane 1, sealed and compacted no more, is freed by the pass.
    assert_eq!(ix.pass(Seq(2)), Ok(Some(LaneId(1))));
    // The moved record lives in lane 3 and frees it with the lane's own record.
    assert_eq!(ix.pass(Seq(3)), Ok(None));
    assert_eq!(ix.pass(Seq(4)), Ok(None));
    assert_eq!(ix.seal(LaneId(3), 60), Ok(Some(LaneId(3))));
}

#[test]
fn a_compaction_not_planned_or_moving_into_its_own_lane_is_refused_and_moves_nothing() {
    let mut ix = index();
    assert_eq!(
        ix.finish_compaction(Vec::new()),
        Err(IndexError::NoCompaction)
    );
    ix.insert(put("a", 1, at(1, 0, 10))).unwrap();
    ix.insert(put("b", 2, at(1, 10, 10))).unwrap();
    ix.seal(LaneId(1), 1_600).unwrap();
    assert_eq!(ix.plan_compaction().map(|c| c.lane), Some(LaneId(1)));
    assert_eq!(
        ix.finish_compaction(vec![(Seq(1), at(2, 0, 10)), (Seq(2), at(1, 20, 10))]),
        Err(IndexError::MoveIntoCompactedLane {
            seq: Seq(2),
            lane: LaneId(1),
        })
    );
    assert_eq!(ix.get(Seq(1)).map(|r| r.location), Some(at(1, 0, 10)));
    assert_eq!(ix.get(Seq(2)).map(|r| r.location), Some(at(1, 10, 10)));
    // The compaction is still planned; ended with nothing moved, the lane stays and is planned
    // again.
    assert_eq!(ix.plan_compaction(), None);
    assert_eq!(ix.finish_compaction(Vec::new()), Ok(None));
    assert_eq!(ix.plan_compaction().map(|c| c.lane), Some(LaneId(1)));
}

#[test]
fn every_refusal_names_what_it_refused() {
    let cases = [
        (
            IndexError::Full { max_records: 7 },
            "the outbox index holds 7 records, its max_records",
        ),
        (
            IndexError::DuplicateSeq { seq: Seq(3) },
            "record 3 is already in the outbox index",
        ),
        (
            IndexError::UnknownSeq { seq: Seq(4) },
            "record 4 is not in the outbox index",
        ),
        (
            IndexError::WrongState {
                seq: Seq(5),
                state: State::Copying,
                wanted: State::Waiting,
            },
            "record 5 is copying, not waiting",
        ),
        (
            IndexError::WrongState {
                seq: Seq(5),
                state: State::Kept,
                wanted: State::Copying,
            },
            "record 5 is kept, not copying",
        ),
        (
            IndexError::WrongState {
                seq: Seq(5),
                state: State::Fenced,
                wanted: State::Waiting,
            },
            "record 5 is fenced, not waiting",
        ),
        (
            IndexError::OutOfKeyOrder {
                seq: Seq(9),
                key: "a/b".to_string(),
                older: Seq(2),
            },
            "record 9 of key \"a/b\" cannot pass before the key's older record 2",
        ),
        (
            IndexError::LaneSealed { lane: LaneId(6) },
            "lane 6 is sealed",
        ),
        (IndexError::NoCompaction, "no lane is being compacted"),
        (
            IndexError::MoveIntoCompactedLane {
                seq: Seq(8),
                lane: LaneId(1),
            },
            "record 8 cannot move into lane 1, the lane being compacted",
        ),
    ];
    for (error, message) in cases {
        assert_eq!(error.to_string(), message);
    }
}

/// A record carries the generation of the claim it was written under, which `get` shows whatever
/// state the record is in and wherever compaction moved it; one written under no claim shows 0.
#[test]
fn a_record_keeps_its_generation_and_get_shows_it() {
    let mut ix = index();
    ix.insert(put_at("k/a", 1, at(1, 0, 10), 7)).unwrap();
    ix.insert(put("k/b", 2, at(1, 10, 10))).unwrap();
    ix.restore(put_at("k/c", 3, at(1, 20, 10), u64::MAX))
        .unwrap();
    let generation = |ix: &OutboxIndex, seq| ix.get(Seq(seq)).map(|r| r.generation);
    assert_eq!(generation(&ix, 1), Some(7));
    assert_eq!(generation(&ix, 2), Some(0));
    assert_eq!(generation(&ix, 3), Some(u64::MAX));
    assert_eq!(generation(&ix, 4), None);

    ix.start_copy(Seq(1)).unwrap();
    assert_eq!(generation(&ix, 1), Some(7));
    ix.keep(Seq(1)).unwrap();
    assert_eq!(generation(&ix, 1), Some(7));
    ix.fence(Seq(3)).unwrap();
    assert_eq!(generation(&ix, 3), Some(u64::MAX));

    ix.seal(LaneId(1), 1_600).unwrap();
    ix.plan_compaction().unwrap();
    ix.finish_compaction(vec![(Seq(1), at(2, 0, 10)), (Seq(3), at(2, 10, 10))])
        .unwrap();
    assert_eq!(generation(&ix, 1), Some(7));
    assert_eq!(generation(&ix, 3), Some(u64::MAX));
    assert_eq!(ix.get(Seq(3)).map(|r| r.location), Some(at(2, 10, 10)));
}

/// A record is fenced from waiting or from being copied, and `get` then shows it fenced; a
/// fenced record, a kept one and one the index does not hold refuse it, naming the state it is
/// in and the one the fence needs, and are left as they were. A fenced record is not copied.
#[test]
fn a_waiting_or_copying_record_is_fenced_and_no_other_is() {
    let mut ix = index();
    for seq in 1..=4 {
        ix.insert(put(&format!("k/{seq}"), seq, at(1, seq * 10, 10)))
            .unwrap();
    }
    assert_eq!(ix.fence(Seq(1)), Ok(()));
    assert_eq!(ix.get(Seq(1)).map(|r| r.state), Some(State::Fenced));
    assert_eq!(State::Fenced.to_string(), "fenced");

    ix.start_copy(Seq(2)).unwrap();
    assert_eq!(ix.fence(Seq(2)), Ok(()));
    assert_eq!(ix.get(Seq(2)).map(|r| r.state), Some(State::Fenced));

    ix.start_copy(Seq(3)).unwrap();
    ix.keep(Seq(3)).unwrap();
    for (seq, state) in [(1, State::Fenced), (2, State::Fenced), (3, State::Kept)] {
        assert_eq!(
            ix.fence(Seq(seq)),
            Err(IndexError::WrongState {
                seq: Seq(seq),
                state,
                wanted: State::Waiting,
            })
        );
        assert_eq!(ix.get(Seq(seq)).map(|r| r.state), Some(state));
    }
    assert_eq!(
        ix.fence(Seq(9)),
        Err(IndexError::UnknownSeq { seq: Seq(9) })
    );

    // A fenced record is not copied, and nothing else about the record changes.
    assert_eq!(
        ix.start_copy(Seq(1)),
        Err(IndexError::WrongState {
            seq: Seq(1),
            state: State::Fenced,
            wanted: State::Waiting,
        })
    );
    let not_copying = Err(IndexError::WrongState {
        seq: Seq(1),
        state: State::Fenced,
        wanted: State::Copying,
    });
    assert_eq!(ix.fail_copy(Seq(1)), not_copying.clone());
    assert_eq!(ix.keep(Seq(1)), not_copying);
    assert_eq!(ix.get(Seq(1)).map(|r| r.location), Some(at(1, 10, 10)));
    assert_eq!(ix.get(Seq(4)).map(|r| r.state), Some(State::Waiting));
}

/// A key's lookup, and a listing, skip a fenced newest record and answer with the key's older
/// record that is not fenced, a tombstone too, or with nothing when every record of the key is
/// fenced; a fenced record older than the newest changes nothing; other keys are unaffected.
#[test]
fn a_fenced_record_is_never_served_and_the_key_falls_back_to_an_older_one_or_to_none() {
    let mut ix = index();
    ix.insert(put("k/a", 1, at(1, 0, 10))).unwrap();
    ix.insert(put("k/a", 2, at(1, 10, 10))).unwrap();
    ix.insert(delete("k/b", 3, at(1, 20, 5))).unwrap();
    ix.insert(put("k/b", 4, at(1, 25, 10))).unwrap();
    ix.insert(put("k/c", 5, at(1, 35, 10))).unwrap();
    ix.insert(put("k/d", 6, at(1, 45, 10))).unwrap();
    ix.insert(put("k/d", 7, at(1, 55, 10))).unwrap();
    ix.insert(put("k/d", 8, at(1, 65, 10))).unwrap();

    // The newest of k/a is fenced: the key reads as its older put.
    ix.fence(Seq(2)).unwrap();
    assert_eq!(ix.lookup("k/a"), live(1, at(1, 0, 10)));
    // The newest of k/b is fenced: the key reads as its older delete, a tombstone.
    ix.fence(Seq(4)).unwrap();
    assert_eq!(ix.lookup("k/b"), Some(Lookup::Tombstone { seq: Seq(3) }));
    // The only record of k/c is fenced: the key reads as none.
    ix.fence(Seq(5)).unwrap();
    assert_eq!(ix.lookup("k/c"), None);
    // The records of k/d: the middle one is fenced, and the newest still answers.
    ix.fence(Seq(7)).unwrap();
    assert_eq!(ix.lookup("k/d"), live(8, at(1, 65, 10)));
    // The newest two are fenced: the oldest answers, past the fenced ones in between.
    ix.fence(Seq(8)).unwrap();
    assert_eq!(ix.lookup("k/d"), live(6, at(1, 45, 10)));

    let listed: Vec<_> = ix.range("k/", None).collect();
    assert_eq!(
        listed,
        vec![
            (
                "k/a",
                Lookup::Live {
                    seq: Seq(1),
                    location: at(1, 0, 10)
                }
            ),
            ("k/b", Lookup::Tombstone { seq: Seq(3) }),
            (
                "k/d",
                Lookup::Live {
                    seq: Seq(6),
                    location: at(1, 45, 10)
                }
            ),
        ]
    );
    assert_eq!(keys(&ix, "k/", Some("k/a")), vec!["k/b", "k/d"]);
    assert_eq!(keys(&ix, "k/", Some("k/b")), vec!["k/d"]);
    assert_eq!(keys(&ix, "k/c", None), Vec::<&str>::new());
    assert_eq!(keys(&ix, "", None), vec!["k/a", "k/b", "k/d"]);

    // Every record of k/d fenced: the key is not listed, and reads as none.
    ix.fence(Seq(6)).unwrap();
    assert_eq!(ix.lookup("k/d"), None);
    assert_eq!(keys(&ix, "k/", None), vec!["k/a", "k/b"]);
}

/// A fenced record does not hold back the records of its key behind it: a newer record passes
/// while an older one is fenced, though one that is not fenced and has not passed still holds
/// it back. The operator's drop passes a fenced record itself, whichever of its key's records are
/// fenced, and it leaves the index.
#[test]
fn a_fenced_record_does_not_hold_back_the_records_behind_it_and_can_be_passed() {
    let mut ix = index();
    ix.insert(put("k", 1, at(1, 0, 10))).unwrap();
    ix.insert(put("k", 2, at(1, 10, 10))).unwrap();
    ix.insert(put("k", 3, at(1, 20, 10))).unwrap();
    ix.insert(put("k", 4, at(1, 30, 10))).unwrap();
    ix.fence(Seq(1)).unwrap();
    ix.fence(Seq(2)).unwrap();
    // Seq 3 is behind only fenced records: it passes. Seq 4 is behind seq 3, which has not.
    assert_eq!(
        ix.pass(Seq(4)),
        Err(IndexError::OutOfKeyOrder {
            seq: Seq(4),
            key: "k".to_string(),
            older: Seq(3),
        })
    );
    assert_eq!(ix.pass(Seq(3)), Ok(None));
    assert_eq!(ix.pass(Seq(4)), Ok(None));
    assert_eq!(ix.lookup("k"), None);
    // The records left are the two fenced ones, which the operator drops in either order.
    assert_eq!(ix.len(), 2);
    assert_eq!(ix.pass(Seq(2)), Ok(None));
    assert_eq!(ix.get(Seq(2)), None);
    assert_eq!(ix.pass(Seq(1)), Ok(None));
    assert!(ix.is_empty());
    assert_eq!(ix.records_under(""), 0);

    // A fenced record whose key's older record is also fenced, and a fenced record alone.
    ix.insert(put("a", 5, at(1, 40, 10))).unwrap();
    ix.insert(put("a", 6, at(1, 50, 10))).unwrap();
    ix.insert(put("b", 7, at(1, 60, 10))).unwrap();
    ix.fence(Seq(5)).unwrap();
    ix.fence(Seq(6)).unwrap();
    ix.fence(Seq(7)).unwrap();
    assert_eq!(ix.pass(Seq(7)), Ok(None));
    assert_eq!(ix.pass(Seq(6)), Ok(None));
    assert_eq!(ix.pass(Seq(5)), Ok(None));
    assert!(ix.is_empty());
}

/// A fenced record has not passed: the records under a prefix count it, as they count a kept one,
/// until it is passed.
#[test]
fn the_records_under_a_prefix_count_a_fenced_record_until_it_passes() {
    let mut ix = index();
    ix.insert(put("t/p/a", 1, at(1, 0, 10))).unwrap();
    ix.insert(put("t/p/a", 2, at(1, 10, 10))).unwrap();
    ix.insert(put("t/p/b", 3, at(1, 20, 10))).unwrap();
    ix.insert(put("t/q/a", 4, at(1, 30, 10))).unwrap();
    assert_eq!(ix.records_under("t/p/"), 3);
    ix.fence(Seq(1)).unwrap();
    ix.fence(Seq(3)).unwrap();
    assert_eq!(ix.records_under("t/p/"), 3);
    assert_eq!(ix.records_under("t/"), 4);
    // The key whose only record is fenced is not served, and is still counted.
    assert_eq!(ix.lookup("t/p/b"), None);
    assert_eq!(ix.pass(Seq(3)), Ok(None));
    assert_eq!(ix.records_under("t/p/"), 2);
    assert_eq!(ix.pass(Seq(1)), Ok(None));
    assert_eq!(ix.pass(Seq(2)), Ok(None));
    assert_eq!(ix.records_under("t/p/"), 0);
    assert_eq!(ix.records_under("t/"), 1);
}

/// A sealed lane whose live records are fenced, or kept and fenced, is compacted, whatever its
/// share of the file, as one of kept records is; a lane with one record that is neither, taking
/// more than its share, is not; and a fenced record is written forward with the rest.
#[test]
fn a_sealed_lane_of_fenced_records_is_compacted_as_one_of_kept_records_is() {
    let file = 1_600;
    let few = file / COMPACT_LIVE_DIVISOR;

    let mut ix = index();
    ix.insert(put("a", 1, at(1, 0, few + 1))).unwrap();
    ix.insert(put("b", 2, at(1, few + 1, few + 1))).unwrap();
    ix.seal(LaneId(1), file).unwrap();
    assert_eq!(ix.plan_compaction(), None);
    ix.fence(Seq(1)).unwrap();
    // One record is waiting: the live bytes are over the share, and not all are kept or fenced.
    assert_eq!(ix.plan_compaction(), None);
    ix.start_copy(Seq(2)).unwrap();
    ix.keep(Seq(2)).unwrap();
    assert_eq!(
        ix.plan_compaction(),
        Some(Compaction {
            lane: LaneId(1),
            records: vec![
                (Seq(1), at(1, 0, few + 1)),
                (Seq(2), at(1, few + 1, few + 1))
            ],
        })
    );
    assert_eq!(
        ix.finish_compaction(vec![
            (Seq(1), at(2, 0, few + 1)),
            (Seq(2), at(2, few + 1, few + 1)),
        ]),
        Ok(Some(LaneId(1)))
    );
    assert_eq!(ix.get(Seq(1)).map(|r| r.state), Some(State::Fenced));
    assert_eq!(ix.get(Seq(1)).map(|r| r.location), Some(at(2, 0, few + 1)));

    // A lane of a fenced record alone.
    let mut ix = index();
    ix.insert(put("a", 1, at(1, 0, file))).unwrap();
    ix.seal(LaneId(1), file).unwrap();
    assert_eq!(ix.plan_compaction(), None);
    ix.fence(Seq(1)).unwrap();
    assert_eq!(ix.plan_compaction().map(|c| c.lane), Some(LaneId(1)));
}
