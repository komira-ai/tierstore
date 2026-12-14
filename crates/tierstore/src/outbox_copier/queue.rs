//! The records the copier holds and the rules of which one may start: sequence order, one record
//! of a key at a time, the retry times, the cancellations of a delete, the watermarks and what a
//! barrier still waits for. No I/O and no clock: the caller gives the time.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroUsize;
use std::time::Duration;

use super::copy::Attempt;
use super::{
    Action, CommitError, Counts, DropError, Failure, Group, Hold, Kept, KeptRecord, Passed, Record,
    Scope, Seq, Waits,
};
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
    /// The records kept for the operator, each with its group.
    kept: BTreeMap<Seq, (Group, KeptRecord)>,
    /// The records that may start now.
    ready: BTreeSet<Seq>,
    /// The records that may start at a time to come, by that time.
    delayed: BTreeSet<(u64, Seq)>,
    in_flight: usize,
    counts: Counts,
    /// The records that passed since [`Queue::take_passed`] was last called, in the order they
    /// passed: at most one entry per record taken since then.
    passed: Vec<(Seq, Passed)>,
    /// Whether the last attempt that ended with the upstream's answer failed for a reason that
    /// can pass.
    refusing: bool,
}

impl Queue {
    pub(super) fn new(max_records: NonZeroUsize) -> Self {
        Self {
            max_records,
            last: Seq::ZERO,
            records: BTreeMap::new(),
            keys: BTreeMap::new(),
            groups: BTreeMap::new(),
            kept: BTreeMap::new(),
            ready: BTreeSet::new(),
            delayed: BTreeSet::new(),
            in_flight: 0,
            counts: Counts::default(),
            passed: Vec::new(),
            refusing: false,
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
            let waiting: Vec<Seq> = chain.copied().filter(|seq| self.is_waiting(*seq)).collect();
            let records = &mut self.records;
            let waiting: Vec<(Seq, Entry)> = waiting
                .iter()
                .filter_map(|seq| records.remove_entry(seq))
                .collect();
            for (seq, entry) in waiting {
                self.cancel(seq, entry);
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
        let free = parallel.saturating_sub(self.in_flight);
        let ready = &mut self.ready;
        let records = &mut self.records;
        let started: Vec<Record> = (0..free)
            .map_while(|_| ready.pop_first())
            .filter_map(|seq| {
                let entry = records.get_mut(&seq)?;
                entry.state = State::InFlight;
                Some(entry.record.clone())
            })
            .collect();
        self.in_flight += started.len();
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
        let Some(mut entry) = self.records.remove(&seq) else {
            return;
        };
        if entry.state != State::InFlight {
            self.records.insert(seq, entry);
            return;
        }
        self.in_flight -= 1;
        match attempt {
            Attempt::Passed(how) => {
                self.refusing = false;
                self.pass(seq, entry.record, how);
            }
            Attempt::Kept(why) => {
                self.failed(Failure::of_kept(&why));
                // A body that does not read back is the node's, not the upstream's answer.
                self.refusing &= matches!(why, Kept::ReadBack(_));
                let kept = KeptRecord {
                    seq,
                    key: entry.record.key.clone(),
                    why: why.clone(),
                };
                self.kept.insert(seq, (entry.record.group.clone(), kept));
                entry.state = State::Kept(why);
                self.records.insert(seq, entry);
            }
            Attempt::Retry(error) => {
                self.failed(Failure::of_retry(&error));
                self.refusing = true;
                self.counts.failed_attempts += 1;
                if self.deleted_later(&entry.record.key, seq) {
                    self.pass(seq, entry.record, Passed::Cancelled);
                    return;
                }
                entry.failures = entry.failures.saturating_add(1);
                let wait = retry_delay(retry_min, retry_max, entry.failures);
                let wait = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
                let due = now.saturating_add(wait);
                entry.state = State::Waiting { due: Some(due) };
                self.delayed.insert((due, seq));
                self.records.insert(seq, entry);
            }
        }
    }

    /// The highest number up to which every record of `group` has passed.
    pub(super) fn watermark(&self, group: &Group) -> Seq {
        let first = self.groups.get(group).and_then(BTreeSet::first);
        first.map_or(self.last, |&Seq(first)| Seq(first.saturating_sub(1)))
    }

    /// The number of the last record committed.
    pub(super) fn last(&self) -> Seq {
        self.last
    }

    /// What holds a barrier that waits for the records of `scope` and of `key` numbered up to
    /// `upto`: one such record kept for the operator, or else one not passed yet.
    /// It looks only at the first record of the group and of the key, and at the kept records.
    pub(super) fn hold(&self, scope: &Scope, key: Option<&str>, upto: Seq) -> Option<Hold> {
        let mut kept = self.kept.range(..=upto).map(|(_, kept)| kept);
        if kept.any(|(group, record)| scope.holds(group, key, &record.key)) {
            return Some(Hold::Kept);
        }
        let first = match scope {
            Scope::All => self.records.keys().next(),
            Scope::Group(group) => self.groups.get(group).and_then(BTreeSet::first),
        };
        let first_of_key = key.and_then(|key| self.keys.get(key)?.front());
        let waiting = [first, first_of_key]
            .into_iter()
            .flatten()
            .any(|seq| *seq <= upto);
        waiting.then_some(Hold::Waiting)
    }

    /// The records of `scope` and of `key` numbered up to `upto` that have not passed, counted,
    /// with the kept ones among them in sequence order.
    pub(super) fn waits(&self, scope: &Scope, key: Option<&str>, upto: Seq) -> Waits {
        let of_key = key.and_then(|key| self.keys.get(key)).into_iter().flatten();
        let mut seqs: BTreeSet<Seq> = of_key.copied().filter(|seq| *seq <= upto).collect();
        match scope {
            Scope::All => seqs.extend(self.records.range(..=upto).map(|(seq, _)| *seq)),
            Scope::Group(group) => {
                let of_group = self.groups.get(group).into_iter().flatten();
                seqs.extend(of_group.copied().take_while(|seq| *seq <= upto));
            }
        }
        let kept = self.kept.iter().filter(|(seq, _)| seqs.contains(seq));
        Waits {
            unpassed: seqs.len(),
            kept: kept.map(|(_, (_, record))| record.clone()).collect(),
        }
    }

    /// The records kept for the operator, in sequence order.
    pub(super) fn kept(&self) -> Vec<KeptRecord> {
        self.kept
            .values()
            .map(|(_, record)| record.clone())
            .collect()
    }

    pub(super) fn refusing(&self) -> bool {
        self.refusing
    }

    /// Passes record `seq` as lost, unless its copy is in flight or it is not held: whether it
    /// did.
    pub(super) fn lose(&mut self, seq: Seq) -> bool {
        let Some(entry) = self.records.remove(&seq) else {
            return false;
        };
        if entry.state == State::InFlight {
            self.records.insert(seq, entry);
            return false;
        }
        self.forget(seq, entry, Passed::Lost);
        true
    }

    /// Passes the record `seq`, which is kept, as dropped, and gives it as it was kept.
    pub(super) fn drop_kept(&mut self, seq: Seq) -> Result<KeptRecord, DropError> {
        let Some(entry) = self.records.remove(&seq) else {
            return Err(DropError::NotHeld);
        };
        let State::Kept(why) = &entry.state else {
            self.records.insert(seq, entry);
            return Err(DropError::NotKept);
        };
        let dropped = KeptRecord {
            seq,
            key: entry.record.key.clone(),
            why: why.clone(),
        };
        self.pass(seq, entry.record, Passed::Dropped);
        Ok(dropped)
    }

    pub(super) fn unpassed(&self) -> usize {
        self.records.len()
    }

    pub(super) fn counts(&self) -> Counts {
        self.counts
    }

    pub(super) fn take_passed(&mut self) -> Vec<(Seq, Passed)> {
        std::mem::take(&mut self.passed)
    }

    /// Counts an attempt that failed for `why`.
    fn failed(&mut self, why: Failure) {
        let count = &mut self.counts.failures[why as usize];
        *count = count.saturating_add(1);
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

    /// Passes record `seq`, taken out of `records` while it was waiting, as cancelled.
    fn cancel(&mut self, seq: Seq, entry: Entry) {
        self.forget(seq, entry, Passed::Cancelled);
    }

    /// Passes record `seq`, taken out of `records` while it was not in flight, as `how`.
    fn forget(&mut self, seq: Seq, entry: Entry, how: Passed) {
        self.ready.remove(&seq);
        if let State::Waiting { due: Some(due) } = entry.state {
            self.delayed.remove(&(due, seq));
        }
        self.pass(seq, entry.record, how);
    }

    /// Forgets record `seq`, already taken out of `records`, which passed as `how`, and lets the
    /// next record of its key start.
    fn pass(&mut self, seq: Seq, record: Record, how: Passed) {
        let count = match how {
            Passed::Created => &mut self.counts.created,
            Passed::Same => &mut self.counts.same,
            Passed::Cancelled => &mut self.counts.cancelled,
            Passed::Deleted => &mut self.counts.deleted,
            Passed::Lost => &mut self.counts.lost,
            Passed::Dropped => &mut self.counts.dropped,
            Passed::Fenced(_) => &mut self.counts.fenced,
        };
        *count += 1;
        self.passed.push((seq, how));
        self.kept.remove(&seq);
        let Record { key, group, .. } = record;
        // Every record is in its group's set and its key's chain, so neither entry is made here.
        let seqs = self.groups.entry(group.clone()).or_default();
        seqs.remove(&seq);
        if seqs.is_empty() {
            self.groups.remove(&group);
        }
        let chain = self.keys.entry(key.clone()).or_default();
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
