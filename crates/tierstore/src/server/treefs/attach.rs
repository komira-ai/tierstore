//! The attachments: which run uses which tree, what each run's opens have failed on, and the file
//! in the runtime directory that keeps the attachments across a restart of the process.
//!
//! An attachment is a run's statement that it will use a tree. Two attaches of one tree for one
//! run are one attachment. A lookup of `trees/<digest>` that no run has attached attaches the tree
//! with no run (an implicit attachment), which ends when the tree has been idle for
//! `fs.tree_idle_secs`. A tree is attached while any run has it or it is attached implicitly. The
//! opens that failed are recorded for every attachment of the tree, a run's or the lookup's: a
//! run's are answered by its `detach`, and the lookup's are said on stderr when the implicit
//! attachment ends (`core/implicit.rs`). They are kept once for the tree, by path, each with the
//! number of its record, and an attachment answers the ones recorded since it was made, so that
//! the memory they take does not grow with the attachments of the tree. A run's attachments are at
//! most [`MOST_ATTACHMENTS`], the budget of the attachments' account in the process's resource
//! manager (`tierstore-limits`), each charged one slot of it while it lasts: the attach that would
//! pass it is refused with the numbers of the account ([`Attachments::add`]), an attach the run
//! has already is never refused, and a start makes the file's attachments again whatever the
//! budget ([`Attachments::add_replayed`]). The
//! file holds one line, `<digest> <run>`, for each attachment of a run; it is rewritten by a rename
//! after every change. The implicit attachments are not in it: a start has none, and a lookup
//! attaches again.
//!
//! The time the opens under a tree waited on a fill is added to every run's attachment of the
//! tree (its `stall_ms`, `docs/design/virtual-build-fs.md` section 7.4), and the run's `detach`
//! answers the sum over its attachments. An attachment whose stall is not zero has a second line
//! in the file, `stall_ms <digest> <run> <ms>`, after its own: a release before it passes that
//! line over (its first word is not a digest), and a file with no such line is one with no stall.
//! The file is written with the stall when it is written for an attach, a detach or a restore,
//! and when a successor is to take over (`Core::hold`); the implicit attachments have no stall.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use tierstore_limits::{Charge, Lease, Manager, Refusal, Reservation, Resource, Why};

use crate::tree_manifest::TreeDigest;

/// The name of the file in the runtime directory.
pub(super) const FILE: &str = "attachments";

/// The longest name of a run, in bytes.
pub(super) const MAX_RUN: usize = 128;

/// The most failures a tree keeps for its attachments, by path: the first ones. A failure of
/// another path past it is counted ([`Attachments::omitted`]), once for each attachment of the tree,
/// and not kept. A failure is about 550 bytes (a path of about 100, a digest of 64, a reason of
/// about 200 and the map's node), so a tree holds at most about 550 KB however many attachments it
/// has; a run of a thousand distinct files that failed is far more than a job reads of a detach
/// answer.
pub(super) const MOST_FAILURES: usize = 1000;

/// The most attachments of runs the mount keeps, a run's attachment of a tree each. A node starts
/// about 300 jobs a minute, each attaching a few trees (its inputs' shared trees, its view and its
/// image) and detaching them when it ends, which takes minutes: some 3,000 runs and 12,000
/// attachments are live at once, so 65,536 is more than five times that. An attachment is about
/// 150 bytes (its record, the run's name, the map's nodes), so the most is about 10 MB, and the
/// attachments file, rewritten whole at each change, about 6 MB. The attach that would pass it is
/// refused with `AttachError::Attachments` (`core.rs`): the executor that is refused an attach
/// materialises the job's inputs instead (`docs/design/virtual-build-fs.md`).
pub(super) const MOST_ATTACHMENTS: usize = 65_536;

/// Why a run's attachment was not made: every slot of the attachments' account is held, as the
/// refusal says with its numbers.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Full(pub Refusal);

/// The charge of one attachment of a run: one slot of [`Resource::Attachments`].
fn one() -> Charge {
    Charge::of(Resource::Attachments, 1)
}

/// Makes [`MOST_ATTACHMENTS`] the budget of the attachments in `limits`, which exports their
/// account from now on.
fn budget(limits: &Manager) {
    limits.set_budget(Resource::Attachments, MOST_ATTACHMENTS as u64);
    limits.adopt(Resource::Attachments);
}

/// An open that failed, as the run's `detach` answers it (`docs/design/virtual-build-fs.md`
/// section 7.4).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct Failure {
    /// The path of the file in the tree.
    pub path: String,
    /// The SHA-256 of the file's contents.
    pub digest: String,
    /// The words of the cache's answer to the fill, or what else failed.
    pub reason: String,
}

/// What a run's `detach` answers: the opens under its attachments that failed, and the
/// milliseconds its opens waited on fills (`docs/design/virtual-build-fs.md` section 7.4).
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Detached {
    pub failures: Vec<Failure>,
    pub stall_ms: u64,
}

/// One run's attachment of one tree.
#[derive(Debug)]
struct Attached {
    digest: TreeDigest,
    /// The number the next failure recorded had when this was made: it answers the failures of
    /// its tree recorded under a number from this on (`Attachments::fail`).
    since: u64,
    /// The milliseconds the opens under the tree waited on fills since the attach, on the core's
    /// clock.
    stall_ms: u64,
    /// The attachment's slot in the attachments' account, for a run's attachment (an implicit one
    /// has none), released with it.
    _slot: Option<Lease>,
}

impl Attached {
    fn new(digest: TreeDigest, stall_ms: u64, since: u64, slot: Option<Lease>) -> Self {
        Self {
            digest,
            since,
            stall_ms,
            _slot: slot,
        }
    }
}

/// The failures of one tree, by path, each with the number it was recorded under, so that a file
/// opened again is one failure.
type TreeFailures = BTreeMap<String, (u64, Failure)>;

/// The first word of a line of the file that holds the stall of an attachment.
const STALL: &str = "stall_ms";

/// Whether `run` is a name the control socket takes: one word of visible ASCII, not empty.
pub(super) fn is_run(run: &str) -> bool {
    !run.is_empty() && run.len() <= MAX_RUN && run.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The attachments of every run, and the file they are kept in.
pub(super) struct Attachments {
    file: PathBuf,
    /// The tree number of each tree of each run.
    runs: BTreeMap<String, BTreeMap<u64, Attached>>,
    /// The pairs of tree digest and run a restart could not attach again: not served, but kept in
    /// the file so that a transient failure does not delete the record; each with its stall.
    kept: BTreeMap<(String, String), u64>,
    /// The trees a lookup attached with no run, by tree number.
    implicit: BTreeMap<u64, Attached>,
    /// The failures of each tree that has an attachment, kept once for all of them.
    failures: BTreeMap<u64, TreeFailures>,
    /// The failures kept since the start: the number the next one is recorded under.
    recorded: u64,
    /// The failures not kept because their tree held [`MOST_FAILURES`] already, since the start,
    /// each counted once for each attachment of the tree.
    omitted: u64,
    /// The resource manager whose account of the attachments charges each attachment of a run,
    /// its budget [`MOST_ATTACHMENTS`].
    limits: Manager,
    /// The attaches refused since the start because the attachments were at their most.
    refused: u64,
}

/// The file and the counts: the manager has no `Debug`, and its numbers are on `/metricz`.
impl std::fmt::Debug for Attachments {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attachments")
            .field("file", &self.file)
            .field("runs", &self.runs.len())
            .field("refused", &self.refused)
            .finish_non_exhaustive()
    }
}

impl Attachments {
    /// No attachments, kept in `<dir>/attachments`, charged to a resource manager of their own
    /// ([`Attachments::set_limits`] gives them the process's).
    pub(super) fn new(dir: &Path) -> Self {
        let limits = Manager::unlimited();
        budget(&limits);
        Self {
            file: dir.join(FILE),
            runs: BTreeMap::new(),
            kept: BTreeMap::new(),
            implicit: BTreeMap::new(),
            failures: BTreeMap::new(),
            recorded: 0,
            omitted: 0,
            limits,
            refused: 0,
        }
    }

    /// Charges the attachments to `limits` from now on, whose budget of attachments becomes
    /// [`MOST_ATTACHMENTS`]: given before the first attachment of a run is made (the slots of
    /// those made before stay charged where they were).
    pub(super) fn set_limits(&mut self, limits: Manager) {
        budget(&limits);
        self.limits = limits;
    }

    /// Makes `most` the most attachments of runs there may be: the budget of the account.
    #[cfg(test)]
    pub(super) fn set_most(&mut self, most: usize) {
        self.limits.set_budget(Resource::Attachments, most as u64);
    }

    /// The resource manager the attachments are charged to.
    #[cfg(test)]
    pub(super) fn limits(&self) -> &Manager {
        &self.limits
    }

    /// How many attachments of runs there are.
    pub(super) fn count(&self) -> usize {
        self.runs.values().map(BTreeMap::len).sum()
    }

    /// The most attachments of runs there may be: the budget of the account.
    pub(super) fn most(&self) -> usize {
        let budget = self.limits.row(Resource::Attachments).budget;
        usize::try_from(budget).unwrap_or(usize::MAX)
    }

    /// Says on the log when the attachments hold more than the budget, as a start that made the
    /// file's attachments again may leave them.
    pub(super) fn warn_if_over(&self) {
        let row = self.limits.row(Resource::Attachments);
        if row.held > row.budget {
            tracing::warn!(
                "tierstore fs: the attachments file made {} attachments of runs again, more than \
                 the most the mount keeps ({}): each is kept, and new ones are refused until runs \
                 detach",
                row.held,
                row.budget
            );
        }
    }

    /// The attaches refused since the start for want of room.
    pub(super) fn refused(&self) -> u64 {
        self.refused
    }

    /// The failures kept, in all trees.
    #[cfg(test)]
    pub(super) fn failures_kept(&self) -> usize {
        self.failures.values().map(BTreeMap::len).sum()
    }

    /// The pairs of tree digest and run the file of `dir` holds: none if there is no file. A line
    /// that is not a digest and a run is passed over.
    ///
    /// # Errors
    /// What the system said when the file exists and cannot be read.
    pub(super) fn saved(dir: &Path) -> io::Result<Vec<(TreeDigest, String)>> {
        let text = match std::fs::read_to_string(dir.join(FILE)) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        Ok(text
            .lines()
            .filter_map(|line| {
                let (digest, run) = line.split_once(' ')?;
                Some((TreeDigest::from_hex(digest)?, run.to_owned())).filter(|(_, run)| is_run(run))
            })
            .collect())
    }

    /// The stall of each attachment the file of this holds, by tree digest and run: none if the
    /// file has no such line or cannot be read. A line that is not a digest, a run and a whole
    /// number is passed over.
    pub(super) fn saved_stalls(&self) -> BTreeMap<(String, String), u64> {
        let text = std::fs::read_to_string(&self.file).unwrap_or_default();
        text.lines()
            .filter_map(|line| {
                let words: Vec<&str> = line.split(' ').collect();
                let &[STALL, digest, run, ms] = words.as_slice() else {
                    return None;
                };
                let digest = TreeDigest::from_hex(digest)?;
                let ms: u64 = ms.parse().ok().filter(|_| is_run(run))?;
                Some(((digest.to_string(), run.to_owned()), ms))
            })
            .collect()
    }

    /// Records that `run` uses the tree `number`, `digest`; whether it was new. An attachment the
    /// run has of the tree already is kept as it is, with its failures and its stall, and is never
    /// refused; a record kept for it gives the new attachment its stall.
    ///
    /// # Errors
    /// [`Full`] for a new attachment while every slot of the account is held (at most
    /// [`MOST_ATTACHMENTS`]): it is counted ([`Attachments::refused`]) and nothing is changed.
    pub(super) fn add(&mut self, run: &str, number: u64, digest: TreeDigest) -> Result<bool, Full> {
        self.insert(run, number, digest, false)
    }

    /// Records, as [`Attachments::add`] does, an attachment of the file that a start makes again:
    /// charged whatever the budget, never refused. Whether it was new.
    pub(super) fn add_replayed(&mut self, run: &str, number: u64, digest: TreeDigest) -> bool {
        self.insert(run, number, digest, true) == Ok(true)
    }

    /// [`Attachments::add`], its slot charged whatever the budget if `replayed`.
    fn insert(
        &mut self,
        run: &str,
        number: u64,
        digest: TreeDigest,
        replayed: bool,
    ) -> Result<bool, Full> {
        let exists = self
            .runs
            .get(run)
            .is_some_and(|trees| trees.contains_key(&number));
        let slot = if exists {
            None
        } else if replayed {
            Some(self.limits.fixed(one()))
        } else {
            Some(self.charge()?)
        };
        let carried = self
            .kept
            .remove(&(digest.to_string(), run.to_owned()))
            .unwrap_or(0);
        if slot.is_none() {
            return Ok(false);
        }
        let since = self.recorded;
        let _ = self
            .runs
            .entry(run.to_owned())
            .or_default()
            .insert(number, Attached::new(digest, carried, since, slot));
        Ok(true)
    }

    /// The slot of a new attachment of a run, or [`Full`], counted, when every slot is held.
    fn charge(&mut self) -> Result<Lease, Full> {
        match self.limits.try_reserve(&one()) {
            Ok(reservation) => Ok(Reservation::into_fixed(reservation)),
            Err(over) => {
                self.refused = self.refused.saturating_add(1);
                Err(Full(over.refusal(Why::Full)))
            }
        }
    }

    /// Gives the record of `run` of the tree `digest`, attached or kept, the stall `ms`: what the
    /// file said before a restart.
    pub(super) fn carry(&mut self, run: &str, digest: TreeDigest, ms: u64) {
        if let Some(kept) = self.kept.get_mut(&(digest.to_string(), run.to_owned())) {
            *kept = ms;
        }
        let attached = self
            .runs
            .get_mut(run)
            .into_iter()
            .flat_map(BTreeMap::values_mut);
        for got in attached.filter(|got| got.digest == digest) {
            got.stall_ms = ms;
        }
    }

    /// Takes away the one attachment of `run` to the tree `number`, and nothing else.
    pub(super) fn remove_one(&mut self, run: &str, number: u64) {
        let trees = self.runs.entry(run.to_owned()).or_default();
        let _ = trees.remove(&number);
        if trees.is_empty() {
            let _ = self.runs.remove(run);
        }
        self.forget_failures(number);
    }

    /// Keeps the record of `run` using the tree `digest`, which a restart could not attach again.
    pub(super) fn keep(&mut self, run: &str, digest: TreeDigest) {
        let _ = self
            .kept
            .entry((digest.to_string(), run.to_owned()))
            .or_insert(0);
    }

    /// The milliseconds the opens under the attachments of `run` waited on fills, with the stall of
    /// the records kept for it.
    pub(super) fn stall_of(&self, run: &str) -> u64 {
        let attached = self.runs.get(run).into_iter().flat_map(BTreeMap::values);
        let kept = self.kept.iter().filter(|((_, kept), _)| kept == run);
        attached
            .map(|got| got.stall_ms)
            .chain(kept.map(|(_, ms)| *ms))
            .fold(0, u64::saturating_add)
    }

    /// Adds `ms`, the time an open under the tree `number` waited on a fill, to the attachment of
    /// every run that has the tree.
    pub(super) fn stalled(&mut self, number: u64, ms: u64) {
        let runs = self
            .runs
            .values_mut()
            .filter_map(|trees| trees.get_mut(&number));
        for got in runs {
            got.stall_ms = got.stall_ms.saturating_add(ms);
        }
    }

    /// Whether any attachment of a run, or record kept, has a stall that is not zero.
    pub(super) fn has_stall(&self) -> bool {
        let mut attached = self.runs.values().flat_map(BTreeMap::values);
        attached.any(|got| got.stall_ms > 0) || self.kept.values().any(|ms| *ms > 0)
    }

    /// Takes away every attachment of `run`, and the records kept for it; the trees it had, with
    /// their failures, or none if it attached nothing and nothing is kept for it.
    pub(super) fn remove(&mut self, run: &str) -> Option<Vec<(u64, TreeDigest, Vec<Failure>)>> {
        let before = self.kept.len();
        self.kept.retain(|(_, kept), _| kept != run);
        let dropped = self.kept.len() != before;
        let trees = self.runs.remove(run).unwrap_or_default();
        let ended: Vec<(u64, TreeDigest, Vec<Failure>)> = trees
            .into_iter()
            .map(|(number, got)| (number, got.digest, self.failures_since(number, got.since)))
            .collect();
        for (number, _, _) in &ended {
            self.forget_failures(*number);
        }
        (dropped || !ended.is_empty()).then_some(ended)
    }

    /// The failures of the tree `number` recorded under a number from `since` on, by path.
    fn failures_since(&self, number: u64, since: u64) -> Vec<Failure> {
        self.failures
            .get(&number)
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter(|(at, _)| *at >= since)
            .map(|(_, failure)| failure.clone())
            .collect()
    }

    /// Drops the failures of the tree `number` when nothing is attached to it.
    fn forget_failures(&mut self, number: u64) {
        if !self.is_attached(number) {
            let _ = self.failures.remove(&number);
        }
    }

    /// The runs there are.
    pub(super) fn runs(&self) -> Vec<String> {
        let mut runs: Vec<String> = self.runs.keys().cloned().collect();
        runs.extend(self.kept.keys().map(|(_, run)| run.clone()));
        runs.sort();
        runs.dedup();
        runs
    }

    /// Whether any run has the tree `number`.
    pub(super) fn has_run(&self, number: u64) -> bool {
        self.runs.values().any(|trees| trees.contains_key(&number))
    }

    /// Whether any run has the tree `number`, or a lookup attached it.
    pub(super) fn is_attached(&self, number: u64) -> bool {
        self.implicit.contains_key(&number) || self.has_run(number)
    }

    /// Records that a lookup attached the tree `number`, `digest`, with no run; an implicit
    /// attachment it has already keeps its failures.
    pub(super) fn add_implicit(&mut self, number: u64, digest: TreeDigest) {
        let since = self.recorded;
        let _ = self
            .implicit
            .entry(number)
            .or_insert_with(|| Attached::new(digest, 0, since, None));
    }

    /// Ends the implicit attachment of the tree `number`; the opens that failed under it, by path.
    pub(super) fn remove_implicit(&mut self, number: u64) -> Vec<Failure> {
        let failures = self
            .implicit
            .remove(&number)
            .map(|got| self.failures_since(number, got.since))
            .unwrap_or_default();
        self.forget_failures(number);
        failures
    }

    /// Whether a lookup attached the tree `number` and no run has it.
    pub(super) fn is_implicit_only(&self, number: u64) -> bool {
        self.implicit.contains_key(&number) && !self.has_run(number)
    }

    /// The trees a lookup attached, with their digests, by number.
    pub(super) fn implicit(&self) -> Vec<(u64, TreeDigest)> {
        self.implicit
            .iter()
            .map(|(number, got)| (*number, got.digest))
            .collect()
    }

    /// The trees attached now, by a run or by a lookup, by digest.
    pub(super) fn trees(&self) -> Vec<TreeDigest> {
        let mut trees: Vec<TreeDigest> = self
            .runs
            .values()
            .flat_map(|trees| trees.values().map(|got| got.digest))
            .chain(self.implicit.values().map(|got| got.digest))
            .collect();
        trees.sort_by_key(ToString::to_string);
        trees.dedup();
        trees
    }

    /// The trees attached now, by a run or by a lookup, by number, each once and in order.
    pub(super) fn numbered(&self) -> Vec<(u64, TreeDigest)> {
        let mut trees: Vec<(u64, TreeDigest)> = self
            .runs
            .values()
            .flat_map(|trees| trees.iter().map(|(number, got)| (*number, got.digest)))
            .chain(
                self.implicit
                    .iter()
                    .map(|(number, got)| (*number, got.digest)),
            )
            .collect();
        trees.sort_by_key(|(number, _)| *number);
        trees.dedup_by_key(|(number, _)| *number);
        trees
    }

    /// Each run's attachment, as a digest and a run, by run.
    pub(super) fn listing(&self) -> Vec<(TreeDigest, String)> {
        self.runs
            .iter()
            .flat_map(|(run, trees)| trees.values().map(move |got| (got.digest, run.clone())))
            .collect()
    }

    /// Records `failure` for every attachment of the tree `number`: that of every run that has it,
    /// and that of the lookup that attached it. The tree keeps [`MOST_FAILURES`] failures at the
    /// most, once for all its attachments: when it holds that many, the failures no attachment
    /// answers (recorded before the oldest attachment was made) are dropped, and if it still
    /// holds that many, a failure of another path is not kept, unless it holds the failure of this
    /// path already, which is replaced; each attachment that did not get it is counted. How many
    /// did not.
    pub(super) fn fail(&mut self, number: u64, failure: &Failure) -> u64 {
        let runs = self.runs.values().filter_map(|trees| trees.get(&number));
        let sinces: Vec<u64> = runs
            .chain(self.implicit.get(&number))
            .map(|got| got.since)
            .collect();
        let Some(oldest) = sinces.iter().min().copied() else {
            return 0;
        };
        let held = self.failures.entry(number).or_default();
        if held.len() >= MOST_FAILURES && !held.contains_key(&failure.path) {
            held.retain(|_, (at, _)| *at >= oldest);
        }
        if held.len() >= MOST_FAILURES && !held.contains_key(&failure.path) {
            let omitted = u64::try_from(sinces.len()).unwrap_or(u64::MAX);
            self.omitted = self.omitted.saturating_add(omitted);
            return omitted;
        }
        let _ = held.insert(failure.path.clone(), (self.recorded, failure.clone()));
        self.recorded = self.recorded.saturating_add(1);
        0
    }

    /// The most failures any one tree, with all its attachments, holds now.
    pub(super) fn most_failures_held(&self) -> usize {
        self.failures.values().map(BTreeMap::len).max().unwrap_or(0)
    }

    /// The failures not kept since the start, because their tree held [`MOST_FAILURES`].
    pub(super) fn omitted(&self) -> u64 {
        self.omitted
    }

    /// The text of the file, and where it goes, as the attachments are now: for a write that does
    /// not hold the lock of the attachments.
    pub(super) fn snapshot(&self) -> Snapshot {
        let mut text = String::new();
        let attached = self.runs.iter().flat_map(|(run, trees)| {
            trees
                .values()
                .map(move |got| (got.digest.to_string(), run.clone(), got.stall_ms))
        });
        let kept = self
            .kept
            .iter()
            .map(|((digest, run), ms)| (digest.clone(), run.clone(), *ms));
        for (digest, run, ms) in attached.chain(kept) {
            text.push_str(&format!("{digest} {run}\n"));
            if ms > 0 {
                text.push_str(&format!("{STALL} {digest} {run} {ms}\n"));
            }
        }
        Snapshot {
            file: self.file.clone(),
            text,
        }
    }
}

/// The attachments file as it is to be written: the attachments, one line each.
#[derive(Debug)]
pub(super) struct Snapshot {
    file: PathBuf,
    text: String,
}

impl Snapshot {
    /// Writes the file, by a rename of a file written beside it. The caller serialises the writes
    /// of the file.
    ///
    /// # Errors
    /// What the system said.
    pub(super) fn write(&self) -> io::Result<()> {
        let mut new = self.file.clone().into_os_string();
        new.push(".new");
        std::fs::write(&new, &self.text)?;
        std::fs::rename(&new, &self.file)
    }
}

#[cfg(test)]
#[path = "attach_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "attach_slots_tests.rs"]
mod slots_tests;

#[cfg(test)]
#[path = "attach_stall_tests.rs"]
mod stall_tests;
