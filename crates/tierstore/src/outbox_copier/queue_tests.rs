//! The copier's queue on its own: what it refuses, what a delete cancels, and when a retry may
//! start, with the time given by the test.

use std::num::NonZeroUsize;
use std::time::Duration;

use super::copy::Attempt;
use super::queue::Queue;
use super::{
    Action, CommitError, DropError, Failure, Group, Hold, Kept, KeptRecord, Passed, PutRecord,
    Record, Scope, Seq, Waits, WriteMode,
};
use crate::{Error, TreeDigest};

const MIN: Duration = Duration::from_secs(1);
const MAX: Duration = Duration::from_secs(60);

fn queue(max_records: usize) -> Queue {
    Queue::new(NonZeroUsize::new(max_records).unwrap())
}

fn record(seq: u64, key: &str, action: Action) -> Record {
    Record {
        seq: Seq(seq),
        key: key.to_owned(),
        group: Group("g".to_owned()),
        action,
        generation: 0,
    }
}

fn put(seq: u64, key: &str) -> Record {
    let body = PutRecord {
        mode: WriteMode::Create,
        len: 1,
        sha256: TreeDigest::of(b"x"),
    };
    record(seq, key, Action::Put(body))
}

fn delete(seq: u64, key: &str) -> Record {
    record(seq, key, Action::Delete)
}

fn seqs(records: &[Record]) -> Vec<u64> {
    records.iter().map(|record| record.seq.0).collect()
}

fn retry() -> Attempt {
    Attempt::Retry(Error::Unavailable("down".to_owned()))
}

/// A record whose number is not after the last one taken is refused, and named in the error.
#[test]
fn a_record_not_after_the_last_is_refused() {
    let mut queue = queue(10);
    let error = queue.commit(put(0, "k")).unwrap_err();
    let expected = CommitError::OutOfOrder {
        seq: Seq(0),
        key: "k".to_owned(),
        last: Seq(0),
    };
    assert_eq!(error, expected);
    assert_eq!(
        error.to_string(),
        "record Seq(0) of k is not after the last record committed, Seq(0)"
    );
    queue.commit(put(2, "k")).unwrap();
    for seq in [1, 2] {
        let error = queue.commit(put(seq, "j")).unwrap_err();
        assert!(matches!(
            error,
            CommitError::OutOfOrder { last: Seq(2), .. }
        ));
    }
    assert_eq!(queue.unpassed(), 1);
}

/// The queue holds at most `max_records` records, kept ones included; a record that passes makes
/// room.
#[test]
fn a_record_past_max_records_is_refused_until_one_passes() {
    let mut queue = queue(2);
    queue.commit(put(1, "a")).unwrap();
    queue.commit(put(2, "b")).unwrap();
    let error = queue.commit(put(3, "c")).unwrap_err();
    let expected = CommitError::Full {
        seq: Seq(3),
        key: "c".to_owned(),
        max: 2,
    };
    assert_eq!(error, expected);
    assert_eq!(
        error.to_string(),
        "the copier holds 2 records that have not passed; record Seq(3) of c is refused"
    );
    assert_eq!(seqs(&queue.start(0, 16)), [1, 2]);
    queue.finish(Seq(1), Attempt::Kept(Kept::Conflict), 0, MIN, MAX);
    assert!(queue.commit(put(3, "c")).is_err());
    queue.finish(Seq(2), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    queue.commit(put(3, "c")).unwrap();
    assert_eq!(queue.unpassed(), 2);
}

/// A delete cancels its key's waiting records, but not one in flight or kept: it waits behind
/// those, and a later delete of the key cancels it in turn.
#[test]
fn a_delete_does_not_cancel_a_record_in_flight_or_kept() {
    let mut queue = queue(10);
    queue.commit(put(1, "k")).unwrap();
    assert_eq!(seqs(&queue.start(0, 16)), [1]);
    queue.commit(put(2, "k")).unwrap();
    queue.commit(delete(3, "k")).unwrap();
    assert_eq!(queue.counts().cancelled, 1);
    assert_eq!(queue.start(0, 16), Vec::new());

    queue.finish(Seq(1), Attempt::Kept(Kept::Conflict), 0, MIN, MAX);
    assert_eq!(queue.start(0, 16), Vec::new());
    queue.commit(delete(4, "k")).unwrap();
    assert_eq!(queue.counts().cancelled, 2);
    let kept = KeptRecord {
        seq: Seq(1),
        key: "k".to_owned(),
        why: Kept::Conflict,
    };
    assert_eq!(queue.kept(), vec![kept]);
    assert_eq!(queue.unpassed(), 2);
    assert_eq!(queue.watermark(&Group("g".to_owned())), Seq(0));
}

/// A record whose attempt failed waits `retry_min`, then twice that, up to `retry_max`; a delete of
/// its key cancels it while it waits, and the delete starts at once.
#[test]
fn a_retry_waits_its_time_and_a_delete_cancels_it_while_it_waits() {
    let mut queue = queue(10);
    queue.commit(put(1, "k")).unwrap();
    assert_eq!(seqs(&queue.start(0, 16)), [1]);
    queue.finish(Seq(1), retry(), 0, MIN, MAX);
    assert_eq!(queue.next_due(), Some(1000));
    assert_eq!(queue.start(999, 16), Vec::new());
    assert_eq!(seqs(&queue.start(1000, 16)), [1]);
    queue.finish(Seq(1), retry(), 1000, MIN, MAX);
    assert_eq!(queue.next_due(), Some(3000));
    assert_eq!(queue.counts().failed_attempts, 2);

    queue.commit(delete(2, "k")).unwrap();
    assert_eq!(queue.next_due(), None);
    assert_eq!(seqs(&queue.start(0, 16)), [2]);
    assert_eq!(queue.counts().cancelled, 1);
}

/// The end of an attempt for a record that is not in flight (unknown, or not started) changes
/// nothing.
#[test]
fn the_end_of_an_attempt_not_in_flight_changes_nothing() {
    let mut queue = queue(10);
    queue.finish(Seq(7), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    queue.commit(put(1, "k")).unwrap();
    queue.finish(Seq(1), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    assert_eq!(queue.unpassed(), 1);
    assert_eq!(seqs(&queue.start(0, 1)), [1]);
}

/// At most `parallel` records are in flight, the lowest numbers first; a key's second record
/// starts only after its first has passed.
#[test]
fn records_start_in_sequence_order_one_per_key_up_to_the_parallel_limit() {
    let mut queue = queue(10);
    queue.commit(put(1, "a")).unwrap();
    queue.commit(put(2, "a")).unwrap();
    queue.commit(put(3, "b")).unwrap();
    queue.commit(put(4, "c")).unwrap();
    assert_eq!(seqs(&queue.start(0, 2)), [1, 3]);
    assert_eq!(queue.start(0, 2), Vec::new());
    queue.finish(Seq(1), Attempt::Passed(Passed::Same), 0, MIN, MAX);
    assert_eq!(seqs(&queue.start(0, 2)), [2]);
    queue.finish(Seq(3), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    assert_eq!(seqs(&queue.start(0, 2)), [4]);
}

/// The watermark of a group is the number before its first record that has not passed, or the
/// last number committed when none is left.
#[test]
fn the_watermark_of_a_group_is_before_its_first_unpassed_record() {
    let mut queue = queue(10);
    let (g, h) = (Group("g".to_owned()), Group("h".to_owned()));
    assert_eq!(queue.watermark(&g), Seq::ZERO);
    queue.commit(put(1, "a")).unwrap();
    let mut other = put(2, "b");
    other.group = h.clone();
    queue.commit(other).unwrap();
    queue.commit(put(3, "c")).unwrap();
    assert_eq!((queue.watermark(&g), queue.watermark(&h)), (Seq(0), Seq(1)));
    assert_eq!(seqs(&queue.start(0, 16)), [1, 2, 3]);
    queue.finish(Seq(3), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    assert_eq!(queue.watermark(&g), Seq(0));
    queue.finish(Seq(1), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    assert_eq!((queue.watermark(&g), queue.watermark(&h)), (Seq(3), Seq(1)));
    queue.finish(Seq(2), Attempt::Passed(Passed::Deleted), 0, MIN, MAX);
    assert_eq!(queue.watermark(&h), Seq(3));
    assert_eq!(queue.counts().deleted, 1);
}

/// A record the node lost passes as lost and is never started, whether it waits for its first
/// attempt or for a retry; one in flight, or one not held, is not lost.
#[test]
fn a_lost_record_passes_as_lost_unless_its_copy_is_in_flight() {
    let mut queue = queue(10);
    for (seq, key) in [(1, "a"), (2, "b"), (3, "c")] {
        queue.commit(put(seq, key)).unwrap();
    }
    assert_eq!(seqs(&queue.start(0, 2)), [1, 2]);
    queue.finish(Seq(2), retry(), 0, MIN, MAX);
    assert!(!queue.lose(Seq(1)), "in flight");
    assert!(queue.lose(Seq(2)), "waiting for its retry");
    assert!(queue.lose(Seq(3)), "waiting for its first attempt");
    assert!(!queue.lose(Seq(3)), "no longer held");
    assert!(!queue.lose(Seq(9)), "never held");
    assert_eq!(queue.next_due(), None);
    assert_eq!(queue.start(MAX.as_millis() as u64, 16), Vec::new());
    assert_eq!(
        queue.take_passed(),
        [(Seq(2), Passed::Lost), (Seq(3), Passed::Lost)]
    );
    assert_eq!(queue.counts().lost, 2);
    assert_eq!(queue.unpassed(), 1);
}

/// The upstream refuses the copies from an attempt that fails for a reason that can pass until
/// one ends with the upstream's answer: a copy made or found the same, or a record kept for an
/// answer that will not change. A body that does not read back is not the upstream's answer.
#[test]
fn the_upstream_refuses_from_a_failed_attempt_until_one_is_answered() {
    let mut queue = queue(10);
    assert!(!queue.refusing());
    for (seq, key) in [(1, "a"), (2, "b"), (3, "c"), (4, "d")] {
        queue.commit(put(seq, key)).unwrap();
    }
    assert_eq!(seqs(&queue.start(0, 16)), [1, 2, 3, 4]);
    queue.finish(Seq(1), retry(), 0, MIN, MAX);
    assert!(queue.refusing());
    let unread = Kept::ReadBack(Error::Other("short".to_owned()));
    queue.finish(Seq(2), Attempt::Kept(unread), 0, MIN, MAX);
    assert!(queue.refusing(), "a body that does not read back");
    queue.finish(Seq(3), Attempt::Kept(Kept::Conflict), 0, MIN, MAX);
    assert!(!queue.refusing(), "a conflict is the upstream's answer");
    assert_eq!(seqs(&queue.start(1000, 16)), [1]);
    queue.finish(Seq(1), retry(), 1000, MIN, MAX);
    assert!(queue.refusing());
    queue.finish(Seq(4), Attempt::Passed(Passed::Created), 1000, MIN, MAX);
    assert!(!queue.refusing());
}

/// A put of `key` numbered `seq` in the group `group`.
fn put_in(seq: u64, key: &str, group: &str) -> Record {
    Record {
        group: Group(group.to_owned()),
        ..put(seq, key)
    }
}

fn scope(group: &str) -> Scope {
    Scope::Group(Group(group.to_owned()))
}

/// 5.2 and 5.3: a barrier numbered `n` is held by the records of its group, or by every record,
/// and by those of its own key in any group, numbered up to `n`, and by none after it; a kept
/// record among them holds it as kept, and the count names every one that has not passed.
#[test]
fn a_barrier_is_held_by_the_records_of_its_group_and_its_key_up_to_its_number() {
    let mut queue = queue(10);
    assert_eq!(queue.last(), Seq::ZERO);
    queue.commit(put_in(1, "k1", "g")).unwrap();
    queue.commit(put_in(2, "k2", "h")).unwrap();
    queue.commit(put_in(3, "k3", "g")).unwrap();
    assert_eq!(queue.last(), Seq(3));
    let (g, h) = (scope("g"), scope("h"));
    assert_eq!(queue.hold(&g, None, Seq(3)), Some(Hold::Waiting));
    assert_eq!(queue.hold(&g, None, Seq::ZERO), None);
    assert_eq!(queue.hold(&scope("none"), None, Seq(3)), None);
    assert_eq!(
        queue.hold(&scope("none"), Some("k2"), Seq(3)),
        Some(Hold::Waiting)
    );
    assert_eq!(queue.hold(&scope("none"), Some("k2"), Seq(1)), None);
    assert_eq!(queue.hold(&scope("none"), Some("absent"), Seq(3)), None);
    assert_eq!(queue.hold(&Scope::All, None, Seq(3)), Some(Hold::Waiting));
    let none = Waits::default();
    assert_eq!(
        queue.waits(&g, None, Seq(3)),
        Waits {
            unpassed: 2,
            ..none.clone()
        }
    );
    assert_eq!(
        queue.waits(&g, None, Seq(2)),
        Waits {
            unpassed: 1,
            ..none.clone()
        }
    );
    assert_eq!(queue.waits(&g, Some("k2"), Seq(3)).unpassed, 3);
    assert_eq!(queue.waits(&Scope::All, None, Seq(2)).unpassed, 2);

    assert_eq!(seqs(&queue.start(0, 10)), [1, 2, 3]);
    queue.finish(Seq(1), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    queue.finish(Seq(2), Attempt::Kept(Kept::Conflict), 0, MIN, MAX);
    let kept = KeptRecord {
        seq: Seq(2),
        key: "k2".to_owned(),
        why: Kept::Conflict,
    };
    assert_eq!(queue.hold(&g, None, Seq(3)), Some(Hold::Waiting));
    assert_eq!(
        queue.waits(&g, None, Seq(3)),
        Waits {
            unpassed: 1,
            ..none
        }
    );
    let held = Some(Hold::Kept);
    assert_eq!(queue.hold(&g, Some("k2"), Seq(3)), held);
    assert_eq!(queue.hold(&h, None, Seq(3)), held);
    assert_eq!(queue.hold(&h, None, Seq(1)), None);
    assert_eq!(queue.hold(&Scope::All, None, Seq(3)), held);
    let all = Waits {
        unpassed: 2,
        kept: vec![kept],
    };
    assert_eq!(queue.waits(&Scope::All, None, Seq(3)), all);

    queue.finish(Seq(3), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    assert_eq!(queue.hold(&g, None, Seq(3)), None);
    assert_eq!(queue.hold(&h, None, Seq(3)), held);
    assert_eq!(queue.last(), Seq(3));
}

/// A queue whose every record has passed holds no barrier, of every record or of a key.
#[test]
fn a_barrier_of_every_record_on_an_empty_queue_is_not_held() {
    let mut queue = queue(10);
    queue.commit(put_in(1, "k1", "g")).unwrap();
    assert_eq!(seqs(&queue.start(0, 10)), [1]);
    queue.finish(Seq(1), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    assert_eq!(queue.hold(&Scope::All, Some("k1"), Seq(1)), None);
    assert_eq!(
        queue.waits(&Scope::All, Some("k1"), Seq(1)),
        Waits::default()
    );
}

/// 5.2: a kept record is dropped: it passes as dropped (counted so, and handed to the outbox that
/// writes its passing), is out of the kept list and the groups, and the next record of its key
/// starts. The answer is the record as it was kept.
#[test]
fn a_kept_record_is_dropped_and_lets_the_next_record_of_its_key_start() {
    let mut queue = queue(10);
    queue.commit(put(1, "k")).unwrap();
    queue.commit(put(2, "k")).unwrap();
    assert_eq!(seqs(&queue.start(0, 16)), [1]);
    let refused = Kept::Refused(Error::Denied("no".to_owned()));
    queue.finish(Seq(1), Attempt::Kept(refused.clone()), 0, MIN, MAX);
    assert_eq!(queue.start(0, 16), Vec::new());

    let dropped = queue.drop_kept(Seq(1)).unwrap();
    let expected = KeptRecord {
        seq: Seq(1),
        key: "k".to_owned(),
        why: refused,
    };
    assert_eq!(dropped, expected);
    assert_eq!(queue.kept(), Vec::new());
    assert_eq!(queue.take_passed(), vec![(Seq(1), Passed::Dropped)]);
    assert_eq!(queue.counts().dropped, 1);
    assert_eq!(queue.unpassed(), 1);
    assert_eq!(queue.hold(&scope("g"), None, Seq(1)), None);
    assert_eq!(seqs(&queue.start(0, 16)), [2]);
}

/// Only a kept record is dropped: a record waiting or in flight is refused as not kept and stays
/// as it was, and a number the queue does not hold, or one that passed, is refused as not held.
#[test]
fn only_a_kept_record_is_dropped() {
    let mut queue = queue(10);
    queue.commit(put(1, "a")).unwrap();
    queue.commit(put(2, "a")).unwrap();
    assert_eq!(queue.drop_kept(Seq(2)), Err(DropError::NotKept));
    assert_eq!(seqs(&queue.start(0, 16)), [1]);
    assert_eq!(queue.drop_kept(Seq(1)), Err(DropError::NotKept));
    assert_eq!(queue.drop_kept(Seq(9)), Err(DropError::NotHeld));
    queue.finish(Seq(1), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    assert_eq!(queue.drop_kept(Seq(1)), Err(DropError::NotHeld));
    assert_eq!(queue.unpassed(), 1);
    assert_eq!(queue.counts().dropped, 0);
    assert_eq!(
        DropError::NotHeld.to_string(),
        "no record of that number that has not passed"
    );
    assert_eq!(
        DropError::NotKept.to_string(),
        "the record is not kept: only a kept record is dropped"
    );
}

/// 7.2: each attempt that does not pass its record is counted once by why: the answers that are
/// tried again by their own reasons, and the three ways a record is kept.
#[test]
fn each_failed_attempt_is_counted_once_by_its_reason() {
    let mut queue = queue(20);
    let attempts = [
        (
            Attempt::Retry(Error::Unavailable("a".to_owned())),
            Failure::Unavailable,
        ),
        (
            Attempt::Retry(Error::SlowDown("a".to_owned())),
            Failure::SlowDown,
        ),
        (
            Attempt::Retry(Error::Conflict("a".to_owned())),
            Failure::UpstreamConflict,
        ),
        (Attempt::Retry(Error::Full("a".to_owned())), Failure::Full),
        (
            Attempt::Retry(Error::NotFound("a".to_owned())),
            Failure::NotFound,
        ),
        (
            Attempt::Kept(Kept::Refused(Error::Denied("a".to_owned()))),
            Failure::Refused,
        ),
        (
            Attempt::Kept(Kept::ReadBack(Error::Other("a".to_owned()))),
            Failure::ReadBack,
        ),
        (Attempt::Kept(Kept::Conflict), Failure::Exists),
    ];
    for (at, (attempt, _)) in attempts.iter().enumerate() {
        let seq = at as u64 + 1;
        queue.commit(put(seq, &format!("k{seq}"))).unwrap();
        assert_eq!(seqs(&queue.start(0, 16)), [seq]);
        queue.finish(Seq(seq), attempt.clone(), 0, MIN, MAX);
    }
    queue.commit(put(9, "ok")).unwrap();
    assert_eq!(seqs(&queue.start(0, 16)), [9]);
    queue.finish(Seq(9), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    let counts = queue.counts();
    assert_eq!(counts.failures, [1; 8]);
    for (_, why) in attempts {
        assert_eq!(counts.failures[why as usize], 1, "{}", why.label());
    }
    assert_eq!(counts.failed_attempts, 5);
    assert_eq!(counts.created, 1);
}

/// A record that passes as fenced is counted as fenced, leaves the queue with no failure counted
/// and nothing kept, moves the group's watermark, and lets the next record of its key start; the
/// upstream's answer (a `HEAD`) was not a refusal.
#[test]
fn a_fenced_record_passes_and_lets_the_next_record_of_its_key_start() {
    let mut queue = queue(10);
    queue.commit(put(1, "a")).unwrap();
    queue.commit(put(2, "k")).unwrap();
    queue.commit(put(3, "k")).unwrap();
    assert_eq!(seqs(&queue.start(0, 2)), [1, 2]);
    queue.finish(Seq(1), retry(), 0, MIN, MAX);
    assert!(queue.refusing());

    queue.finish(Seq(2), Attempt::Passed(Passed::Fenced(4)), 0, MIN, MAX);
    assert!(!queue.refusing());
    let counts = queue.counts();
    assert_eq!((counts.fenced, counts.created), (1, 0));
    assert_eq!(counts.failures.iter().sum::<u64>(), 1);
    assert_eq!(queue.take_passed(), vec![(Seq(2), Passed::Fenced(4))]);
    assert!(queue.kept().is_empty());
    assert_eq!(seqs(&queue.start(0, 16)), [3]);
    queue.finish(Seq(3), Attempt::Passed(Passed::Created), 0, MIN, MAX);
    assert_eq!(queue.unpassed(), 1);
}
