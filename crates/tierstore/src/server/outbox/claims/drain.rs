//! The drain of `earlier` (`docs/design/write-behind-ownership.md` 4.4 and 7; slice C2): a node
//! that no longer holds a claim live takes itself out of the claim object's `earlier` list once
//! its records of the prefix have all passed, so that the list names only nodes a reader may still
//! have to ask.
//!
//! A claim this node held and no longer holds live (released, or lapsed) owes a drain, and so does
//! a claim refused over an object that lists this node (`Claims::learned`). The outbox looks at the
//! owed drains after a release, after such a refusal, and every `report_interval`
//! (`super::super::node`); for each whose records of the prefix have all passed it calls
//! [`Claims::drain`], which reads the object and decides:
//!
//! - no object, an object that does not read (left as it is, and logged), one of a lower generation
//!   than this node's claim, or one that does not list this node: done ([`Drained::Out`]);
//! - an object that still names this node's claim at its generation: no node has claimed the prefix
//!   since, and the next claim will list this node in `earlier`, so the drain is not done
//!   ([`Drained::NotYet`]). It is read again after `report_interval`, then after twice that, and so
//!   on up to 64 times it, until another claim has been written;
//! - an object that lists this node in `earlier`: it is written without this node's entry, with
//!   `If-Match` on the tag it read; a write that finds the object changed reads again and decides
//!   again, at most [`ROUNDS`] times ([`Drained::Out`] when written);
//! - a read or a write the store fails, or an object that changed under every write: tried again
//!   after `report_interval` ([`Drained::Failed`]).
//!
//! A drain is made under the lock of the claims' calls, so it does not cross a claim of this node,
//! and it is skipped if the claim is live again by then: a claim granted owes a drain of its own.

use bytes::Bytes;

use super::{ClaimError, Claims, Entry, Owed, ROUNDS, claim_key, lock};
use crate::Error;

/// The most times the wait of a drain that finds the object still naming this node's claim is
/// doubled: 64 times `report_interval` at most.
const MOST_DOUBLINGS: u32 = 6;

/// What one drain came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Drained {
    /// The object does not list this node in `earlier` now: it was taken out, or was never
    /// there, or there is no object.
    Out,
    /// The object still names this node's claim at its generation: no node has claimed since.
    NotYet,
    /// The store failed a read or a write, or the object changed under every write.
    Failed,
    /// Nothing was done: the claim is live again, or its drain is not owed now.
    Skipped,
}

impl Claims {
    /// The claimable prefixes whose drain is owed and due now: not live, and at or past the time
    /// of their next read.
    pub(crate) fn due(&self) -> Vec<String> {
        let now = self.boot.now();
        let held = lock(&self.held);
        held.iter()
            .filter(|(_, entry)| !entry.is_live(now))
            .filter(|(_, entry)| matches!(entry.owed, Owed::Due { at, .. } if at <= now))
            .map(|(prefix, _)| prefix.clone())
            .collect()
    }

    /// Whether a claim in memory owes a drain, now or later: released or lapsed with its drain not
    /// done, or live (it owes one once it lapses).
    pub(crate) fn owes(&self) -> bool {
        lock(&self.held)
            .values()
            .any(|entry| matches!(entry.owed, Owed::Due { .. }))
    }

    /// The drain of `prefix` (see the module), whose records on this node have all passed:
    /// `interval_ms` is `report_interval`, the wait before a read again.
    pub(crate) async fn drain(&self, prefix: &str, interval_ms: u64) -> Drained {
        let Some(state_prefix) = &self.state_prefix else {
            return Drained::Skipped;
        };
        let _one = self.calls.lock().await;
        let now = self.boot.now();
        let (generation, waits) = match lock(&self.held).get(prefix) {
            Some(Entry {
                generation,
                until,
                owed: Owed::Due { at, waits },
                ..
            }) if until.is_none_or(|until| until <= now) && *at <= now => (*generation, *waits),
            _ => return Drained::Skipped,
        };
        let key = claim_key(state_prefix, prefix);
        let drained = self.take_out(&key, prefix, generation).await;
        self.owe_after(prefix, drained, waits, interval_ms);
        drained
    }

    /// Takes this node out of `earlier` in the claim object of `prefix` at `key`, if this node's
    /// claim at `generation` has been replaced.
    async fn take_out(&self, key: &str, prefix: &str, generation: u64) -> Drained {
        for _ in 0..ROUNDS {
            let (object, tag) = match self.read(key, prefix).await {
                Ok(Some(read)) => read,
                Ok(None) => return Drained::Out,
                Err(error @ ClaimError::Unreadable { .. }) => {
                    tracing::warn!("tierstore: outbox: no drain of earlier claimants: {error}");
                    return Drained::Out;
                }
                Err(error) => {
                    tracing::warn!(
                        "tierstore: outbox: the drain of earlier claimants of {prefix} is tried again: {error}"
                    );
                    return Drained::Failed;
                }
            };
            if object.generation < generation {
                return Drained::Out;
            }
            if object.generation == generation && object.node == self.node {
                return Drained::NotYet;
            }
            let Some(next) = object.without(&self.node) else {
                return Drained::Out;
            };
            match self
                .store
                .put_if_match(key, Bytes::from(next.bytes()), &tag)
                .await
            {
                Ok(_) => {
                    tracing::info!(
                        "tierstore: outbox: this node's records of {prefix} have passed: it is no longer an earlier claimant of it"
                    );
                    return Drained::Out;
                }
                Err(Error::PreconditionFailed(_) | Error::NotFound(_)) => {}
                Err(error) => {
                    tracing::warn!(
                        "tierstore: outbox: the drain of earlier claimants of {prefix} is tried again: {key}: {error}"
                    );
                    return Drained::Failed;
                }
            }
        }
        tracing::warn!(
            "tierstore: outbox: the claim object of {prefix} changed under each of {ROUNDS} writes of the drain: it is tried again"
        );
        Drained::Failed
    }

    /// Notes what the drain of `prefix` came to: done, or owed again after `interval_ms` (doubled
    /// after each read that found the claim still this node's).
    fn owe_after(&self, prefix: &str, drained: Drained, waits: u32, interval_ms: u64) {
        let now = self.boot.now();
        let owed = match drained {
            Drained::Out | Drained::Skipped => Owed::Settled,
            Drained::NotYet => {
                let wait = interval_ms.saturating_mul(1_u64 << waits.min(MOST_DOUBLINGS));
                Owed::Due {
                    at: now.saturating_add(wait),
                    waits: waits.saturating_add(1),
                }
            }
            Drained::Failed => Owed::Due {
                at: now.saturating_add(interval_ms),
                waits,
            },
        };
        // The drain held the lock of the calls, under which alone an entry is dropped (a claim's
        // room) or settled: the entry is there, and owes this drain.
        lock(&self.held)
            .entry(prefix.to_owned())
            .and_modify(|entry| entry.owed = owed);
    }
}
