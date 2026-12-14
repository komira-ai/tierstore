//! The fence of the outbox (`docs/design/write-behind-ownership.md` 5.2 and 5.3; slice C3): what
//! the node does with a record the copier passed as fenced, because a `HEAD` of its key showed an
//! object written at a higher generation, and what it tells its claims before the copier sends a
//! record that carries a generation.
//!
//! A fenced record does not leave the outbox. The index marks it fenced, so a read, a listing and
//! a write of its key no longer see it and the records of its key behind it go on; the node keeps
//! it, with the higher generation, for the operator ([`Outbox::kept`], [`Outbox::drop_kept`]); it
//! is counted and named lost `fenced` once; and the claim it was written under ends
//! ([`Claims::note_superseded`]), which is the second way a node learns that its claim was
//! superseded. Nothing on the disk says a record is fenced, and the floor stays below it, so a
//! restart replays it and the copier fences it again, which counts it again and names it once.
//!
//! The copier tells the node before it sends a record with a generation ([`Fencing`]): at the first
//! copy after the claim lapsed the claims read the claim object once, the third way.

use std::sync::Arc;

use async_trait::async_trait;
use tierstore_outbox_index::Seq as IndexSeq;

use super::view::kept_text;
use super::{Held, LostRecord, LostWhy, OpenPrefix, Outbox, take_out, under};
use crate::outbox_copier::{Claimed, Kept, KeptRecord, Passed, Seq};
use crate::server::outbox::claims::{Claims, claimable};

/// The claimable prefix of `key` under the open prefixes `open`, if it has one.
fn claimable_prefix<'k>(open: &[OpenPrefix], key: &'k str) -> Option<&'k str> {
    let open = under(open, key)?;
    claimable(&open.prefix, open.claim_segments?, key)
}

/// What the copier tells before it sends a record that carries a generation: the node reads its
/// claim object once if its claim lapsed.
pub(super) struct Fencing {
    claims: Arc<Claims>,
    open: Vec<OpenPrefix>,
}

impl Fencing {
    /// The copier's hook over `claims` and the prefixes `open`.
    pub(super) fn of(claims: &Arc<Claims>, open: &[OpenPrefix]) -> Arc<dyn Claimed> {
        Arc::new(Self {
            claims: Arc::clone(claims),
            open: open.to_vec(),
        })
    }
}

#[async_trait]
impl Claimed for Fencing {
    /// Reads the claim object once when the node holds no live claim on the claimable prefix of
    /// `key` (see [`Claims::read_after_lapse`]).
    async fn before_copy(&self, key: &str, generation: u64) {
        let Some(prefix) = claimable_prefix(&self.open, key) else {
            return;
        };
        if self.claims.live(prefix).is_none() {
            self.claims.read_after_lapse(prefix, generation).await;
        }
    }
}

impl Outbox {
    /// Takes out of `passed` the records the copier passed as fenced and fences them, one by one
    /// ([`Outbox::fence_record`]); the rest is for the settling to take out of the index.
    pub(super) fn fence(&self, passed: Vec<(Seq, Passed)>) -> Vec<(Seq, Passed)> {
        let mut rest = Vec::with_capacity(passed.len());
        for (seq, how) in passed {
            match how {
                Passed::Fenced(higher) => self.fence_record(seq, higher),
                how => rest.push((seq, how)),
            }
        }
        rest
    }

    /// Fences the record `seq`, which a `HEAD` showed an object of the generation `higher` for:
    /// it stays held and in the index, fenced; it is counted and named lost `fenced`; and the
    /// claim of its claimable prefix at its generation ends. A record that is not held is left.
    fn fence_record(&self, seq: Seq, higher: u64) {
        let mut state = self.shared.state();
        let Some(held) = state.held.get_mut(&seq.0) else {
            return;
        };
        held.fenced = Some(higher);
        let (key, generation) = (held.key.clone(), held.generation);
        let _ = state.index.fence(IndexSeq(seq.0)).inspect_err(|error| {
            tracing::error!("tierstore: outbox: record {} not fenced: {error}", seq.0);
        });
        drop(state);
        tracing::error!(
            "tierstore: outbox: record {} of {key} is fenced: its generation {generation} is below the generation {higher} upstream, so it is never copied",
            seq.0
        );
        if let Some(prefix) = claimable_prefix(&self.open, &key) {
            self.claims.note_superseded(prefix, generation, higher);
        }
        let why = LostWhy::Fenced;
        self.shared.ledger.lose(LostRecord {
            seq: seq.0,
            key,
            why,
        });
    }

    /// The records the copier fenced, as kept records, in sequence order.
    pub(super) fn fenced_kept(&self) -> Vec<KeptRecord> {
        let state = self.shared.state();
        state.held.iter().filter_map(fenced_record).collect()
    }

    /// Drops the fenced record `seq`: it passes out of the index, and is not counted lost again,
    /// since it was counted when it was fenced. None when `seq` is not a fenced record.
    pub(super) fn drop_fenced(&self, seq: u64) -> Option<KeptRecord> {
        let mut state = self.shared.state();
        let dropped = state.held.get_key_value(&seq).and_then(fenced_record)?;
        state.passed.push(seq);
        take_out(&mut state);
        drop(state);
        let why = kept_text(&dropped.why);
        tracing::error!(
            "tierstore: outbox: record {seq} of {} is dropped by the operator while fenced ({why}); it was counted lost when it was fenced",
            dropped.key
        );
        Some(dropped)
    }
}

/// The fenced record `held` of the sequence number `seq`, as a kept record; none if it is not
/// fenced.
fn fenced_record((seq, held): (&u64, &Held)) -> Option<KeptRecord> {
    let higher = held.fenced?;
    Some(KeptRecord {
        seq: Seq(*seq),
        key: held.key.clone(),
        why: Kept::Fenced {
            generation: held.generation,
            higher,
        },
    })
}

#[cfg(test)]
#[path = "fenced_tests.rs"]
mod tests;
