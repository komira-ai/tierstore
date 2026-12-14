//! The claims of the outbox (`docs/design/write-behind-ownership.md` 4.2; slice C1): which writes
//! the node may take behind under a prefix with claim segments, and the records whose trailer
//! found the claim gone.
//!
//! A write of a key under an open prefix with claim segments goes behind only while the node
//! holds a live claim on the key's claimable prefix ([`Outbox::gate_for`]); a key with no
//! claimable prefix (too few segments) never does. The slot of the write keeps the claim it was
//! taken under ([`Gate`]), and the trailer looks at it again, under the lock of the sequence
//! numbers: a claim that lapsed or was released since makes the record void
//! ([`super::super::lanes::Ended::Void`]), so no record of a node without its claim is indexed,
//! served or copied. The void record's body stays in its lane, which is held until it has been
//! read back once ([`VoidRecord::body`]) for the write to go through. The record that is live
//! carries the generation of the claim it was taken under ([`Gate::generation`]).

use std::sync::Arc;

use super::{Outbox, Pin, Shared, Written};
use crate::server::outbox::claims::{
    ClaimError, Claims, HandedClaim, LostFrom, claimable, is_claimable,
};
use crate::server::outbox::lanes::Stored;
use crate::server::peer::Peers;
use crate::{Backend, Clock, PartBody};

/// The claim a write behind was taken under, which its trailer looks at again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// None: the key is under an open prefix with no claim segments (the prefixes the slices
    /// before the claims opened), and its record is live whatever the claims are.
    Free,
    /// The claim of this claimable prefix at this generation.
    Held {
        /// The claimable prefix.
        prefix: String,
        /// The generation the node held as the write was taken.
        generation: u64,
    },
}

impl Gate {
    /// The generation of the claim the write was taken under, which its record carries: 0 for
    /// [`Gate::Free`].
    pub(super) fn generation(&self) -> u64 {
        match self {
            Self::Free => 0,
            Self::Held { generation, .. } => *generation,
        }
    }
}

/// Whether the record of a write taken under `gate` ends live: its claim, if it has one, is
/// still held, live, at the same generation.
pub(super) fn is_live(claims: &Claims, gate: &Gate) -> bool {
    match gate {
        Gate::Free => true,
        Gate::Held { prefix, generation } => claims.live_at(prefix, *generation),
    }
}

/// What a write into the outbox came to.
pub(crate) enum Wrote {
    /// It is behind: answered at its level.
    Behind(Written),
    /// Its trailer found its claim gone: it is void, and its body is in its lane, to be written
    /// through.
    Void(VoidRecord),
}

/// A void record whose body is to be written through: its lane file is held until the body has
/// been read.
pub(crate) struct VoidRecord {
    shared: Arc<Shared>,
    stored: Stored,
    pin: Pin,
}

impl VoidRecord {
    /// The void record `stored`, whose lane file the trailer held ([`Shared::hold_file`]).
    pub(super) fn of(shared: &Arc<Shared>, stored: Stored) -> Self {
        let pin = Pin {
            shared: Arc::clone(shared),
            file: stored.at.file,
        };
        Self {
            shared: Arc::clone(shared),
            stored,
            pin,
        }
    }

    /// The length of its body.
    pub(crate) fn len(&self) -> u64 {
        self.stored.body_len
    }

    /// The SHA-256 of its body.
    pub(crate) fn sha256(&self) -> [u8; 32] {
        self.stored.sha256
    }

    /// Its body, read from its lane a chunk at a time and checked against its SHA-256 as it is
    /// read; the lane file is let go when the read ends.
    pub(crate) fn body(self) -> PartBody<'static> {
        let Self {
            shared,
            stored,
            pin,
        } = self;
        super::bodies::read_body(&shared, stored, None, Some(pin))
    }
}

impl Shared {
    /// Holds the lane file `file` of a void record until its body has been read back: called
    /// under the lanes' sequence lock, as its trailer is written.
    pub(super) fn hold_file(&self, file: super::LaneName) {
        self.state().files.entry(file).or_default().readers += 1;
    }
}

impl Outbox {
    /// The node's claims.
    pub(crate) fn claims(&self) -> &Claims {
        &self.claims
    }

    /// The same outbox, whose claims keep their objects in `store` and their deadlines on `boot`,
    /// and whose copier sends the `HEAD` of a record with a generation to `store` (the raw
    /// upstream: a cache in front of it could answer from its own copy, which has no generation)
    /// and tells the claims before it sends one ([`super::fenced`]).
    #[must_use]
    pub(crate) fn with_claims(self, store: Arc<dyn Backend>, boot: Arc<dyn Clock>) -> Self {
        let claims = Arc::new(
            Claims::new(
                self.claims.node().to_owned(),
                self.state_prefix.clone(),
                Arc::clone(&store),
                boot,
            )
            .with_earlier_max(self.claims.earlier_max())
            .with_peer(self.claims.peer().to_owned()),
        );
        self.copier.set_heads(store);
        self.copier
            .set_claimed(super::fenced::Fencing::of(&claims, &self.open));
        Self { claims, ..self }
    }

    /// The peer channel's state: its key and listener, the claim objects it has read, and its
    /// counts.
    pub(crate) fn peers(&self) -> &Arc<Peers> {
        &self.peers
    }

    /// The claimable prefix of `key` under an open prefix of this outbox that has claim segments:
    /// the prefix whose claim object names the nodes that may hold the key's record. None when
    /// the key is under no open prefix, or the open prefix has no claim segments, or the key has
    /// no claimable prefix.
    pub(crate) fn claimable_of<'k>(&self, key: &'k str) -> Option<&'k str> {
        let open = self.open_for(key)?;
        claimable(&open.prefix, open.claim_segments?, key)
    }

    /// The claim a write of `key` may go behind under: [`Gate::Free`] under an open prefix with
    /// no claim segments (or under none), the live claim on its claimable prefix under one with
    /// them; none when the node holds no live claim on it, or the key has no claimable prefix.
    pub(crate) fn gate_for(&self, key: &str) -> Option<Gate> {
        let Some(open) = self.open_for(key) else {
            return Some(Gate::Free);
        };
        let Some(segments) = open.claim_segments else {
            return Some(Gate::Free);
        };
        let prefix = claimable(&open.prefix, segments, key)?;
        let generation = self.claims.live(prefix)?;
        Some(Gate::Held {
            prefix: prefix.to_owned(),
            generation,
        })
    }

    /// Whether `prefix` is a claimable prefix of an open prefix of this outbox.
    pub(crate) fn is_claimable(&self, prefix: &str) -> bool {
        let open = self.open_for(prefix);
        let segments = open.and_then(|open| open.claim_segments.map(|k| (open, k)));
        segments.is_some_and(|(open, k)| is_claimable(&open.prefix, k, prefix))
    }

    /// The records of this node under `prefix` that have not passed.
    pub(crate) fn unpassed_under(&self, prefix: &str) -> usize {
        self.shared.state().index.records_under(prefix)
    }

    /// Ends the claim of `prefix` at `generation` (see [`Claims::release`]): from now on no write
    /// under it goes behind, and a record whose trailer is not yet written ends void. The records
    /// of this node under `prefix` that have not passed.
    ///
    /// # Errors
    /// As [`Claims::release`].
    pub(crate) fn release(&self, prefix: &str, generation: u64) -> Result<usize, ClaimError> {
        self.claims.release(prefix, generation)?;
        // The release takes the lanes' sequence lock, so that a trailer written after it finds
        // the claim gone, and none written before it is missed in the count.
        let lanes = self.shared.lanes_now();
        let count = || self.unpassed_under(prefix);
        Ok(lanes.map_or_else(count, |lanes| lanes.with_next_seq(|_| count())))
    }

    /// Takes the live claims a hand-over passed on, with their deadlines.
    pub(crate) fn adopt_claims(&self, handed: Vec<HandedClaim>) {
        self.claims.adopt(handed);
    }

    /// One pass of the drain of `earlier` (`docs/design/write-behind-ownership.md` 4.4; see
    /// `super::super::claims::drain`): each claim this node no longer holds live whose drain is
    /// due, and whose records of its prefix have all passed, takes this node out of the claim
    /// object's `earlier`. Nothing while the outbox takes no write (handed over, or its lock lost):
    /// the claim objects are then another process's to change.
    pub(crate) async fn drain_earlier(&self) {
        if !self.takes_writes() {
            return;
        }
        let interval = u64::try_from(self.report_interval.as_millis()).unwrap_or(u64::MAX);
        // Under the lanes' sequence lock, as a release counts: a trailer written after it finds
        // the claim gone (it is not live, or it is not due), and none written before it is
        // missed in the count.
        let ready = || {
            let due = self.claims.due().into_iter();
            due.filter(|prefix| self.unpassed_under(prefix) == 0)
                .collect::<Vec<_>>()
        };
        let lanes = self.shared.lanes_now();
        let ready = lanes.map_or_else(ready, |lanes| lanes.with_next_seq(|_| ready()));
        for prefix in ready {
            self.claims.drain(&prefix, interval).await;
        }
    }

    /// The loop of the drain: a pass at once, after a release or a claim refused over an object
    /// that lists this node, and every `report_interval` while a claim in memory may still owe a
    /// drain (a live claim owes one once it lapses). With none, it waits for a wake alone, and
    /// sets no timer. It does not end.
    pub(super) async fn draining(&self) {
        loop {
            self.drain_earlier().await;
            if self.claims.owes() {
                tokio::select! {
                    () = self.claims.woken() => {}
                    () = self.sleeper.sleep(self.report_interval) => {}
                }
            } else {
                self.claims.woken().await;
            }
        }
    }

    /// Takes the node `node`, gone for good, out of `earlier` in every claim object under this
    /// node's `state_prefix` (`tierstore outbox lost`; see `super::super::claims::lost`).
    ///
    /// # Errors
    /// As [`Claims::lost`].
    pub(crate) async fn lost_node(&self, node: &str) -> Result<LostFrom, ClaimError> {
        self.claims.lost(node).await
    }
}

#[cfg(test)]
impl Outbox {
    /// The slots of the writes on their way.
    pub(crate) fn reserved(&self) -> usize {
        self.shared.state().reserved
    }

    /// The lane files held for a reader (a void record's body, a read of a record not passed).
    pub(crate) fn held_files(&self) -> usize {
        let state = self.shared.state();
        state.files.values().filter(|file| file.readers > 0).count()
    }

    /// [`Outbox::put_or_void`] for a test that expects the put behind: a void record is an
    /// error.
    pub(crate) async fn put(
        &self,
        slot: super::Slot,
        behind: &super::Behind,
        key: &str,
        create_only: bool,
        len: Option<u64>,
        body: PartBody<'_>,
    ) -> Result<Written, crate::Error> {
        let wrote = self.put_or_void(slot, behind, key, create_only, len, body);
        behind_only(wrote.await?)
    }

    /// [`Outbox::delete_or_void`] for a test that expects the delete behind.
    pub(crate) async fn delete(
        &self,
        slot: super::Slot,
        behind: &super::Behind,
        key: &str,
    ) -> Result<Written, crate::Error> {
        behind_only(self.delete_or_void(slot, behind, key).await?)
    }
}

/// The record `wrote` wrote behind; a void one is an error.
#[cfg(test)]
fn behind_only(wrote: Wrote) -> Result<Written, crate::Error> {
    match wrote {
        Wrote::Behind(written) => Ok(written),
        Wrote::Void(_) => Err(crate::Error::Other("the record ended void".to_owned())),
    }
}

#[cfg(test)]
#[path = "claimed_tests.rs"]
mod tests;
