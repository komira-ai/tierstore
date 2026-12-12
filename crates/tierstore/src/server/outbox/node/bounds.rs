//! The bounds of an outbox (`docs/design/ack-levels.md` 7.3; slice 7 of section 16), checked on
//! each write behind, and what a write past them does.
//!
//! - **The accounts.** The records not yet passed are the account `outbox_records` of the
//!   process's resource manager, of budget `max_records`; the bytes of the lane files are
//!   `outbox_bytes`, of budget `budget`, of which reservations may fill `high_water` percent. A
//!   write behind reserves one record and its framing (header, the empty chunk that ends the body,
//!   trailer) before it is written; once its record is committed, the record and the bytes of its
//!   lane file are charged instead. A file's bytes are released when the file is removed. The
//!   body is not reserved (a streamed body has no length until it ends): the bytes of bodies in
//!   flight may take the lane files past the budget, and the next write then finds it full.
//! - **The bounds.** A write goes through ([`Through`]) when the reservation does not fit (past
//!   `max_records`, or past `high_water` percent of the budget), or when the oldest record not
//!   yet passed is older than `max_age` (by the outbox's clock). It is not a barrier: it asked for
//!   no order.
//! - **A key with a record not yet passed** cannot be written through without overtaking it:
//!   past a bound it is written behind as asked, charged whatever the admission limit, while the
//!   records are below `max_records` and the bytes below the budget; at either, it is refused
//!   with the limit named. At the budget (or `max_records`) a write of any key is refused too
//!   while the upstream refuses the copies, rather than sent to an upstream that refuses it.
//! - **No write behind at all** after a failed sync (6.2), or while the outbox holds a record
//!   this release cannot read (12.2): a write goes through, or is refused for a key with a record
//!   not yet passed.

use std::sync::Arc;

use tierstore_limits::{Charge, Lease, Manager, Over, Resource, Why};

use super::{Behind, Gate, Outbox, OutboxSettings, Reserve, Slot, State};
use crate::server::outbox::format::{
    FRAME_BYTES, HEADER_PREFIX_BYTES, TRAILER_PREFIX_BYTES, TRAILER_V1_BYTES,
};

/// Why a write went through rather than behind (`tierstore_outbox_written_through_total`'s
/// `reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Through {
    /// The lane files hold more than `high_water` percent of the budget (`bytes`).
    Bytes,
    /// The records not yet passed are `max_records` (`records`).
    Records,
    /// The oldest record not yet passed is older than `max_age` (`age`).
    Age,
    /// A sync of the lane files failed: no write goes behind until the process restarts
    /// (`sync_failed`).
    SyncFailed,
    /// A write that asked for `page` or `disk` of a key under no open prefix (`not_open`).
    NotOpen,
    /// The outbox holds a record this release cannot read and must keep (`unreadable`: the design
    /// has no reason for it).
    Unreadable,
    /// A write that asked for `page` or `disk` of a key under a prefix with claim segments, on a
    /// node that holds no live claim on its claimable prefix, or of a key with none (`unclaimed`):
    /// it goes through as a write at `hot` does, after its barrier.
    Unclaimed,
}

impl Through {
    /// Every reason, in the order of `Through as usize`.
    pub(crate) const ALL: [Through; 7] = [
        Through::Bytes,
        Through::Records,
        Through::Age,
        Through::SyncFailed,
        Through::NotOpen,
        Through::Unreadable,
        Through::Unclaimed,
    ];

    /// The word of the reason, as the metric's `reason` label spells it.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Bytes => "bytes",
            Self::Records => "records",
            Self::Age => "age",
            Self::SyncFailed => "sync_failed",
            Self::NotOpen => "not_open",
            Self::Unreadable => "unreadable",
            Self::Unclaimed => "unclaimed",
        }
    }
}

/// The bytes a record of `key` in the order group `group` takes besides its body's chunks: its
/// header, the empty chunk that ends its body, and its trailer.
pub(crate) fn framing(key: &str, group: &str) -> u64 {
    // After the magic and the length: the version, kind, flags, level, mode and whether a length
    // was declared (a byte each), that length, and each name with its length.
    let header = HEADER_PREFIX_BYTES + 6 + 8 + 2 + key.len() + 2 + group.len();
    let trailer = TRAILER_PREFIX_BYTES + usize::from(TRAILER_V1_BYTES);
    u64::try_from(header + FRAME_BYTES + trailer).unwrap_or(u64::MAX)
}

/// Sets the bounds of `settings` on `manager`: `max_records` records, all of which a reservation
/// may take, and `budget` bytes, of which a reservation may take `high_water` percent.
pub(super) fn set(manager: &Manager, settings: &OutboxSettings) {
    let records = u64::try_from(settings.copier.max_records.get()).unwrap_or(u64::MAX);
    manager.set_bound(Resource::OutboxRecords, records, 1000, "outbox.max_records");
    let admit = u32::from(settings.high_water) * 10;
    manager.set_bound(
        Resource::OutboxBytes,
        settings.budget,
        admit,
        "outbox.budget",
    );
}

/// The refusal of a write through of `key`, which has a record not yet passed.
pub(crate) fn held_back(key: &str) -> String {
    format!("{key} has a write behind that has not reached the upstream yet")
}

impl Outbox {
    /// Decides whether a write of `key` goes behind, as `behind` says, and if it does, holds its
    /// place (see the module).
    pub(crate) fn reserve(&self, behind: &Behind, key: &str) -> Reserve {
        let shared = &self.shared;
        let need = framing(key, &behind.header_group());
        let charge = Charge::of(Resource::OutboxRecords, 1).and(Resource::OutboxBytes, need);
        let failed = shared
            .lanes_now()
            .is_some_and(|lanes| !lanes.failed_files().is_empty());
        let mut state = shared.state();
        if state.stopped {
            return Reserve::NotOwner;
        }
        let unpassed = state.index.lookup(key).is_some();
        let Some(gate) = self.gate_for(key) else {
            // The front sends a write behind only while the node holds the claim: it lapsed or
            // was released since. The write goes through, as one the outbox does not take,
            // unless its key has a record not yet passed, which it would go around upstream.
            if unpassed {
                let refused = format!(
                    "{}, and this node's claim on its prefix ended",
                    held_back(key)
                );
                return Reserve::Refused(refused);
            }
            return self.through(Through::Unclaimed);
        };
        let stopped = if failed {
            Some((Through::SyncFailed, "since a sync of its lane files failed"))
        } else if !state.kept.is_empty() {
            Some((
                Through::Unreadable,
                "while it holds a record it cannot read",
            ))
        } else {
            None
        };
        if let Some((why, since)) = stopped {
            if unpassed {
                let refused = format!("{}, and the outbox takes no write {since}", held_back(key));
                return Reserve::Refused(refused);
            }
            return self.through(why);
        }
        let soft = if self.too_old(&state) {
            Err(Through::Age)
        } else {
            shared
                .manager
                .try_reserve(&charge)
                .map_err(|over| match over.resource {
                    Resource::OutboxRecords => Through::Records,
                    _ => Through::Bytes,
                })
        };
        let why = match soft {
            Ok(reserved) => {
                return Reserve::Behind(self.slot(&mut state, reserved.into_fixed(), gate));
            }
            Err(why) => why,
        };
        match (unpassed, self.full(need)) {
            (true, None) => {
                let fixed = shared.manager.fixed(charge);
                Reserve::Behind(self.slot(&mut state, fixed, gate))
            }
            (true, Some(over)) => {
                let refusal = self.refusal(over);
                Reserve::Refused(format!(
                    "{}, and the outbox is full: {refusal}",
                    held_back(key)
                ))
            }
            (false, Some(over)) if self.copier.refusing() => {
                let refusal = self.refusal(over);
                Reserve::Refused(format!(
                    "the outbox is full and the upstream refuses its copies: {refusal}"
                ))
            }
            (false, _) => self.through(why),
        }
    }

    /// The slot of a write on its way, of `charge`: counted among those a hand-over waits for.
    fn slot(&self, state: &mut State, charge: Lease, gate: Gate) -> Slot {
        state.reserved += 1;
        Slot {
            shared: Arc::clone(&self.shared),
            used: false,
            charge: Some(charge),
            gate,
        }
    }

    /// Counts a write that goes through for `why`.
    fn through(&self, why: Through) -> Reserve {
        self.shared.counted.through(why);
        Reserve::Through
    }

    /// Whether the oldest record not yet passed is older than `max_age`.
    fn too_old(&self, state: &State) -> bool {
        let now = self.shared.clock.now();
        let oldest = state.held.values().next();
        oldest.is_some_and(|held| now.saturating_sub(held.modified) > self.shared.max_age)
    }

    /// The first of the outbox's accounts that one more record of `need` bytes would take past its
    /// whole budget, with its numbers.
    fn full(&self, need: u64) -> Option<Over> {
        let wants = [(Resource::OutboxRecords, 1), (Resource::OutboxBytes, need)];
        wants.into_iter().find_map(|(resource, needed)| {
            let row = self.shared.manager.row(resource);
            let over = Over {
                resource,
                budget: row.budget,
                held: row.held,
                needed,
                in_use: row.in_use,
            };
            (row.held.saturating_add(needed) > row.budget).then_some(over)
        })
    }

    /// The refusal of a write for want of `over`, counted on its resource.
    fn refusal(&self, over: Over) -> tierstore_limits::Refusal {
        self.shared.manager.note_refusal(over.resource);
        over.refusal(Why::Full)
    }

    /// The writes that went through for `why`.
    pub(crate) fn written_through(&self, why: Through) -> u64 {
        self.shared.counted.through_count(why)
    }

    /// Counts a write that asked for `page` or `disk` of a key under no open prefix: it went
    /// through, as any write of a node whose outbox is closed to the key.
    pub(crate) fn not_open(&self) {
        self.shared.counted.through(Through::NotOpen);
    }

    /// Counts a write that asked for `page` or `disk` of a key under a prefix with claim segments
    /// that goes through for want of a live claim on its claimable prefix.
    pub(crate) fn unclaimed(&self) {
        self.shared.counted.through(Through::Unclaimed);
    }

    /// The records lost on this live node, by every reason.
    #[cfg(test)]
    pub(crate) fn lost(&self) -> u64 {
        self.shared.ledger.counts().iter().sum()
    }
}
