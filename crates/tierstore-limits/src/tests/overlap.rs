//! The overlap of a hand-over: [`Manager::begin_overlap`] splits the budgets of what the machine
//! has once (the memory, the machine's part of the descriptors) and sweeps the unused items down
//! to them, and keeps the items in use; the process's own limit of descriptors, the connections,
//! the tables and the volume's bytes are not split; [`Manager::end_overlap`] makes the budgets
//! whole again and wakes what waits for them; each is idempotent.

use crate::Resource::{
    Attachments, CacheDisk, CacheReserved, Descriptors, FrontConnections, Memory, OutboxBytes,
    Placements, PutDirs, S3Connections, Sources,
};
use crate::{Charge, Manager, Overlap, Refusal, Resource, Why};

use super::held;
use super::store::with;

/// A budget of 1,000 of every resource, the descriptors' own limit `own`.
fn every_budget(own: u64) -> Manager {
    Resource::ALL
        .into_iter()
        .fold(Manager::builder(), |b, r| b.budget(r, 1000, "test"))
        .process_limit(Descriptors, own)
        .build()
}

/// The budget used of each resource of `m`, in the order of [`Resource::ALL`].
fn budgets(m: &Manager) -> Vec<u64> {
    Resource::ALL.map(|r| m.row(r).budget).to_vec()
}

/// Asserts that the process's own limit bounds the budget used whatever the budget: the lower of
/// the two, less the carve-outs; and that a manager with none uses its whole budget. Catches an own
/// limit that is not applied, or applied in place of a lower budget.
#[test]
fn the_budget_used_is_the_lower_of_the_budget_and_the_process_limit() {
    let m = every_budget(600);
    assert_eq!(m.row(Descriptors).budget, 600);
    m.carve(Descriptors, "s3", 100);
    assert_eq!(m.row(Descriptors).budget, 500);
    assert_eq!(every_budget(4000).row(Descriptors).budget, 1000);
    assert_eq!(Manager::unlimited().row(Descriptors).budget, u64::MAX);
}

/// Asserts that the overlap halves the memory and the machine's part of the descriptors (a budget
/// of 1,000 with an own limit of 4,000 becomes 500), never splits the descriptors' own limit (one
/// of 300, 200 once its carve-out of 100 is taken, stays 200; one of 600 gives way to the halved
/// machine's part, 500), takes the carve-outs whole, and leaves every other resource as it was; and
/// that the end gives every budget back. Catches a split of the own limit (a process with a low
/// `RLIMIT_NOFILE` would be halved for nothing), a split of a resource each process has of its
/// own, and a split that is not undone.
#[test]
fn the_overlap_splits_the_memory_and_the_machine_part_of_the_descriptors_alone() {
    let m = every_budget(4000);
    let before = budgets(&m);
    assert!(!m.overlapping());
    assert!(m.begin_overlap().is_some());
    assert!(m.overlapping());
    for (r, was) in Resource::ALL.into_iter().zip(&before) {
        let want = match r.overlap() {
            Overlap::Split(share) => was * u64::from(share) / 1000,
            Overlap::PerProcess | Overlap::Volume => *was,
        };
        assert_eq!(m.row(r).budget, want, "{r}");
        assert_eq!(
            m.share_of(r),
            if r.overlap() == Overlap::Split(500) {
                500
            } else {
                1000
            }
        );
    }
    assert_eq!(
        (m.row(Memory).budget, m.row(Descriptors).budget),
        (500, 500)
    );
    assert!(m.end_overlap());
    assert!(!m.overlapping());
    assert_eq!(budgets(&m), before);
    assert_eq!((m.share_of(Memory), m.share_of(Descriptors)), (1000, 1000));

    let low = every_budget(300);
    low.carve(Descriptors, "front", 100);
    assert_eq!(low.row(Descriptors).budget, 200);
    low.begin_overlap();
    assert_eq!(
        low.row(Descriptors).budget,
        200,
        "the own limit is not split"
    );
    let between = every_budget(600);
    between.begin_overlap();
    assert_eq!(between.row(Descriptors).budget, 500);
}

/// Asserts that the connections, the put tables, the placements, the sources, the attachments and
/// the volume's bytes keep their whole budget through the overlap. Catches a split of what each
/// process has of its own (its own S3 pools and listening sockets), which would halve a node's
/// connections for the length of every hand-over, and a split of the volume's bytes, which one
/// budget bounds for both.
#[test]
fn s3_and_front_budgets_are_not_split() {
    let m = every_budget(u64::MAX);
    m.begin_overlap();
    for r in [
        S3Connections,
        FrontConnections,
        PutDirs,
        Placements,
        Sources,
        Attachments,
        CacheDisk,
        CacheReserved,
        OutboxBytes,
    ] {
        assert_eq!(m.row(r).budget, 1000, "{r}");
        assert_eq!(m.share_of(r), 1000, "{r}");
    }
}

/// Asserts that a second begin changes nothing (the budgets stay halved, not quartered, and no
/// sweep runs), that a second end changes nothing, and that an end with no overlap begun changes
/// nothing. Catches a begin that splits again on each call (a successor told twice would keep a
/// quarter) and an end that raises budgets it never split.
#[test]
fn begin_and_end_are_idempotent() {
    let m = every_budget(u64::MAX);
    assert!(!m.end_overlap(), "no overlap begun");
    assert_eq!(m.row(Memory).budget, 1000);
    assert!(m.begin_overlap().is_some());
    assert!(m.begin_overlap().is_none());
    assert_eq!(m.row(Memory).budget, 500);
    assert!(m.end_overlap());
    assert!(!m.end_overlap());
    assert_eq!(m.row(Memory).budget, 1000);
}

/// Asserts that the begin sweeps: with 700 of a budget of 1,000 descriptors held by items, the
/// halved budget (500) is passed, and the least recently used unused items go until 400 (80
/// percent of it) are held; the oldest item, in use, stays, and so do the newest. Catches a split
/// that only lowers the number and leaves the items above it until the next sweep of the loops.
#[test]
fn the_begin_sweeps_the_unused_items_down_to_the_split_and_keeps_those_in_use() {
    let (m, store, kind) = with(Manager::builder().budget(Descriptors, 1000, "test"), 64);
    let ids = store.fill(&m, kind, 700, 1);
    store.heat(ids[0], true);
    let report = m.begin_overlap().unwrap();
    assert_eq!(held(&m, Descriptors), 400);
    assert_eq!(report.let_go, 300);
    assert!(report.skipped_in_use >= 1);
    assert!(store.has(ids[0]), "the oldest is in use");
    assert!(!store.has(ids[1]));
    assert!(store.has(ids[699]));
}

/// Asserts that with every item in use, the split lets go of none, a new request is refused with
/// the split budget's numbers (budget 500, held 700, all in use), and once the overlap ends the
/// same request fits. Catches an in-use item let go of to make the split fit, and a refusal that
/// names the whole budget.
#[test]
fn in_use_items_survive_the_split_and_a_new_request_is_refused_with_the_numbers() {
    let (m, store, kind) = with(Manager::builder().budget(Descriptors, 1000, "test"), 64);
    for id in store.fill(&m, kind, 700, 1) {
        store.heat(id, true);
    }
    store.set_census(Charge::of(Descriptors, 700));
    assert_eq!(m.begin_overlap().unwrap().let_go, 0);
    assert_eq!(held(&m, Descriptors), 700);
    let refusal = m.reserve(&Charge::of(Descriptors, 3)).unwrap_err();
    assert_eq!(
        refusal,
        Refusal {
            resource: Descriptors,
            budget: 500,
            held: 700,
            needed: 3,
            in_use: 700,
            why: Why::Full,
        }
    );
    assert_eq!(
        refusal.to_string(),
        "descriptors: budget 500, held 700 (700 in use), needed 3: every item that holds it \
         is in use"
    );
    assert!(m.end_overlap());
    drop(m.reserve(&Charge::of(Descriptors, 3)).unwrap());
    drop(store);
}
