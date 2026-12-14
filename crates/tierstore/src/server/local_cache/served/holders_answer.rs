//! The list of holders as the control socket answers it (`treefs/control.rs`, `holders`): one line
//! of JSON, and the bounds of the list that come from the longest answer a client of the socket
//! reads.
//!
//! The bounds are counts of rows: a holder's row, and the row of one source of a holder's tree.
//! Each kind of row has a largest encoded size, every number at its most digits and every string
//! at its longest, escaped as JSON escapes it ([`HOLDER_ROW_MOST`], [`SOURCE_ROW_MOST`]), and the
//! answer's own fields theirs ([`HEAD_MOST`]). An answer of `h` holders and `s` sources is then at
//! most [`answer_most`] bytes, whatever their values, and [`Most::within`] is the most rows of
//! each kind that fit in a limit: as many holders as fit with a source each, since each holder is
//! named by its tree's sources, then as many sources as fit in what is left. The sources are one
//! pool for the whole answer ([`Most::sources`]): a tree with many sources cannot take the room of
//! the holders listed after it, and a holder whose tree has none leaves its share to the others.
//!
//! A source whose row is longer than [`SOURCE_ROW_MOST`] (only a path the mount provider does not
//! place a tree at, long enough, or with enough characters JSON escapes, to pass it) is not named:
//! it is counted with the sources left out ([`HolderRow::sources_omitted`]), so no row passes the size
//! the bounds were made with.

use serde_json::{Value, json};

use super::{HolderRow, HoldersList, SourceRow};
use crate::server::provider::names::{LONGEST_PATH, MAX_NAME_BYTES};

/// The digits of the largest `u64`, 18446744073709551615.
const U64_DIGITS: usize = 20;

/// The digits of the largest `u32`, 4294967295.
const U32_DIGITS: usize = 10;

/// The hex digits of a tree's digest.
const DIGEST_HEX: usize = 64;

/// The most bytes JSON writes for one byte of a string: a control character is `\u00XX`.
const ESCAPED: usize = 6;

/// The longest agent or run of a source the mount provider places, in bytes. A path made
/// elsewhere is named by its path alone, and only while its row is no longer than
/// [`SOURCE_ROW_MOST`] ([`SourceRow::fits`]).
const NAME_BYTES: usize = MAX_NAME_BYTES;

/// The largest encoded row of a source (`{"agent":..,"attempt":..,"index":..,"path":..,"run":..}`)
/// and the comma before it: its agent and run at their longest with every byte escaped, its
/// attempt and index at their most digits, its path at the longest the mount provider places a tree
/// at. A row of a path alone is shorter: such a row is named only when it is no longer than this.
pub(in crate::server) const SOURCE_ROW_MOST: usize =
    r#",{"agent":"","attempt":,"index":,"path":"","run":""}"#.len()
        + 2 * NAME_BYTES * ESCAPED
        + U64_DIGITS
        + U32_DIGITS
        + LONGEST_PATH;

/// The largest encoded row of a holder with no source, and the comma before it: every number at
/// its most digits, the kind `session` (the longer kind) and a tree's digest. Each of its sources
/// adds at most [`SOURCE_ROW_MOST`].
pub(in crate::server) const HOLDER_ROW_MOST: usize = concat!(
    r#",{"age_ms":,"groups":,"held_bytes":,"holder":,"kind":"session","shared_bytes":,"#,
    r#""sources":[],"sources_omitted":,"tree":""}"#
)
.len()
    + 5 * U64_DIGITS
    + U32_DIGITS
    + DIGEST_HEX;

/// The largest encoded answer with no holder, every number at its most digits.
pub(in crate::server) const HEAD_MOST: usize =
    r#"{"holders":[],"in_use":,"ok":true,"omitted":,"omitted_bytes":}"#.len() + 3 * U64_DIGITS;

/// The most bytes of the JSON of an answer of `holders` holders and `sources` sources, whatever
/// their values: the first holder and the first source of each holder have no comma before them,
/// and the most is reached with every source in one holder (one comma saved for each holder of
/// a source besides).
#[must_use]
pub(in crate::server) const fn answer_most(holders: usize, sources: usize) -> usize {
    let first_holder = if holders > 0 { 1 } else { 0 };
    let first_source = if sources > 0 { 1 } else { 0 };
    HEAD_MOST + holders * HOLDER_ROW_MOST + sources * SOURCE_ROW_MOST - first_holder - first_source
}

/// The bounds of a list: the holders it names at most, and the sources of their trees it names at
/// most, all holders together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::server) struct Most {
    pub holders: usize,
    pub sources: usize,
}

impl Most {
    /// The most rows that fit in an answer of at most `line` bytes, its newline included: the
    /// most holders that fit with one source each, then the most sources that fit beside those
    /// holders (as many as the holders, or more). A limit too short for one holder and its source
    /// names none.
    #[must_use]
    pub(in crate::server) const fn within(line: usize) -> Most {
        // The JSON alone, and the two commas `answer_most` saves once there is a row of each.
        let room = line.saturating_sub(1).saturating_add(2);
        let Some(rows) = room.checked_sub(HEAD_MOST) else {
            return Most {
                holders: 0,
                sources: 0,
            };
        };
        let holders = rows / (HOLDER_ROW_MOST + SOURCE_ROW_MOST);
        if holders == 0 {
            // No source is named without its holder.
            return Most {
                holders: 0,
                sources: 0,
            };
        }
        let sources = (rows - holders * HOLDER_ROW_MOST) / SOURCE_ROW_MOST;
        Most { holders, sources }
    }
}

impl SourceRow {
    /// The source as the answer writes it: its path, and its agent, run, index and attempt when
    /// the path is one the mount provider places a tree at.
    #[must_use]
    pub(in crate::server) fn json(&self) -> Value {
        match &self.id {
            Some(id) => json!({
                "path": self.path,
                "agent": id.agent,
                "run": id.run,
                "index": id.index,
                "attempt": id.attempt,
            }),
            None => json!({"path": self.path}),
        }
    }

    /// Whether the source's row is no longer than [`SOURCE_ROW_MOST`], so the answer may name it.
    #[must_use]
    pub(in crate::server) fn fits(&self) -> bool {
        // The row and the comma before it.
        self.json().to_string().len() < SOURCE_ROW_MOST
    }
}

impl HolderRow {
    /// The holder as the answer writes it.
    fn json(&self) -> Value {
        let sources: Vec<Value> = self.sources.iter().map(SourceRow::json).collect();
        json!({
            "holder": self.holder.0,
            "kind": self.kind.as_str(),
            "tree": self.tree.map(|tree| tree.to_string()),
            "sources": sources,
            "sources_omitted": self.sources_omitted,
            "held_bytes": self.held_bytes,
            "shared_bytes": self.shared_bytes,
            "groups": self.groups,
            "age_ms": self.age_ms,
        })
    }
}

impl HoldersList {
    /// The answer to `holders`: the list, as the module docs of `treefs/control.rs` give it.
    #[must_use]
    pub(in crate::server) fn answer(&self) -> Value {
        let holders: Vec<Value> = self.holders.iter().map(HolderRow::json).collect();
        json!({
            "ok": true,
            "in_use": self.in_use,
            "holders": holders,
            "omitted": self.omitted,
            "omitted_bytes": self.omitted_bytes,
        })
    }
}
