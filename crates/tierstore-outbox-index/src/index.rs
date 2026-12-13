//! [`OutboxIndex`]: the records, by sequence number and by key, and the lanes they lie in.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::Arc;

use crate::error::IndexError;
use crate::lanes::{Lane, Live, wants_compaction};
use crate::types::{Kind, LaneId, Location, Lookup, Record, RecordView, Seq, State};

/// A record in the index.
#[derive(Debug)]
struct Slot {
    key: Arc<str>,
    kind: Kind,
    location: Location,
    generation: u64,
    state: State,
}

impl Slot {
    fn lookup(&self, seq: Seq) -> Lookup {
        match self.kind {
            Kind::Put => Lookup::Live {
                seq,
                location: self.location,
            },
            Kind::Delete => Lookup::Tombstone { seq },
        }
    }
}

/// A lane to compact, and its live records, in sequence order, as [`OutboxIndex::plan_compaction`]
/// names them: the caller writes each record's bytes forward into a current lane and hands the new
/// locations to [`OutboxIndex::finish_compaction`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compaction {
    /// The lane being compacted.
    pub lane: LaneId,
    /// Its live records and where each lies in it.
    pub records: Vec<(Seq, Location)>,
}

/// The outbox's records that have not passed (`docs/design/ack-levels.md` 6.3): by sequence
/// number, by key in key order, and by lane.
///
/// A record enters by [`OutboxIndex::insert`] (a new put or delete) or [`OutboxIndex::restore`]
/// (replay) and leaves when it passes ([`OutboxIndex::pass`]). Every change that the index refuses
/// leaves it as it was.
#[derive(Debug)]
pub struct OutboxIndex {
    max_records: usize,
    records: BTreeMap<Seq, Slot>,
    keys: BTreeMap<Arc<str>, BTreeSet<Seq>>,
    lanes: BTreeMap<LaneId, Lane>,
    compacting: Option<LaneId>,
}

impl OutboxIndex {
    /// An empty index that takes at most `max_records` new records (`[local_cache.outbox]
    /// max_records`, 7.3).
    pub fn new(max_records: usize) -> Self {
        Self {
            max_records,
            records: BTreeMap::new(),
            keys: BTreeMap::new(),
            lanes: BTreeMap::new(),
            compacting: None,
        }
    }

    /// The bound on new records.
    pub fn max_records(&self) -> usize {
        self.max_records
    }

    /// The records in the index: puts and tombstones, kept ones included.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether every record has passed.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Takes a record just committed to its lane, waiting for its copy. Refused with
    /// [`IndexError::Full`] while the index holds `max_records` or more, so a new put past the
    /// bound is never in the outbox; with [`IndexError::DuplicateSeq`] for a sequence number the
    /// index holds; and with [`IndexError::LaneSealed`] for a lane its writer sealed.
    pub fn insert(&mut self, record: Record) -> Result<(), IndexError> {
        if self.records.len() >= self.max_records {
            return Err(IndexError::Full {
                max_records: self.max_records,
            });
        }
        self.add(record)
    }

    /// Takes a record found by replay at start, waiting for its copy, whatever the index holds:
    /// what the lane files hold was acknowledged, and is indexed even past a `max_records` lowered
    /// since it was written ([`OutboxIndex::insert`] takes nothing new until the index is below it
    /// again). Refused as [`OutboxIndex::insert`] is, but never for the bound. A sequence number
    /// found twice (a compaction cut short by a crash leaves a record in its old lane and its new
    /// one) is [`IndexError::DuplicateSeq`]: the first copy found is indexed, and the second is
    /// dead bytes of its lane.
    pub fn restore(&mut self, record: Record) -> Result<(), IndexError> {
        self.add(record)
    }

    fn add(&mut self, record: Record) -> Result<(), IndexError> {
        let Record {
            key,
            seq,
            kind,
            location,
            generation,
        } = record;
        if self.records.contains_key(&seq) {
            return Err(IndexError::DuplicateSeq { seq });
        }
        let lane = self.lanes.entry(location.lane).or_default();
        if lane.sealed.is_some() {
            return Err(IndexError::LaneSealed {
                lane: location.lane,
            });
        }
        lane.seqs.insert(seq);
        let key: Arc<str> = Arc::from(key);
        self.keys.entry(Arc::clone(&key)).or_default().insert(seq);
        self.records.insert(
            seq,
            Slot {
                key,
                kind,
                location,
                generation,
                state: State::Waiting,
            },
        );
        Ok(())
    }

    /// The newest of a key's records, given as its `seqs`, that is not fenced: a fenced record is
    /// never served, so a key reads as its newest record before it, or as none.
    fn newest(&self, seqs: &BTreeSet<Seq>) -> Option<Lookup> {
        seqs.iter().rev().find_map(|seq| {
            self.records
                .get(seq)
                .filter(|slot| slot.state != State::Fenced)
                .map(|slot| slot.lookup(*seq))
        })
    }

    /// The newest record of `key` that has not passed and is not fenced, or `None` when the outbox
    /// holds nothing of it to serve (the read goes on to the cache and the upstream, 8.1). A key
    /// whose newest record is fenced reads as its newest record before it that is not, and a key
    /// whose records are all fenced as none.
    pub fn lookup(&self, key: &str) -> Option<Lookup> {
        self.keys.get(key).and_then(|seqs| self.newest(seqs))
    }

    /// The keys under `prefix` in key order, after `start_after` when given, each with its
    /// newest record that is not fenced: what a listing on this node merges into the upstream's
    /// pages (8.1), adding the live keys and taking out the tombstoned ones. A key whose records
    /// are all fenced is not listed.
    pub fn range<'a>(
        &'a self,
        prefix: &'a str,
        start_after: Option<&'a str>,
    ) -> impl Iterator<Item = (&'a str, Lookup)> + 'a {
        let start = match start_after {
            Some(after) if after >= prefix => Bound::Excluded(after),
            _ => Bound::Included(prefix),
        };
        self.keys
            .range::<str, _>((start, Bound::Unbounded))
            .take_while(move |(key, _)| key.starts_with(prefix))
            .filter_map(move |(key, seqs)| self.newest(seqs).map(|found| (&**key, found)))
    }

    /// How many records of the keys under `prefix` have not passed: every put and delete of each
    /// key, not only its newest, kept and fenced ones included. What a node that writes behind says
    /// of a claimable prefix (`docs/design/write-behind-ownership.md` 4.2 and 7): the records it
    /// still has to copy there. It walks the keys under `prefix`, and keeps no count of its own.
    pub fn records_under(&self, prefix: &str) -> usize {
        self.keys
            .range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
            .take_while(|(key, _)| key.starts_with(prefix))
            .map(|(_, seqs)| seqs.len())
            .sum()
    }

    /// The record `seq`, if it has not passed.
    pub fn get(&self, seq: Seq) -> Option<RecordView<'_>> {
        self.records.get(&seq).map(|slot| RecordView {
            key: &slot.key,
            seq,
            kind: slot.kind,
            location: slot.location,
            generation: slot.generation,
            state: slot.state,
        })
    }

    /// A copy of `seq` starts (7.1): it is [`State::Copying`] and its lane is not compacted until
    /// the copy ends. Returns where to read it. Refused unless it is [`State::Waiting`].
    pub fn start_copy(&mut self, seq: Seq) -> Result<Location, IndexError> {
        self.change(seq, State::Waiting, State::Copying)
    }

    /// A copy of `seq` failed for a reason that can pass and will be tried again (7.2): it is
    /// [`State::Waiting`]. Refused unless it is [`State::Copying`].
    pub fn fail_copy(&mut self, seq: Seq) -> Result<(), IndexError> {
        self.change(seq, State::Copying, State::Waiting).map(drop)
    }

    /// A copy of `seq` was refused for good, or found other bytes upstream (7.2, 7.4): it is
    /// [`State::Kept`] until the operator drops it, which passes it. Refused unless it is
    /// [`State::Copying`].
    pub fn keep(&mut self, seq: Seq) -> Result<(), IndexError> {
        self.change(seq, State::Copying, State::Kept).map(drop)
    }

    /// A HEAD of the key of `seq` showed an object written at a higher generation than the
    /// record's, so its copy was not sent (`docs/design/write-behind-ownership.md` 5.2): it is
    /// [`State::Fenced`] until the operator drops it, which passes it. It is no longer served, and
    /// no longer holds back the records of its key behind it. Refused unless it is
    /// [`State::Waiting`] or [`State::Copying`], with `wanted` [`State::Waiting`].
    pub fn fence(&mut self, seq: Seq) -> Result<(), IndexError> {
        let slot = self
            .records
            .get_mut(&seq)
            .ok_or(IndexError::UnknownSeq { seq })?;
        match slot.state {
            State::Waiting | State::Copying => {
                slot.state = State::Fenced;
                Ok(())
            }
            state => Err(IndexError::WrongState {
                seq,
                state,
                wanted: State::Waiting,
            }),
        }
    }

    fn change(&mut self, seq: Seq, from: State, to: State) -> Result<Location, IndexError> {
        let slot = self
            .records
            .get_mut(&seq)
            .ok_or(IndexError::UnknownSeq { seq })?;
        if slot.state != from {
            return Err(IndexError::WrongState {
                seq,
                state: slot.state,
                wanted: from,
            });
        }
        slot.state = to;
        Ok(slot.location)
    }

    /// `seq` passed (5.2: its copy was created or found the same, a delete cancelled it, its
    /// upstream delete was acknowledged, or the operator dropped it, a fenced record included), in
    /// any state: it leaves the index, and a tombstone with it. Returns its lane when that frees
    /// the lane: sealed, and holding no other live record, so the caller deletes the lane's file.
    /// A lane being compacted is freed by [`OutboxIndex::finish_compaction`] instead, since the
    /// compaction reads it.
    ///
    /// Refused with [`IndexError::OutOfKeyOrder`] while an older record of the same key that is
    /// not fenced has not passed: one key's records land upstream in sequence order (7.1), and a
    /// key's lookup must never fall back to an older record. A fenced older record does not hold
    /// it: it is never copied, so the records of its key behind it would wait for it for ever.
    pub fn pass(&mut self, seq: Seq) -> Result<Option<LaneId>, IndexError> {
        let slot = self
            .records
            .get(&seq)
            .ok_or(IndexError::UnknownSeq { seq })?;
        let older = self.keys.get(&slot.key).and_then(|seqs| {
            seqs.range(..seq)
                .find(|older| {
                    self.records
                        .get(*older)
                        .is_some_and(|slot| slot.state != State::Fenced)
                })
                .copied()
        });
        if let Some(older) = older {
            return Err(IndexError::OutOfKeyOrder {
                seq,
                key: slot.key.to_string(),
                older,
            });
        }
        Ok(self
            .records
            .remove(&seq)
            .and_then(|slot| self.unlink(seq, &slot)))
    }

    /// Takes a removed record out of its key and its lane; returns its lane if that frees it.
    fn unlink(&mut self, seq: Seq, slot: &Slot) -> Option<LaneId> {
        let key_done = self.keys.get_mut(&slot.key).is_some_and(|seqs| {
            seqs.remove(&seq);
            seqs.is_empty()
        });
        if key_done {
            self.keys.remove(&slot.key);
        }
        let lane = slot.location.lane;
        let compacting = self.compacting;
        let emptied = self.lanes.get_mut(&lane).and_then(|l| {
            l.seqs.remove(&seq);
            (l.seqs.is_empty() && compacting != Some(lane)).then_some(l.sealed.is_some())
        });
        emptied.and_then(|sealed| {
            self.lanes.remove(&lane);
            sealed.then_some(lane)
        })
    }

    /// The lane's writer moved on to its next file (6.1): nothing more is appended to `lane`, whose
    /// file is `file_bytes` long. Returns `lane` when that frees it, because no record in it is
    /// live (all passed, or were void). Refused with [`IndexError::LaneSealed`] for a lane sealed
    /// before whose file is still in use.
    pub fn seal(&mut self, lane: LaneId, file_bytes: u64) -> Result<Option<LaneId>, IndexError> {
        match self.lanes.get_mut(&lane) {
            None => Ok(Some(lane)),
            Some(l) if l.sealed.is_some() => Err(IndexError::LaneSealed { lane }),
            Some(l) => {
                l.sealed = Some(file_bytes);
                Ok(None)
            }
        }
    }

    /// The next lane to compact, oldest first, when none is being compacted (7.3): a sealed lane
    /// whose live records are only kept or fenced ones or take at most a
    /// [`crate::COMPACT_LIVE_DIVISOR`]th of its file, and none of which is being copied. From now
    /// until [`OutboxIndex::finish_compaction`], the lane is not freed, even if every record in it
    /// passes, so its file can be read.
    pub fn plan_compaction(&mut self) -> Option<Compaction> {
        if self.compacting.is_some() {
            return None;
        }
        let (lane, records) = self.lanes.iter().find_map(|(id, lane)| {
            lane.sealed
                .filter(|file_bytes| wants_compaction(*file_bytes, &self.live(lane)))
                .map(|_| {
                    let records = lane
                        .seqs
                        .iter()
                        .filter_map(|seq| self.records.get(seq).map(|s| (*seq, s.location)))
                        .collect();
                    (*id, records)
                })
        })?;
        self.compacting = Some(lane);
        Some(Compaction { lane, records })
    }

    fn live(&self, lane: &Lane) -> Live {
        lane.seqs
            .iter()
            .filter_map(|seq| self.records.get(seq))
            .fold(Live::default(), |live, slot| Live {
                records: live.records + 1,
                kept: live.kept + usize::from(matches!(slot.state, State::Kept | State::Fenced)),
                copying: live.copying || slot.state == State::Copying,
                bytes: live.bytes.saturating_add(slot.location.len),
            })
    }

    /// The compaction planned by [`OutboxIndex::plan_compaction`] ends: each record of `moves` was
    /// written forward, byte for byte (so with its own sequence number), to the location given.
    /// A record that has since passed, or whose copy started meanwhile (a copy reads the old
    /// lane), stays where it was and its new bytes are dead. Returns the compacted lane when it is
    /// freed: no live record is left in it. Refused, with nothing moved, with
    /// [`IndexError::NoCompaction`] when none was planned, and with
    /// [`IndexError::MoveIntoCompactedLane`] for a move into the compacted lane itself.
    pub fn finish_compaction(
        &mut self,
        moves: Vec<(Seq, Location)>,
    ) -> Result<Option<LaneId>, IndexError> {
        let lane = self.compacting.ok_or(IndexError::NoCompaction)?;
        if let Some((seq, _)) = moves.iter().find(|(_, to)| to.lane == lane) {
            return Err(IndexError::MoveIntoCompactedLane { seq: *seq, lane });
        }
        for (seq, to) in moves {
            self.relocate(seq, lane, to);
        }
        self.compacting = None;
        let freed = self.lanes.get(&lane).is_some_and(|l| l.seqs.is_empty());
        if freed {
            self.lanes.remove(&lane);
        }
        Ok(freed.then_some(lane))
    }

    fn relocate(&mut self, seq: Seq, from: LaneId, to: Location) {
        let Some(slot) = self
            .records
            .get_mut(&seq)
            .filter(|slot| slot.location.lane == from && slot.state != State::Copying)
        else {
            return;
        };
        slot.location = to;
        // The compacted lane stays in the index until its compaction ends.
        self.lanes.entry(from).or_default().seqs.remove(&seq);
        self.lanes.entry(to.lane).or_default().seqs.insert(seq);
    }
}
