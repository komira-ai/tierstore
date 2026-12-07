//! The collector of `tierstore tree gc` (`docs/design/trees-for-users.md`, sections 5.3 and 5.6):
//! deletes the objects that only expired trees name.
//!
//! One collection:
//!
//! 1. **The lock.** With `--apply` it takes the collection's lock ([`tree_lock`](super::tree_lock))
//!    and waits while a put holds one; without it, it takes none and lists the locks only to say
//!    which it would delete.
//! 2. **The roots**, every key under `<folder>roots/`: per tree, the largest root is its expiry
//!    (`never` the largest of all).
//! 3. **The trees**, every key `<folder>l2/<id>`: a manifest is a tree. A tree is expired when it
//!    has a root and every root of it is more than [`HOUR`] in the past on the collection's clock;
//!    a tree with no root, a root `never` or a later root is in use.
//! 4. **The manifests**: each is read whole and opened as the mount service opens it, so that its
//!    list must hash to its id. The objects to delete are the keys the manifests of expired trees
//!    name, less every key a manifest of a tree in use names, and only keys inside the private
//!    folder.
//! 5. **The deletes, in this order:** those objects; then for each expired tree its list
//!    `<folder>l/<id>` (unless a tree in use names it), its manifest and last its roots; then the
//!    roots that a larger root of the same tree makes useless, but never a root of the time 0,
//!    which `tree delete` writes before it deletes the others; then the roots of an expired tree
//!    whose manifest is gone (a collection or a delete stopped part way); last the locks that count
//!    for nothing.
//!
//! A collection fails closed: a listing of `roots/`, `l2/` or `locks/` that cannot be read to its
//! end, or a manifest that cannot be read whole, cannot be opened or does not hash to its id, ends
//! it before its first delete, naming the prefix or the id. Each request is tried again as a put's
//! is. With `--apply`, a collection whose lock has lapsed before a delete deletes no more and starts
//! again from step 1. The order makes a collection that stopped part way safe to run again: what is
//! left of an expired tree is still expired, and the next collection finishes it.
//!
//! Objects that no manifest names (what a put left that was never run again, and other writers'
//! objects) are never deleted, nor is a tree that has a list and no manifest.

use std::collections::{BTreeMap, BTreeSet};

use tierstore_list::TreeListL2;

use super::tree_lock::{Holder, counts, parse_lock};
use super::tree_put::{PutError, Sender, root_expiry};
use crate::{ContentAddressed, TreeDigest};

/// An hour, in milliseconds: how long past its last root a tree stays in use.
pub(super) const HOUR: u64 = 3_600_000;

/// The root of the time 0, which `tree delete` writes.
const ZERO: u64 = 0;

/// Why a collection stopped. Each names the prefix, the key or the tree it is about.
#[derive(Debug, thiserror::Error)]
pub(super) enum GcError {
    /// A request that failed: a listing (named by its prefix), a delete or a lock.
    #[error(transparent)]
    Request(#[from] PutError),
    /// A manifest that could not be read whole, or that does not open as its tree's.
    #[error("the manifest of tree {id}: {why}")]
    Manifest {
        /// The tree's id.
        id: String,
        /// Why.
        why: String,
    },
}

/// What a collection found and what it deletes, or would delete.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Plan {
    /// The trees: the manifests.
    pub trees: usize,
    /// The trees in use.
    pub in_use: usize,
    /// The expired trees.
    pub expired: usize,
    /// The keys deleted, or to delete, in the order of the deletes.
    pub keys: Vec<String>,
}

/// Whether `text` is a tree's id: 64 lower-case hex digits.
fn is_id(text: &str) -> bool {
    TreeDigest::from_hex(text).is_some()
}

/// Whether a tree with the roots `roots` (their expiries) has expired at `now`: it has a root and
/// every root is more than [`HOUR`] in the past.
pub(super) fn expired(roots: &[u64], now: u64) -> bool {
    roots
        .iter()
        .max()
        .is_some_and(|&largest| largest.saturating_add(HOUR) < now)
}

/// The roots of each tree: their keys and expiries, by the tree's id. A key under `<folder>roots/`
/// that is not `<id>/<root>` is passed over.
fn roots_by_tree<'k>(prefix: &str, keys: &'k [String]) -> BTreeMap<&'k str, Vec<(&'k str, u64)>> {
    let mut trees: BTreeMap<&str, Vec<(&str, u64)>> = BTreeMap::new();
    for key in keys {
        let Some((id, name)) = key
            .strip_prefix(prefix)
            .and_then(|rest| rest.split_once('/'))
        else {
            continue;
        };
        if let (true, Some(expiry)) = (is_id(id), root_expiry(name)) {
            trees.entry(id).or_default().push((key.as_str(), expiry));
        }
    }
    trees
}

/// What the store holds, as a collection read it.
pub(super) struct Found<'f> {
    /// The private folder.
    pub folder: &'f ContentAddressed,
    /// Every key under `<folder>roots/`.
    pub roots: &'f [String],
    /// The keys each manifest names, by its tree's id.
    pub manifests: &'f BTreeMap<String, Vec<String>>,
    /// Every key under `<folder>locks/`.
    pub locks: &'f [String],
}

/// What a collection at `now` deletes of what it found (module docs, step 5).
pub(super) fn plan(found: &Found<'_>, now: u64) -> Plan {
    let prefix = found.folder.prefix();
    let roots = roots_by_tree(&format!("{prefix}roots/"), found.roots);
    let none = Vec::new();
    let mut plan = Plan::default();
    let (mut kept, mut dropped) = (BTreeSet::new(), BTreeSet::new());
    let (mut trees, mut useless) = (Vec::new(), Vec::new());
    for (id, packs) in found.manifests {
        plan.trees += 1;
        let of = roots.get(id.as_str()).unwrap_or(&none);
        let expiries: Vec<u64> = of.iter().map(|&(_, expiry)| expiry).collect();
        if expired(&expiries, now) {
            plan.expired += 1;
            dropped.extend(packs.iter().map(String::as_str));
            trees.push((id.as_str(), of));
        } else {
            plan.in_use += 1;
            kept.extend(packs.iter().map(String::as_str));
            let largest = expiries.iter().copied().max().unwrap_or(ZERO);
            useless.extend(
                of.iter()
                    .filter(|&&(_, expiry)| expiry != ZERO && expiry < largest)
                    .map(|&(key, _)| key.to_owned()),
            );
        }
    }
    plan.keys.extend(
        dropped
            .difference(&kept)
            .filter(|key| key.starts_with(prefix))
            .map(|&key| key.to_owned()),
    );
    for (id, of) in trees {
        let list = found.folder.object_key(id);
        if !kept.contains(list.as_str()) {
            plan.keys.push(list);
        }
        plan.keys.push(format!("{prefix}l2/{id}"));
        plan.keys.extend(of.iter().map(|&(key, _)| key.to_owned()));
    }
    plan.keys.extend(useless);
    for (id, of) in &roots {
        let expiries: Vec<u64> = of.iter().map(|&(_, expiry)| expiry).collect();
        if !found.manifests.contains_key(*id) && expired(&expiries, now) {
            plan.keys.extend(of.iter().map(|&(key, _)| key.to_owned()));
        }
    }
    let locks = format!("{prefix}locks/");
    plan.keys.extend(
        found
            .locks
            .iter()
            .filter(|key| {
                key.strip_prefix(&locks)
                    .and_then(parse_lock)
                    .is_some_and(|(_, expiry)| !counts(expiry, now))
            })
            .cloned(),
    );
    plan
}

/// A collection: its requests, and with `--apply` its lock (without it, it deletes nothing).
pub(super) struct Collector<'a> {
    /// The requests to the store.
    pub requests: Sender<'a>,
    /// The collection's lock; none for a collection that only says what it would delete.
    pub lock: Option<&'a Holder<'a>>,
}

impl Collector<'_> {
    /// Every key under `<folder><under>`.
    async fn names(&self, under: &str) -> Result<Vec<String>, GcError> {
        let prefix = format!("{}{under}", self.requests.folder.prefix());
        Ok(self.requests.names(&prefix).await?)
    }

    /// The keys the manifest of tree `digest`, at `key`, names.
    async fn packs(&self, digest: &TreeDigest, key: &str) -> Result<Vec<String>, GcError> {
        let fail = |why: String| GcError::Manifest {
            id: digest.to_string(),
            why,
        };
        let bytes = self
            .requests
            .read(key)
            .await
            .map_err(|why| fail(why.to_string()))?;
        let list = TreeListL2::open_sidecar(bytes, digest.as_bytes())
            .map_err(|why| fail(format!("{key}: {why}")))?;
        Ok((0..)
            .map_while(|pack| list.pack_key(pack).map(str::to_owned))
            .collect())
    }

    /// Steps 1 to 4: what to delete now.
    async fn read(&self) -> Result<Plan, GcError> {
        let locks = match self.lock {
            Some(lock) => lock.acquire().await?,
            None => self.names("locks/").await?,
        };
        // The time the roots are judged at: no later than their listing.
        let now = self.requests.clock.now();
        let roots = self.names("roots/").await?;
        let l2 = format!("{}l2/", self.requests.folder.prefix());
        let mut manifests = BTreeMap::new();
        for key in self.names("l2/").await? {
            let Some(digest) = key.strip_prefix(&l2).and_then(TreeDigest::from_hex) else {
                continue;
            };
            let packs = self.packs(&digest, &key).await?;
            manifests.insert(digest.to_string(), packs);
        }
        let found = Found {
            folder: self.requests.folder,
            roots: &roots,
            manifests: &manifests,
            locks: &locks,
        };
        Ok(plan(&found, now))
    }

    /// One collection: what it deleted, or without a lock what it would delete. A collection
    /// whose lock lapsed before a delete starts again; the plan is the last pass's, its keys
    /// every key deleted by every pass, once each (a key the first pass deleted is in the next
    /// pass's plan again while a manifest still names it, and its delete is made again).
    ///
    /// # Errors
    /// The first listing, manifest, delete or lock that failed; nothing is deleted after it, and
    /// nothing at all when it is a listing or a manifest of the first pass.
    pub(super) async fn collect(&self) -> Result<Plan, GcError> {
        let mut deleted = Vec::new();
        'pass: loop {
            let mut plan = self.read().await?;
            let Some(lock) = self.lock else {
                return Ok(plan);
            };
            for key in &plan.keys {
                if lock.lapsed() {
                    continue 'pass;
                }
                self.requests.remove(key).await?;
                if !deleted.contains(key) {
                    deleted.push(key.clone());
                }
            }
            plan.keys = deleted;
            return Ok(plan);
        }
    }
}

#[cfg(test)]
#[path = "tree_gc_tests.rs"]
mod tests;
