//! What an outbox shows of itself to the operator, the report and the metrics (`docs/design/ack-levels.md`
//! sections 5.2, 9 and 10): the records kept for the operator and the drop of one, the view of the
//! records not passed and of the losses, the snapshot of the counts, and the records the replay
//! found, which the start check of section 9 compares with the last report.
//!
//! A record kept because its body does not read back is lost at the next settling
//! ([`Outbox::lose_read_back`]): the copier cannot send it and nothing the operator could do to
//! it would, so it is dropped from the copier and named lost `read_back`. A record kept as a
//! conflict or a refusal is the operator's to drop ([`Outbox::drop_kept`]); so is a record fenced
//! by a higher generation ([`super::fenced`]), which the node keeps beside the copier's kept
//! ones, and which was counted lost when it was fenced.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use tierstore_limits::Resource;

use super::Through;
use super::counted::OutboxMetrics;
use super::ledger::{LostRecord, LostWhy};
use super::{Outbox, State, take_out};
use crate::outbox_copier::{DropError, Kept, KeptRecord, Seq};
use crate::server::ops::ack::AckLevel;
use crate::server::outbox::claims::ClaimState;
use crate::server::outbox::lock;
use crate::{Backend, Clock, Sleeper};

/// The records not passed and the losses of an outbox, for the report and the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct View {
    /// The records that have not passed, the kept ones included.
    pub(crate) records: u64,
    /// The bodies of all of them, in bytes.
    pub(crate) bytes: u64,
    /// The age of the oldest, in milliseconds; none when none is held.
    pub(crate) oldest_ms: Option<u64>,
    /// The sequence number and key of the oldest records, oldest first, at most the keys asked for.
    pub(crate) oldest: Vec<(u64, String)>,
    /// The losses named, at most the keys asked for.
    pub(crate) lost: Vec<LostRecord>,
    /// The losses past that list: those the ledger could not name, and those it named that the
    /// list leaves out.
    pub(crate) more_lost: u64,
}

/// What the replay at the open found: the floor, and the sequence number of every record it
/// found (the records to copy, and those kept unread).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Replayed {
    /// The floor on the disk: every record below it has passed.
    pub(crate) floor: u64,
    /// The sequence numbers found at or above the floor.
    pub(crate) seqs: BTreeSet<u64>,
}

/// What kept a record, for the log.
pub(super) fn kept_text(kept: &Kept) -> String {
    match kept {
        Kept::Conflict => "its key holds other bytes upstream".to_owned(),
        Kept::Refused(error) => format!("the upstream refused it: {error}"),
        Kept::ReadBack(error) => format!("the read of its body failed: {error}"),
        Kept::Fenced { generation, higher } => {
            format!("its generation {generation} is below the generation {higher} upstream")
        }
    }
}

/// What the held records come to.
struct Totals {
    records: u64,
    bytes: u64,
    oldest_ms: Option<u64>,
}

impl Outbox {
    /// The records kept for the operator, in sequence order: the copier's, and the fenced ones
    /// ([`Kept::Fenced`]).
    pub(crate) fn kept(&self) -> Vec<KeptRecord> {
        let mut kept = self.copier.kept();
        kept.extend(self.fenced_kept());
        kept.sort_by_key(|record| record.seq);
        kept
    }

    /// Drops the record `seq`, which is kept for the operator: it is never copied, counted lost
    /// `dropped`, named in the log, the ledger and the report, and the records of its key and of
    /// its group behind it go on. A fenced record was counted lost `fenced` when it was fenced, and
    /// is not counted again.
    ///
    /// # Errors
    /// [`DropError::NotHeld`] when no record `seq` has not passed; [`DropError::NotKept`] when it
    /// has, and it is not kept.
    pub(crate) fn drop_kept(&self, seq: u64) -> Result<KeptRecord, DropError> {
        if let Some(dropped) = self.drop_fenced(seq) {
            return Ok(dropped);
        }
        let dropped = self.copier.drop_kept(Seq(seq))?;
        self.lost_kept(
            &dropped,
            LostWhy::Dropped,
            "dropped by the operator while kept",
        );
        Ok(dropped)
    }

    /// Loses the records the copier keeps because their bodies do not read back (7.2, 9): they
    /// are dropped from the copier, counted and named lost `read_back`.
    pub(super) fn lose_read_back(&self) {
        let kept = self.copier.kept();
        let unreadable = kept
            .into_iter()
            .filter(|kept| matches!(kept.why, Kept::ReadBack(_)));
        let lost: Vec<KeptRecord> = unreadable
            .filter_map(|kept| self.copier.drop_kept(kept.seq).ok())
            .collect();
        for record in &lost {
            self.lost_kept(record, LostWhy::ReadBack, "its body does not read back");
        }
    }

    /// Names a kept record the copier has dropped as lost for `why`, and takes it out of the
    /// index: counted, logged by key with `reason` and what kept it.
    fn lost_kept(&self, record: &KeptRecord, why: LostWhy, reason: &str) {
        let KeptRecord {
            seq,
            key,
            why: kept,
        } = record;
        let kept = kept_text(kept);
        tracing::error!(
            "tierstore: outbox: record {} of {key} is lost: {reason} ({kept})",
            seq.0
        );
        let lost = LostRecord {
            seq: seq.0,
            key: key.clone(),
            why,
        };
        self.shared.ledger.lose(lost);
        let mut state = self.shared.state();
        state.passed.push(seq.0);
        take_out(&mut state);
    }

    /// What the held records come to, under the state's lock.
    fn totals(&self, state: &State) -> Totals {
        let now = self.shared.clock.now();
        let bytes = state.held.values().map(|held| held.stored.body_len);
        Totals {
            records: u64::try_from(state.held.len()).unwrap_or(u64::MAX),
            bytes: bytes.fold(0, u64::saturating_add),
            oldest_ms: state
                .held
                .values()
                .next()
                .map(|held| now.saturating_sub(held.modified)),
        }
    }

    /// The records not passed and the losses: the oldest `keys` records and the first `keys`
    /// losses are named.
    pub(crate) fn view(&self, keys: usize) -> View {
        let state = self.shared.state();
        let Totals {
            records,
            bytes,
            oldest_ms,
        } = self.totals(&state);
        let oldest = state.held.iter().take(keys);
        let oldest = oldest.map(|(seq, held)| (*seq, held.key.clone())).collect();
        drop(state);
        let (mut lost, more) = self.shared.ledger.named();
        let cut = lost.len().saturating_sub(keys);
        lost.truncate(keys);
        let more_lost = more.saturating_add(u64::try_from(cut).unwrap_or(u64::MAX));
        View {
            records,
            bytes,
            oldest_ms,
            oldest,
            lost,
            more_lost,
        }
    }

    /// Records the records the last report lists and the replay lacks as lost `missing_at_start`:
    /// each is logged by key, counted and named in the ledger.
    pub(crate) fn note_missing(&self, missing: Vec<(u64, String)>) {
        for (seq, key) in missing {
            tracing::error!(
                "tierstore: outbox: record {seq} of {key} is lost: the last report lists it and the outbox at start does not have it"
            );
            let why = LostWhy::MissingAtStart;
            self.shared.ledger.lose(LostRecord { seq, key, why });
        }
    }

    /// Names the losses the last report lists, which an earlier start found: named again, not
    /// counted again, and a count of the losses it did not name, or named for a reason this release
    /// does not know, which the view adds to its losses not listed.
    pub(crate) fn carry_lost(&self, lost: Vec<LostRecord>, unnamed: u64) {
        for record in lost {
            self.shared.ledger.carry(record);
        }
        self.shared.ledger.carry_unnamed(unnamed);
    }

    /// What the replay at the open found, once: the next call gives none. Recorded only when the
    /// outbox has a `state_prefix`.
    pub(crate) fn take_replayed(&self) -> Option<Replayed> {
        lock(&self.replayed).take()
    }

    /// Counts a put or a delete answered at `level`.
    pub(crate) fn acked(&self, level: AckLevel) {
        self.shared.counted.acked(level);
    }

    /// What the outbox counts and holds now (section 10).
    pub(crate) fn metrics(&self) -> OutboxMetrics {
        let counted = self.shared.counted.read();
        let counts = self.copier.counts();
        let state = self.shared.state();
        let Totals {
            records,
            bytes,
            oldest_ms,
        } = self.totals(&state);
        let files = state.files.values().filter_map(|file| file.bytes.as_ref());
        let lane_bytes = files.map(|lease| lease.charge().get(Resource::OutboxBytes));
        let lane_bytes = lane_bytes.fold(0, u64::saturating_add);
        drop(state);
        OutboxMetrics {
            acks: counted.acks,
            unpassed_records: records,
            unpassed_bytes: bytes,
            lane_bytes,
            oldest_unpassed_ms: oldest_ms,
            copy: counted.copy,
            passed: [
                counts.created,
                counts.same,
                counts.cancelled,
                counts.deleted,
            ],
            failures: counts.failures,
            kept_records: u64::try_from(self.kept().len()).unwrap_or(u64::MAX),
            written_through: Through::ALL.map(|why| self.written_through(why)),
            barrier_waits: counted.waited,
            dropped_torn: counted.torn,
            lost: self.shared.ledger.counts(),
            claims: self.claim_counts(),
            claim_answers: self.claims.answers(),
            peer_reads: self.peers.reads(),
        }
    }

    /// The claims in memory: held live, lapsed, and released with records under them that have
    /// not passed.
    fn claim_counts(&self) -> [u64; 3] {
        let mut counts = [0; 3];
        let states = self.claims.states();
        // One hold of the state lock serves every released claim; the claims' lock is let go first.
        let state = self.shared.state();
        for (prefix, claim) in states {
            let at = match claim {
                ClaimState::Held => 0,
                ClaimState::Lapsed => 1,
                ClaimState::Released if state.index.records_under(&prefix) > 0 => 2,
                ClaimState::Released | ClaimState::None => continue,
            };
            counts[at] += 1;
        }
        counts
    }

    /// The prefix of the upstream's keys the report is written under.
    pub(crate) fn state_prefix(&self) -> Option<&str> {
        self.state_prefix.as_deref()
    }

    /// How often the report is written when it changed.
    pub(crate) fn report_interval(&self) -> Duration {
        self.report_interval
    }

    /// How many keys the report names of each list.
    pub(crate) fn report_keys(&self) -> usize {
        self.report_keys
    }

    /// The upstream the copier writes to, which the report is written to as well.
    pub(crate) fn upstream(&self) -> &Arc<dyn Backend> {
        &self.upstream
    }

    /// The writer of the report: set by the loop of the report once it has read the last report,
    /// and held for each write, by the loop and by the hand-over's last report.
    pub(in crate::server::outbox) fn writer(
        &self,
    ) -> &tokio::sync::Mutex<Option<crate::server::outbox::report::Writer>> {
        &self.writer
    }

    /// The outbox's clock.
    pub(crate) fn clock(&self) -> &Arc<dyn Clock> {
        &self.shared.clock
    }

    /// The outbox's sleeper.
    pub(crate) fn sleeper(&self) -> &Arc<dyn Sleeper> {
        &self.sleeper
    }

    /// The copier's waits between the attempts of a failed copy: the first, and the most.
    pub(crate) fn retry_waits(&self) -> (Duration, Duration) {
        self.retry
    }
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
