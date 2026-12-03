//! [`OutboxIndex`]: not built yet; every call answers as if the index held nothing.

use crate::error::IndexError;
use crate::types::{LaneId, Location, Lookup, Record, RecordView, Seq};

/// A lane to compact and its live records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compaction {
    /// The lane being compacted.
    pub lane: LaneId,
    /// Its live records and where each lies in it.
    pub records: Vec<(Seq, Location)>,
}

/// The outbox's records that have not passed.
#[derive(Debug)]
pub struct OutboxIndex {
    max_records: usize,
}

impl OutboxIndex {
    /// An empty index.
    pub fn new(max_records: usize) -> Self {
        Self { max_records }
    }

    /// The bound on new records.
    pub fn max_records(&self) -> usize {
        self.max_records
    }

    /// The records in the index.
    pub fn len(&self) -> usize {
        0
    }

    /// Whether every record has passed.
    pub fn is_empty(&self) -> bool {
        true
    }

    /// Takes a new record.
    pub fn insert(&mut self, _record: Record) -> Result<(), IndexError> {
        Ok(())
    }

    /// Takes a replayed record.
    pub fn restore(&mut self, _record: Record) -> Result<(), IndexError> {
        Ok(())
    }

    /// A key's newest record.
    pub fn lookup(&self, _key: &str) -> Option<Lookup> {
        None
    }

    /// The keys under a prefix.
    pub fn range<'a>(
        &'a self,
        _prefix: &'a str,
        _start_after: Option<&'a str>,
    ) -> impl Iterator<Item = (&'a str, Lookup)> + 'a {
        std::iter::empty()
    }

    /// A record.
    pub fn get(&self, _seq: Seq) -> Option<RecordView<'_>> {
        None
    }

    /// A copy starts.
    pub fn start_copy(&mut self, seq: Seq) -> Result<Location, IndexError> {
        Err(IndexError::UnknownSeq { seq })
    }

    /// A copy failed and will be tried again.
    pub fn fail_copy(&mut self, seq: Seq) -> Result<(), IndexError> {
        Err(IndexError::UnknownSeq { seq })
    }

    /// A record is kept.
    pub fn keep(&mut self, seq: Seq) -> Result<(), IndexError> {
        Err(IndexError::UnknownSeq { seq })
    }

    /// A record passed.
    pub fn pass(&mut self, seq: Seq) -> Result<Option<LaneId>, IndexError> {
        Err(IndexError::UnknownSeq { seq })
    }

    /// A lane is sealed.
    pub fn seal(&mut self, _lane: LaneId, _file_bytes: u64) -> Result<Option<LaneId>, IndexError> {
        Ok(None)
    }

    /// The next lane to compact.
    pub fn plan_compaction(&mut self) -> Option<Compaction> {
        None
    }

    /// A compaction ends.
    pub fn finish_compaction(
        &mut self,
        _moves: impl IntoIterator<Item = (Seq, Location)>,
    ) -> Result<Option<LaneId>, IndexError> {
        Err(IndexError::NoCompaction)
    }
}
