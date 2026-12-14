//! Who holds what of the cache (section 5a.7 of `docs/design/resource-budgets.md`): the bytes
//! the holds keep in use of `cache_disk`, by kind of holder, on `/metricz`, and the list of the
//! holders on the control socket of the fs interface (`treefs/control.rs`, `holders`).
//!
//! The store keeps each hold by its holder's id alone
//! ([`InProcStore::held_now`](tierstore_entry::inproc::InProcStore::held_now)); what an
//! operator reads of a holder is what this process knows of it: a tree's session registers its
//! holder here, with its tree and when its holds were taken on the trees' clock, as its mount is
//! admitted, and unregisters it as the session ends ([`Holders`]), so the registry holds at most
//! one record for each session. A holder the store knows and no session registered (a hold taken
//! through the store's own [`EntryStore::hold_groups`]) is of the kind `other`.
//!
//! Each held group is counted once, to the holder of the lowest id that holds it (the other
//! holders of it are told its bytes as shared), so the bytes of the list, and those of the kinds,
//! sum to what the store charges for its holds: the account's in use, once no admission is between
//! its grant and its hold. The list is read in one turn of the store's holds, then joined with the
//! registry and the sources of each tree; a holder that ends between the two reads is listed
//! with no tree. It is bounded: at most [`MOST_HOLDERS`] holders, those holding the most bytes
//! first, each with at most [`MOST_SOURCES`] of its tree's sources; what is left out is counted, the
//! bytes of the holders left out among it, so the sum still balances. No label of `/metricz`
//! names a holder, a tree or a source: the kinds are a fixed set ([`HolderKind`]).
//!
//! [`EntryStore::hold_groups`]: tierstore_fetch_api::entry::EntryStore::hold_groups

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;

use tierstore_fetch_api::ids::HolderId;

use super::{ServedTrees, lock};
use crate::TreeDigest;
use crate::server::provider::names::{SourceId, source_at};

/// The most holders the list names; the others are counted ([`HoldersList::omitted`]).
pub(in crate::server) const MOST_HOLDERS: usize = 1024;

/// The most sources the list names for one holder; the others are counted
/// ([`HolderRow::sources_omitted`]).
pub(in crate::server) const MOST_SOURCES: usize = 64;

/// The family of the bytes held by kind of holder.
pub(in crate::server) const HELD_BY_KIND: &str = "tierstore_resource_held_bytes_by_kind";

/// What kind of holder holds groups of the cache: the only label of [`HELD_BY_KIND`] besides the
/// resource, so its series are a fixed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::server) enum HolderKind {
    /// A tree's session: a mount's holder, for every source of its tree.
    Session,
    /// A holder no session registered.
    Other,
}

impl HolderKind {
    /// Every kind, in the order of the series.
    pub(in crate::server) const ALL: [HolderKind; 2] = [HolderKind::Session, HolderKind::Other];

    /// The kind's label value.
    pub(in crate::server) fn as_str(self) -> &'static str {
        match self {
            HolderKind::Session => "session",
            HolderKind::Other => "other",
        }
    }
}

/// What this process knows of a session's holder.
#[derive(Debug, Clone, Copy)]
pub(super) struct Record {
    tree: TreeDigest,
    /// When its holds were taken, on the trees' clock.
    since_ms: u64,
}

/// The holders of the trees' sessions, by id: at most one record for each live session.
#[derive(Debug, Default)]
pub(in crate::server) struct Holders {
    by_id: Mutex<BTreeMap<HolderId, Record>>,
}

impl Holders {
    /// Registers `holder`, a session's, of `tree`, whose holds are taken at `since_ms`.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only the FUSE front's sessions hold groups")
    )]
    pub(super) fn add(&self, holder: HolderId, tree: TreeDigest, since_ms: u64) {
        lock(&self.by_id).insert(holder, Record { tree, since_ms });
    }

    /// Unregisters `holder`, whose session ended.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only the FUSE front's sessions hold groups")
    )]
    pub(super) fn remove(&self, holder: HolderId) {
        lock(&self.by_id).remove(&holder);
    }

    /// The records of every holder now.
    pub(super) fn records(&self) -> BTreeMap<HolderId, Record> {
        lock(&self.by_id).clone()
    }
}

/// One source of a holder's tree, by its path, and what the path says of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::server) struct SourceRow {
    /// The source's path under the mount.
    pub path: String,
    /// Its agent, run, index and attempt, if the path is a path the provider places a tree at.
    pub id: Option<SourceId>,
}

/// One holder, and what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::server) struct HolderRow {
    pub holder: HolderId,
    pub kind: HolderKind,
    /// The tree of its session; none for a holder no session registered.
    pub tree: Option<TreeDigest>,
    /// The sources of its tree, by path, at most [`MOST_SOURCES`].
    pub sources: Vec<SourceRow>,
    /// The sources of its tree not named.
    pub sources_omitted: u64,
    /// The bytes counted to it: the groups it holds that no holder of a lower id holds.
    pub held_bytes: u64,
    /// The bytes of the groups it holds that a holder of a lower id is counted for.
    pub shared_bytes: u64,
    /// The groups it holds, shared or not.
    pub groups: u32,
    /// How long ago its holds were taken, in milliseconds of the trees' clock; none for a holder
    /// no session registered.
    pub age_ms: Option<u64>,
}

/// The holders of the cache now, and what they hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::server) struct HoldersList {
    /// What the store charges for its holds, read with the holds: the bytes of `holders` and
    /// `omitted_bytes` sum to it.
    pub in_use: u64,
    /// The holders, those holding the most bytes first (by id for equal bytes).
    pub holders: Vec<HolderRow>,
    /// The holders past [`MOST_HOLDERS`], not named.
    pub omitted: u64,
    /// The bytes counted to the holders not named.
    pub omitted_bytes: u64,
}

/// The bounds of a list: the holders and the sources of each it names at most.
#[derive(Debug, Clone, Copy)]
pub(in crate::server) struct Most {
    pub holders: usize,
    pub sources: usize,
}

impl Most {
    /// The bounds the control socket lists with.
    pub(in crate::server) const LISTED: Most = Most {
        holders: MOST_HOLDERS,
        sources: MOST_SOURCES,
    };
}

impl ServedTrees {
    /// The holders of the cache now, bounded by `most` (module docs).
    pub(in crate::server) fn holders(&self, most: Most) -> HoldersList {
        let now = self.store.held_now();
        let records = self.holders.records();
        let mut rows: Vec<HolderRow> = now
            .by_holder
            .iter()
            .map(|(&holder, held)| {
                let record = records.get(&holder);
                HolderRow {
                    holder,
                    kind: record.map_or(HolderKind::Other, |_| HolderKind::Session),
                    tree: record.map(|r| r.tree),
                    sources: Vec::new(),
                    sources_omitted: 0,
                    held_bytes: held.bytes,
                    shared_bytes: held.shared,
                    groups: held.groups,
                    age_ms: record.map(|r| self.clock.now_ms().saturating_sub(r.since_ms)),
                }
            })
            .collect();
        rows.sort_by(|a, b| {
            b.held_bytes
                .cmp(&a.held_bytes)
                .then(a.holder.cmp(&b.holder))
        });
        let cut = rows.split_off(most.holders.min(rows.len()));
        {
            let state = lock(&self.state);
            for row in &mut rows {
                let paths = row
                    .tree
                    .and_then(|tree| state.trees.get(&tree))
                    .map(|known| &known.paths);
                let Some(paths) = paths else { continue };
                row.sources = paths
                    .iter()
                    .take(most.sources)
                    .map(|path| SourceRow {
                        path: path.clone(),
                        id: source_at(path),
                    })
                    .collect();
                row.sources_omitted = (paths.len() - row.sources.len()) as u64;
            }
        }
        HoldersList {
            in_use: now.in_use,
            holders: rows,
            omitted: cut.len() as u64,
            omitted_bytes: cut.iter().map(|row| row.held_bytes).sum(),
        }
    }

    /// The bytes the holds keep in use now, by kind of holder ([`HolderKind::ALL`], in order):
    /// each held group counted once, so they sum to what the store charges.
    pub(in crate::server) fn held_by_kind(&self) -> [u64; 2] {
        let now = self.store.held_now();
        let records = self.holders.records();
        let (mut session, mut other) = (0u64, 0u64);
        for (holder, held) in &now.by_holder {
            let sum = if records.contains_key(holder) {
                &mut session
            } else {
                &mut other
            };
            *sum = sum.saturating_add(held.bytes);
        }
        // In the order of `HolderKind::ALL`.
        [session, other]
    }
}

/// The family [`HELD_BY_KIND`] of `cache_disk`: one series for each kind of holder, with the bytes
/// of `by_kind` ([`ServedTrees::held_by_kind`]; zeros with no read path).
pub(in crate::server) fn render_held_by_kind(by_kind: [u64; 2]) -> String {
    let mut text = format!("# TYPE {HELD_BY_KIND} gauge\n");
    for (kind, bytes) in HolderKind::ALL.iter().zip(by_kind) {
        let _ = writeln!(
            text,
            "{HELD_BY_KIND}{{resource=\"cache_disk\",kind=\"{}\"}} {bytes}",
            kind.as_str()
        );
    }
    text
}
