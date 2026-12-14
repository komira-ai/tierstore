//! The sweep: for each resource above the high mark, let go of the least recently used items
//! that are not in use and free it, until it is at or below the low mark.

use std::collections::BTreeMap;
use std::iter;
use std::mem;
use std::sync::Arc;

use crate::account::Account;
use crate::kind::{ItemRef, Kind, KindId, LetGo};
use crate::lru::Taken;
use crate::manager::{Manager, Shared};
use crate::resource::Resource;

/// The thousandths of a budget above which the sweep lets go of items (and the pressure callback
/// is called once per crossing).
pub const HIGH_PERMILLE: u32 = 900;
/// The thousandths of a budget the sweep lets go of items down to.
pub const LOW_PERMILLE: u32 = 800;
/// The most items one pass of the sweep examines for one resource, so that a pass never costs
/// more than a bounded scan however many items are in use.
pub const SCAN_CAP: usize = 4096;

/// What one call of [`Manager::sweep`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// The items let go.
    pub let_go: u64,
    /// The items left on the list because they were in use: by [`Kind::in_use`], or taken into
    /// use before [`Kind::let_go`] ([`LetGo::Busy`]).
    pub skipped_in_use: u64,
    /// The items a kind kept though not in use ([`LetGo::Kept`], or no answer), and the items of
    /// a kind this manager does not know.
    pub kept: u64,
    /// The items examined, every pass together.
    pub examined: u64,
    /// For each resource a pass ran for, in the order of [`Resource::ALL`], what `held` fell by
    /// while its kinds let go of items.
    pub freed: Vec<(Resource, u64)>,
    /// The resources the sweep backs off from, above the high mark or above the low mark on the
    /// way down from it: their pass freed nothing, or an earlier one did and nothing has changed
    /// since.
    pub stuck: Vec<Resource>,
}

impl Manager {
    /// Lets go of items to bring each resource above [`HIGH_PERMILLE`] of its budget to
    /// [`LOW_PERMILLE`] or below, least recently used first, never one in use.
    ///
    /// A pass examines at most [`SCAN_CAP`] items, so a call lets go of at most that many: with
    /// more to let go of, the pass leaves the resource marked, and the calls after it go on from
    /// where it stopped down to the low mark, though the resource is under the high mark by then.
    /// The mark ends once a call, or a release, finds the resource at or below the low mark.
    ///
    /// For each such resource it runs the kinds' census (the sampled part of `in_use`), then takes
    /// batches of items whose charge names the resource, from the resource's cursor on (wrapping
    /// to the front once), at most [`SCAN_CAP`] examined. Each batch is marked leaving under the
    /// manager's lock; the lock is dropped; each kind is asked [`Kind::in_use`] of its items and
    /// [`Kind::let_go`] once for those not in use; the lock is taken again to settle. A pass that
    /// frees nothing makes the sweep of the resource back off until a release, an item turning
    /// unused ([`Manager::note_unused`]), a budget change or a new item. A resource another sweep
    /// is already letting go of is passed over. Dead slots are taken off the list first when they
    /// are many. A resource with a shedder ([`Manager::shed_with`]) is let go of by it instead of
    /// by its items: asked to bring the account to the low mark, at most
    /// [`SHED_ROUNDS`](crate::SHED_ROUNDS) times.
    ///
    /// Each call ends by asking the request at the head of each queue of waiting requests to try
    /// again to make room for itself (see [`Manager::admit`]).
    ///
    /// Call it with no lock of a caller or a kind held, and not on a thread of an async runtime:
    /// the kinds' callbacks take their own locks and may block.
    pub fn sweep(&self) -> SweepReport {
        let mut report = SweepReport::default();
        self.shared.reap();
        for resource in Resource::ALL {
            let account = self.shared.account(resource);
            if !account.wants_sweep(HIGH_PERMILLE, LOW_PERMILLE) {
                continue;
            }
            if account.is_stuck() {
                report.stuck.push(resource);
                continue;
            }
            if account.begin_sweep() {
                let _sweeping = Sweeping(account);
                match self.shared.shedder(resource) {
                    Some(shedder) => self.shed_pass(resource, &shedder, &mut report),
                    None => self.pass(resource, &mut report),
                }
            }
        }
        // Each sweep is a tick at which the heads of the queues try again to make room.
        self.shared.kick();
        report
    }

    /// One pass of the sweep of `resource`.
    fn pass(&self, resource: Resource, report: &mut SweepReport) {
        let account = self.shared.account(resource);
        account.probe();
        self.census(resource);
        let mut scan = self.shared.scan(resource, SCAN_CAP);
        let let_go = report.let_go;
        let mut freed = 0u64;
        while account.above(LOW_PERMILLE) {
            let (batch, kinds) = self
                .shared
                .take_batch(&mut scan, (account.excess(LOW_PERMILLE), usize::MAX));
            if batch.is_empty() {
                break;
            }
            freed = freed.saturating_add(send(&self.shared, batch, &kinds, resource, report));
        }
        report.examined += scan.examined;
        report.freed.push((resource, freed));
        account.drained(LOW_PERMILLE);
        if account.end_probe(freed == 0 && report.let_go == let_go) {
            report.stuck.push(resource);
        }
    }

    /// Sets the sampled in-use part of `resource` to what the kinds' census says.
    pub(crate) fn census(&self, resource: Resource) {
        let in_use = self.shared.kinds().iter().fold(0u64, |sum, kind| {
            sum.saturating_add(kind.census(resource).get(resource))
        });
        self.set_in_use(resource, in_use);
    }
}

/// Gives a resource back when its sweep ends, also when a kind's callback panics (else no sweep
/// would take it again).
struct Sweeping<'a>(&'a Account);

impl Drop for Sweeping<'_> {
    fn drop(&mut self) {
        self.0.end_sweep();
    }
}

/// A batch out to its kinds: settled when dropped, also when a kind's callback panics (else its
/// items would stay marked leaving, never to be let go).
struct Out<'a> {
    shared: &'a Shared,
    batch: Vec<Taken>,
}

impl Drop for Out<'_> {
    fn drop(&mut self) {
        self.shared.settle(mem::take(&mut self.batch));
    }
}

/// Sends `batch` out to its kinds to free `resource` ([`answer`]) and settles it; says what `held`
/// of `resource` fell by meanwhile.
pub(crate) fn send(
    shared: &Shared,
    batch: Vec<Taken>,
    kinds: &[Arc<dyn Kind>],
    resource: Resource,
    report: &mut SweepReport,
) -> u64 {
    let account = shared.account(resource);
    let before = account.held();
    let out = Out { shared, batch };
    answer(&out.batch, kinds, resource, report);
    let freed = before.saturating_sub(account.held());
    drop(out);
    freed
}

/// Asks each kind of the batch which of its items are in use and lets go of the others, one
/// `let_go` call per kind, with no lock of the manager held.
fn answer(batch: &[Taken], kinds: &[Arc<dyn Kind>], resource: Resource, report: &mut SweepReport) {
    let mut groups: BTreeMap<KindId, Vec<ItemRef>> = BTreeMap::new();
    for taken in batch {
        groups
            .entry(taken.kind)
            .or_default()
            .push(taken.item.clone());
    }
    for (id, items) in groups {
        let Some(kind) = kinds.get(id.index()) else {
            // A kind this manager does not know (an id of another manager's): nothing to ask.
            report.kept += items.len() as u64;
            continue;
        };
        let (busy, free): (Vec<ItemRef>, Vec<ItemRef>) = items
            .into_iter()
            .partition(|item| kind.in_use(item, resource));
        report.skipped_in_use += busy.len() as u64;
        if free.is_empty() {
            continue;
        }
        let outcomes = kind
            .let_go(&free, resource)
            .into_iter()
            .chain(iter::repeat(LetGo::Kept))
            .take(free.len());
        for outcome in outcomes {
            match outcome {
                LetGo::Gone => report.let_go += 1,
                LetGo::Kept => report.kept += 1,
                LetGo::Busy => report.skipped_in_use += 1,
            }
        }
    }
}
