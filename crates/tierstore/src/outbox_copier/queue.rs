//! The records the copier holds and the rules of which one may start (not written yet: the tests
//! come first).

use std::num::NonZeroUsize;
use std::time::Duration;

use super::copy::Attempt;
use super::{CommitError, Counts, Group, KeptRecord, Record, Seq};

pub(super) struct Queue;

impl Queue {
    pub(super) fn new(_max_records: NonZeroUsize) -> Self {
        Self
    }

    pub(super) fn commit(&mut self, _record: Record) -> Result<(), CommitError> {
        todo!("the copier's queue")
    }

    pub(super) fn start(&mut self, _now: u64, _parallel: usize) -> Vec<Record> {
        todo!("the copier's queue")
    }

    pub(super) fn next_due(&self) -> Option<u64> {
        todo!("the copier's queue")
    }

    pub(super) fn finish(
        &mut self,
        _seq: Seq,
        _attempt: Attempt,
        _now: u64,
        _retry_min: Duration,
        _retry_max: Duration,
    ) {
        todo!("the copier's queue")
    }

    pub(super) fn watermark(&self, _group: &Group) -> Seq {
        todo!("the copier's queue")
    }

    pub(super) fn kept(&self) -> Vec<KeptRecord> {
        todo!("the copier's queue")
    }

    pub(super) fn unpassed(&self) -> usize {
        todo!("the copier's queue")
    }

    pub(super) fn counts(&self) -> Counts {
        todo!("the copier's queue")
    }
}
