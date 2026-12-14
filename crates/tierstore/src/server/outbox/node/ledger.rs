//! The losses of an outbox, counted by why and named by key (`docs/design/ack-levels.md` 9).
//!
//! A record is **lost** when the node knows an acknowledged write will not reach the upstream from
//! it: its lane file failed a sync and it does not read back (`sync_failed`), its body in a lane
//! does not read back for the copier (`read_back`), the last report lists it and the replay of a
//! start lacks it (`missing_at_start`), the operator dropped it (`dropped`), or a `HEAD` showed an
//! object of a higher generation than its own (`fenced`, `docs/design/write-behind-ownership.md`
//! 5.3).
//!
//! The ledger counts every loss by its reason, and names the first `report_keys` of them (the
//! limit of the report's list); the rest are only counted, and [`Ledger::named`] says how many. A
//! count of losses the last report did not name is carried the same way.
//! A loss a restart finds in the last report is carried: named again, not counted again, so the
//! counts are of this process's own findings and the names outlive a restart. A record is named
//! once for each reason: a fenced record that a restart fences again is counted again and not
//! named again.

use std::sync::Mutex;

use crate::server::outbox::lock;

/// Why a record is lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LostWhy {
    /// Its lane file failed a sync and it does not read back (6.2).
    SyncFailed,
    /// Its body in the lane does not check when the copier reads it (7.2).
    ReadBack,
    /// The last report lists it and the replay of the start lacks it (9).
    MissingAtStart,
    /// The operator dropped it while it was kept (5.2).
    Dropped,
    /// A `HEAD` showed an object of a higher generation under its key: it is never copied (5.3).
    Fenced,
}

impl LostWhy {
    /// Every reason, in the order of `LostWhy as usize`.
    pub(crate) const ALL: [LostWhy; 5] = [
        LostWhy::SyncFailed,
        LostWhy::ReadBack,
        LostWhy::MissingAtStart,
        LostWhy::Dropped,
        LostWhy::Fenced,
    ];

    /// The word of the reason, as the metric's `why` label and the report spell it.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::SyncFailed => "sync_failed",
            Self::ReadBack => "read_back",
            Self::MissingAtStart => "missing_at_start",
            Self::Dropped => "dropped",
            Self::Fenced => "fenced",
        }
    }

    /// The reason whose word is `label`, if one is.
    pub(crate) fn parse(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|why| why.label() == label)
    }
}

/// A record the node lost, as the log, the report and the list name it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LostRecord {
    /// Its sequence number.
    pub(crate) seq: u64,
    /// Its key.
    pub(crate) key: String,
    /// Why it is lost.
    pub(crate) why: LostWhy,
}

/// The losses of one outbox: counted by why, and the first of them named.
pub(super) struct Ledger {
    /// How many records the list names at most.
    limit: usize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The losses of this process, by [`LostWhy`].
    counts: [u64; LostWhy::ALL.len()],
    /// The first `limit` losses, found or carried, in the order they came.
    named: Vec<LostRecord>,
    /// The losses past the list.
    more: u64,
    /// The losses the last report counted and did not name, carried: never counted in `counts`.
    unnamed: u64,
}

impl Ledger {
    /// A ledger that names at most `limit` records.
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            state: Mutex::new(State::default()),
        }
    }

    /// Counts a loss this process found, and names it if the list has room and does not name it
    /// already (a loss of the same record for the same reason, found by an earlier process or
    /// this one).
    pub(super) fn lose(&self, record: LostRecord) {
        let mut state = lock(&self.state);
        state.counts[record.why as usize] += 1;
        state.name_once(record, self.limit);
    }

    /// Names a loss an earlier process found (the last report's), without counting it, unless the
    /// list names it already.
    pub(super) fn carry(&self, record: LostRecord) {
        let mut state = lock(&self.state);
        state.name_once(record, self.limit);
    }

    /// Carries a count of losses an earlier process did not name, without counting them.
    pub(super) fn carry_unnamed(&self, count: u64) {
        let mut state = lock(&self.state);
        state.unnamed = state.unnamed.saturating_add(count);
    }

    /// The losses of this process by [`LostWhy`].
    pub(super) fn counts(&self) -> [u64; LostWhy::ALL.len()] {
        lock(&self.state).counts
    }

    /// The records named, in the order they came, and how many more there are.
    pub(super) fn named(&self) -> (Vec<LostRecord>, u64) {
        let state = lock(&self.state);
        (
            state.named.clone(),
            state.more.saturating_add(state.unnamed),
        )
    }
}

impl State {
    /// Names `record` as [`State::name`] does, unless the list names a loss of the same record for
    /// the same reason already.
    fn name_once(&mut self, record: LostRecord, limit: usize) {
        let same = |named: &LostRecord| named.seq == record.seq && named.why == record.why;
        if !self.named.iter().any(same) {
            self.name(record, limit);
        }
    }

    /// Names `record` if the list has room, else counts it among the rest.
    fn name(&mut self, record: LostRecord, limit: usize) {
        if self.named.len() < limit {
            self.named.push(record);
        } else {
            self.more = self.more.saturating_add(1);
        }
    }
}

#[cfg(test)]
#[path = "ledger_tests.rs"]
mod tests;
