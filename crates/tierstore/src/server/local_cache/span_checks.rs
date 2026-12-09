//! The ranges of the cache's entries whose bytes this process has seen to hash to the digest of
//! the file they hold: a fill of a range checks its bytes as they pass, and a range found on the
//! disk at the start (written by an earlier process) is hashed from the disk before it is first
//! served (module `spans`). In memory only: a process starts with none, so every range it did not
//! fill itself is hashed once before its first read.
//!
//! The record of a name is forgotten whenever its entry is removed or replaced (by the index,
//! see `Index::detach` and `Index::extent_take`), and also when an entry by extents gives way to
//! a whole object fetched or kept apart from it: the ranges of the file in its place are checked
//! again. Only the promotion of an entry, whose file is linked into `obj/` as it is, carries the
//! record over. A check that ran without the lock of the index notes its range only if the
//! record it started from is still the name's (its token).

use std::collections::HashMap;

use super::extents::map::ExtentMap;

/// The checked ranges of one name, and the token of the record.
#[derive(Debug, Default)]
pub(super) struct Checked {
    token: u64,
    ranges: ExtentMap,
}

/// The checked ranges of the entries, by name.
#[derive(Debug, Default)]
pub(super) struct SpanChecks {
    by_name: HashMap<String, Checked>,
    /// The token of the next record made.
    next: u64,
}

impl SpanChecks {
    /// Whether `[start, end)` of `hex` was checked.
    pub(super) fn covers(&self, hex: &str, start: u64, end: u64) -> bool {
        self.by_name
            .get(hex)
            .is_some_and(|checked| checked.ranges.covers(start, end))
    }

    /// The token of the record of `hex`, made (with no range) if there is none.
    pub(super) fn token(&mut self, hex: &str) -> u64 {
        let next = &mut self.next;
        let record = self.by_name.entry(hex.to_owned()).or_insert_with(|| {
            *next += 1;
            Checked {
                token: *next,
                ranges: ExtentMap::default(),
            }
        });
        record.token
    }

    /// Notes `[start, end)` of `hex` checked, if the record of `hex` is still the one of `token`;
    /// says whether it did.
    pub(super) fn note(&mut self, hex: &str, token: u64, (start, end): (u64, u64)) -> bool {
        let Some(record) = self.by_name.get_mut(hex).filter(|r| r.token == token) else {
            return false;
        };
        let _ = record.ranges.insert(start, end);
        true
    }

    /// Notes `[start, end)` of `hex` checked by the fill that wrote it.
    pub(super) fn filled(&mut self, hex: &str, range: (u64, u64)) {
        let token = self.token(hex);
        let _ = self.note(hex, token, range);
    }

    /// Forgets what was checked of `hex`: its entry is gone or is another.
    pub(super) fn forget(&mut self, hex: &str) {
        let _ = self.by_name.remove(hex);
    }

    /// Takes the record of `hex` out, to be put back by [`restore`](Self::restore) once the
    /// entry has moved to a name that holds the same file.
    pub(super) fn take(&mut self, hex: &str) -> Option<Checked> {
        self.by_name.remove(hex)
    }

    /// Puts back the record `checked` took of `hex`, token and all.
    pub(super) fn restore(&mut self, hex: &str, checked: Option<Checked>) {
        if let Some(checked) = checked {
            let _ = self.by_name.insert(hex.to_owned(), checked);
        }
    }

    /// The number of names with a record.
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.by_name.len()
    }
}
