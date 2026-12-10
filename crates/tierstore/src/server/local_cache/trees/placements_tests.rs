//! The account of the placements: a create past the budget is refused with its numbers, a
//! placement is charged for as long as the store holds it (a released one a read holds
//! included), a start charges what its directory holds whatever the budget, an expired placement
//! nothing holds leaves the account before the bound refuses anything, and a live one never does.

use std::time::Duration;

use tierstore_limits::{Manager, Refusal, Resource, Row, Why};

use super::testing::{Bench, built, fs_at};
use super::{CreateError, CreateRequest, TreeStore, TreesConfig};
use crate::{NewEntry, NewKind};

const HOUR: u64 = 3600 * 1000;

/// A create of a tree of one directory at the path `at`, lasting `ttl` (the default if none).
fn at(path: &str, ttl: Option<Duration>) -> CreateRequest {
    CreateRequest {
        built: built(vec![NewEntry {
            path: "d".to_owned(),
            kind: NewKind::Dir { mode: None },
        }]),
        at: vec![fs_at(path)],
        ttl,
        ready: false,
    }
}

/// The numbers of the placements' account of `store`.
fn placements(store: &TreeStore) -> Row {
    store.limits().row(Resource::Placements)
}

/// A bench whose store holds at most `most` placements.
async fn bounded(name: &str, most: usize) -> Bench {
    let config = TreesConfig {
        max_placements: most,
        ..TreesConfig::default()
    };
    Bench::with(name, config).await
}

/// Asserts that a create past `trees.max_placements` is refused with the placements' budget, what
/// they hold and what the create needed, by exact equality of the error and its text, that the
/// refusal is counted and changes nothing, and that every placement held is in use. Catches a
/// refusal that says a bare count of the placements alive.
#[tokio::test]
async fn placement_refusal_names_placements_budget_held_needed() {
    let bench = bounded("trees-account-refused", 2).await;
    let store = &bench.store;
    store.create(at("one", None)).unwrap();
    store.create(at("two", None)).unwrap();
    let refused = store.create(at("three", None)).unwrap_err();
    let refusal = Refusal {
        resource: Resource::Placements,
        budget: 2,
        held: 2,
        needed: 1,
        in_use: 2,
        why: Why::Full,
    };
    assert_eq!(refused, CreateError::TooMany(refusal));
    assert_eq!(
        refused.to_string(),
        "too many placements: placements: budget 2, held 2 (2 in use), needed 1: every item that \
         holds it is in use"
    );
    let row = placements(store);
    assert_eq!((row.budget, row.held, row.in_use), (2, 2, 2));
    assert_eq!((row.refusals, row.in_use_peak), (1, 2));
    assert_eq!(store.sizes().0, 2);
    assert!(store.locate_fs("three").is_none());
}

/// Asserts that a released placement a read still holds keeps its slot until the read ends, and
/// that a create of a new placement is refused meanwhile at a budget of one; then that the slot
/// is released with the read. Catches a slot released at the release while the placement is still
/// held in memory.
#[tokio::test]
async fn a_released_placement_held_by_a_read_stays_charged_until_the_read_ends() {
    let bench = bounded("trees-account-read", 1).await;
    let store = &bench.store;
    let made = store.create(at("held", None)).unwrap();
    let read = store.open_read(&made.placement).unwrap();
    store.release(&made.placement).unwrap();
    assert_eq!(placements(store).held, 1);
    assert_eq!(store.sizes().0, 1);
    assert!(matches!(
        store.create(at("other", None)),
        Err(CreateError::TooMany(_))
    ));
    drop(read);
    assert_eq!(store.sizes().0, 0);
    assert_eq!(placements(store).held, 0);
    store.create(at("other", None)).unwrap();
    assert_eq!(placements(store).held, 1);
}

/// Asserts that a placement made again over a released one that a read still holds takes the
/// released one's slot, not a second, and keeps it once the read ends. Catches a create that
/// charges the same placement twice, or releases its slot with the placement it replaces.
#[tokio::test]
async fn a_placement_made_again_over_a_released_held_one_keeps_one_slot() {
    let bench = bounded("trees-account-again", 1).await;
    let store = &bench.store;
    let made = store.create(at("again", None)).unwrap();
    let read = store.open_read(&made.placement).unwrap();
    store.release(&made.placement).unwrap();
    let again = store.create(at("again", None)).unwrap();
    assert_eq!(again.placement, made.placement);
    assert_eq!(placements(store).held, 1);
    drop(read);
    assert_eq!(placements(store).held, 1);
    assert!(store.locate_fs("again").is_some());
    assert_eq!(placements(store).refusals, 0);
}

/// Asserts that at 91 placements of a budget of 100, one whose lease has ended and that nothing
/// holds leaves the account at the next step of the store's loop, before any create reaches the
/// bound, and that the step takes nothing else. Catches an account that keeps the slot of a
/// placement that was purged.
#[tokio::test]
async fn an_expired_unheld_placement_is_purged_early_at_91_percent() {
    let bench = bounded("trees-account-early", 100).await;
    let store = &bench.store;
    store
        .create(at("short", Some(Duration::from_secs(1))))
        .unwrap();
    for n in 0..90 {
        store.create(at(&format!("long/{n}"), None)).unwrap();
    }
    assert_eq!(placements(store).held, 91);
    bench.rig.clock.advance(1000);
    store.step();
    let row = placements(store);
    assert_eq!((row.held, row.in_use, row.refusals), (90, 90, 0));
    assert_eq!(store.sizes().0, 90);
    assert!(store.locate_fs("short").is_none() && store.locate_fs("long/89").is_some());
}

/// Asserts that at the bound a step lets go of no live placement (one held by its lease, one held
/// by a read past its lease), that the next create is refused with the numbers, and that both
/// are still found. Catches an early purge that takes a placement in use.
#[tokio::test]
async fn a_live_placement_is_never_purged_at_the_bound() {
    let bench = bounded("trees-account-live", 2).await;
    let store = &bench.store;
    let leased = store.create(at("leased", None)).unwrap();
    let read = store
        .create(at("read", Some(Duration::from_secs(1))))
        .unwrap();
    let hold = store.open_read(&read.placement).unwrap();
    bench.rig.clock.advance(HOUR);
    store.step();
    assert_eq!(placements(store).held, 2);
    assert!(store.placement(&leased.placement).is_some());
    assert!(store.placement(&read.placement).is_some());
    let refused = store.create(at("third", None)).unwrap_err();
    assert!(
        matches!(
            refused,
            CreateError::TooMany(Refusal {
                held: 2,
                budget: 2,
                ..
            })
        ),
        "{refused}"
    );
    drop(hold);
    assert_eq!(placements(store).held, 1);
}

/// Asserts that a start that reads more live placements than `trees.max_placements` keeps every
/// one and charges each, refusing none and counting no refusal, that a create is refused until
/// enough of them end, and that the slots come back as they are released. Catches a start that
/// drops placements, or refuses its own, for the bound.
#[tokio::test]
async fn start_reads_more_placements_than_the_budget_and_charges_without_refusing() {
    let bench = Bench::new("trees-account-start").await;
    let made: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .map(|path| bench.store.create(at(path, None)).unwrap().placement)
        .collect();
    let cache = bench.rig.reopen();
    let config = TreesConfig {
        max_placements: 2,
        ..TreesConfig::default()
    };
    let limits = Manager::unlimited();
    let store = TreeStore::open_with(cache, config, limits.clone()).unwrap();
    assert_eq!(store.sizes().0, 3);
    let row = limits.row(Resource::Placements);
    assert_eq!(
        (row.budget, row.held, row.in_use, row.refusals),
        (2, 3, 3, 0)
    );
    assert!(matches!(
        store.create(at("d", None)),
        Err(CreateError::TooMany(Refusal { held: 3, .. }))
    ));
    store.release(&made[0]).unwrap();
    store.release(&made[1]).unwrap();
    assert_eq!(limits.row(Resource::Placements).held, 1);
    store.create(at("d", None)).unwrap();
    assert_eq!(limits.row(Resource::Placements).held, 2);
}

/// Asserts that a store opened with the process's manager makes `trees.max_placements` its budget
/// of placements and exports the account before any placement is made, and that a store that
/// reads its directory again (the cache took the lock again) keeps one slot for each placement,
/// not one for each read. Catches a re-read that adds the placements it reads to those it held.
#[tokio::test]
async fn a_read_again_of_the_directory_charges_each_placement_once() {
    let bench = Bench::new("trees-account-again-read").await;
    let row = placements(&bench.store);
    assert_eq!((row.budget, row.held), (1024, 0));
    assert!(
        bench
            .store
            .limits()
            .snapshot()
            .rows
            .iter()
            .any(|row| row.resource == Resource::Placements)
    );
    bench.store.create(at("one", None)).unwrap();
    bench.store.create(at("two", None)).unwrap();
    bench.store.load().unwrap();
    assert_eq!(bench.store.sizes().0, 2);
    assert_eq!(placements(&bench.store).held, 2);
}
