//! The records the copier holds and the rules of which one may start: sequence order, one record
//! of a key at a time, the retry times, the cancellations of a delete and the watermarks. No I/O
//! and no clock: the caller gives the time.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroUsize;
use std::time::Duration;

use super::copy::Attempt;
use super::{Action, CommitError, Counts, Group, Kept, KeptRecord, Passed, Record, Seq};
use crate::entry_reconciler::retry_delay;

/// Where a record is in its copy.
#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    /// Not in flight: it starts when it is the first record of its key and `due` has come
    /// (`None`: at once).
    Waiting { due: Option<u64> },
    /// An attempt is in flight.
    InFlight,
    /// Kept for the operator.
    Kept(Kept),
}

struct Entry {
    record: Record,
    state: State,
    /// How many attempts in a row have failed.
    failures: u32,
}

/// The records that have not passed, and the indexes over them. Every map holds at most one entry
/// per record, and there are at most `max_records` records.
///
/// Only the first record of a key is ever started, so a record that is not first is waiting with
/// no retry time, and only a first record is in `ready` or `delayed`.
pub(super) struct Queue {
    max_records: NonZeroUsize,
    /// The last number committed.
    last: Seq,
    records: BTreeMap<Seq, Entry>,
    /// Each key's records, in sequence order; the first is the only one that may run.
    keys: BTreeMap<String, VecDeque<Seq>>,
    /// Each group's records.
    groups: BTreeMap<Group, BTreeSet<Seq>>,
    /// The records that may start now.
    ready: BTreeSet<Seq>,
    /// The records that may start at a time to come, by that time.
    delayed: BTreeSet<(u64, Seq)>,
    in_flight: usize,
    counts: Counts,
}

impl Queue {
    pub(super) fn new(max_records: NonZeroUsize) -> Self {
        Self {
            max_records,
            last: Seq::ZERO,
            records: BTreeMap::new(),
            keys: BTreeMap::new(),
            groups: BTreeMap::new(),
            ready: BTreeSet::new(),
            delayed: BTreeSet::new(),
            in_flight: 0,
            counts: Counts::default(),
        }
    }

    /// Takes `record`; a delete first cancels its key's records that are waiting (neither in
    /// flight nor kept).
    pub(super) fn commit(&mut self, record: Record) -> Result<(), CommitError> {
        if record.seq <= self.last {
            return Err(CommitError::OutOfOrder {
                seq: record.seq,
                key: record.key,
                last: self.last,
            });
        }
        if self.records.len() >= self.max_records.get() {
            return Err(CommitError::Full {
                seq: record.seq,
                key: record.key,
                max: self.max_records.get(),
            });
        }
        if record.action == Action::Delete {
            let chain = self.keys.get(&record.key).into_iter().flatten();
            let waiting: Vec<Seq> = chain
                .copied()
                .filter(|seq| self.is_waiting(*seq))
                .collect();
            for seq in waiting {
                self.cancel(seq);
            }
        }
        let seq = record.seq;
        self.last = seq;
        let chain = self.keys.entry(record.key.clone()).or_default();
        chain.push_back(seq);
        if chain.len() == 1 {
            self.ready.insert(seq);
        }
        let group = self.groups.entry(record.group.clone()).or_default();
        group.insert(seq);
        let state = State::Waiting { due: None };
        let entry = Entry {
            record,
            state,
            failures: 0,
        };
        self.records.insert(seq, entry);
        Ok(())
    }

    /// The records that start now, at most so many that `parallel` are in flight, in sequence
    /// order; each is in flight until [`Queue::finish`].
    pub(super) fn start(&mut self, now: u64, parallel: usize) -> Vec<Record> {
        while let Some(&(due, seq)) = self.delayed.first() {
            if due > now {
                break;
            }
            self.delayed.remove(&(due, seq));
            self.ready.insert(seq);
        }
        let mut started = Vec::new();
        while self.in_flight < parallel {
            let Some(seq) = self.ready.pop_first() else {
                break;
            };
            if let Some(entry) = self.records.get_mut(&seq) {
                entry.state = State::InFlight;
                self.in_flight += 1;
                started.push(entry.record.clone());
            }
        }
        started
    }

    /// The time the first record that waits for a retry may start.
    pub(super) fn next_due(&self) -> Option<u64> {
        self.delayed.first().map(|&(due, _)| due)
    }

    /// The end of the attempt of record `seq`, at `now`: it passes, is kept, or waits its retry
    /// delay (`retry_min` doubling to `retry_max`), unless a delete of its key waits behind it, in
    /// which case it is cancelled. A record that is not in flight is left as it is.
    pub(super) fn finish(
        &mut self,
        seq: Seq,
        attempt: Attempt,
        now: u64,
        retry_min: Duration,
        retry_max: Duration,
    ) {
        let Some(entry) = self.records.get_mut(&seq) else {
            return;
        };
        if entry.state != State::InFlight {
            return;
        }
        self.in_flight -= 1;
        match attempt {
            Attempt::Passed(how) => self.pass(seq, how),
            Attempt::Kept(why) => entry.state = State::Kept(why),
            Attempt::Retry(_) => {
                self.counts.failed_attempts += 1;
                entry.failures = entry.failures.saturating_add(1);
                let wait = retry_delay(retry_min, retry_max, entry.failures);
                let wait = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
                let due = now.saturating_add(wait);
                entry.state = State::Waiting { due: Some(due) };
                let key = entry.record.key.clone();
                if self.deleted_later(&key, seq) {
                    self.pass(seq, Passed::Cancelled);
                } else {
                    self.delayed.insert((due, seq));
                }
            }
        }
    }

    /// The highest number up to which every record of `group` has passed.
    pub(super) fn watermark(&self, group: &Group) -> Seq {
        let first = self.groups.get(group).and_then(BTreeSet::first);
        first.map_or(self.last, |&Seq(first)| Seq(first.saturating_sub(1)))
    }

    pub(super) fn kept(&self) -> Vec<KeptRecord> {
        let kept = self.records.iter().filter_map(|(&seq, entry)| match &entry.state {
            State::Kept(why) => Some(KeptRecord {
                seq,
                key: entry.record.key.clone(),
                why: why.clone(),
            }),
            State::Waiting { .. } | State::InFlight => None,
        });
        kept.collect()
    }

    pub(super) fn unpassed(&self) -> usize {
        self.records.len()
    }

    pub(super) fn counts(&self) -> Counts {
        self.counts
    }

    fn is_waiting(&self, seq: Seq) -> bool {
        let state = self.records.get(&seq).map(|entry| &entry.state);
        matches!(state, Some(State::Waiting { .. }))
    }

    /// Whether a delete of `key` comes after record `seq`.
    fn deleted_later(&self, key: &str, seq: Seq) -> bool {
        let later = self.keys.get(key).into_iter().flatten();
        later.filter(|&&other| other > seq).any(|other| {
            let action = self.records.get(other).map(|entry| entry.record.action);
            action == Some(Action::Delete)
        })
    }

    /// Passes a waiting record as cancelled.
    fn cancel(&mut self, seq: Seq) {
        self.ready.remove(&seq);
        self.delayed.retain(|&(_, other)| other != seq);
        self.pass(seq, Passed::Cancelled);
    }

    /// Forgets record `seq`, which passed as `how`, and lets the next record of its key start.
    fn pass(&mut self, seq: Seq, how: Passed) {
        let Some(entry) = self.records.remove(&seq) else {
            return;
        };
        let count = match how {
            Passed::Created => &mut self.counts.created,
            Passed::Same => &mut self.counts.same,
            Passed::Cancelled => &mut self.counts.cancelled,
            Passed::Deleted => &mut self.counts.deleted,
        };
        *count += 1;
        let Record { key, group, .. } = entry.record;
        if let Some(seqs) = self.groups.get_mut(&group) {
            seqs.remove(&seq);
            if seqs.is_empty() {
                self.groups.remove(&group);
            }
        }
        if let Some(chain) = self.keys.get_mut(&key) {
            let was_first = chain.front() == Some(&seq);
            chain.retain(|&other| other != seq);
            match chain.front() {
                None => {
                    self.keys.remove(&key);
                }
                Some(&next) if was_first => {
                    self.ready.insert(next);
                }
                Some(_) => {}
            }
        }
    }
}
