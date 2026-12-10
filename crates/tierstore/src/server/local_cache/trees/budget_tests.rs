//! The byte budget of the trees of records: a create of a new tree of records past it is refused
//! and counted, nothing else is, and the bytes of a tree go with its last placement.

use super::budget::{MOST_V1_RECORD_BYTES, RecordBudget};
use super::testing::{Bench, built, fs_at};
use super::{CreateError, CreateRequest};
use crate::{NewEntry, NewKind};

/// A request to place at `at` the tree that is one empty directory named `name`: a tree of
/// records of its own for each name.
fn dir_request(name: &str, at: &str) -> CreateRequest {
    CreateRequest {
        built: built(vec![NewEntry {
            path: name.to_owned(),
            kind: NewKind::Dir { mode: None },
        }]),
        at: vec![fs_at(at)],
        ttl: None,
        ready: false,
    }
}

/// Asserts the families of a budget that holds nothing, in full, and the bound it starts with.
#[test]
fn the_budget_starts_at_the_constant_and_renders_in_full() {
    assert_eq!(MOST_V1_RECORD_BYTES, 4 << 30);
    assert_eq!(
        RecordBudget::default().render(),
        "# TYPE tierstore_trees_record_bytes gauge\n\
         tierstore_trees_record_bytes 0\n\
         # TYPE tierstore_trees_record_bytes_limit gauge\n\
         tierstore_trees_record_bytes_limit 4294967296\n\
         # TYPE tierstore_trees_record_refused_total counter\n\
         tierstore_trees_record_refused_total 0\n"
    );
}

/// Asserts the budget at its bound: a new tree of records one byte past it is refused, with the
/// bytes held, those it needs and the bound in the error, the refusal counted, the store holding
/// nothing of it; a tree the store holds is placed again at another location, and a lease
/// refreshed, though the budget is full; a tree that exactly fills the budget is taken; and once
/// the placements of a tree are released its bytes are free, and a tree refused before is taken.
#[tokio::test]
async fn a_new_tree_of_records_past_the_budget_is_refused_until_room_is_freed() {
    let bench = Bench::new("trees-budget").await;
    let store = &bench.store;
    let first = store.create(bench.request(vec![fs_at("a")])).unwrap();
    let (held_a, limit, refused) = store.record_counts();
    assert!(held_a > 0);
    assert_eq!((limit, refused), (MOST_V1_RECORD_BYTES, 0));
    let text = bench.rig.cache.metrics();
    assert!(
        text.contains(&format!("tierstore_trees_record_bytes {held_a}\n")),
        "{text}"
    );

    // The budget is exactly what is held: one more tree is past it.
    store.limit_records_to(held_a);
    let past = store.create(dir_request("b", "b")).unwrap_err();
    let CreateError::RecordsFull { held, need, max } = past else {
        panic!("{past:?}");
    };
    assert_eq!((held, max), (held_a, held_a));
    assert!(need > 0);
    assert_eq!(store.record_counts(), (held_a, held_a, 1));
    assert_eq!(store.sizes(), (1, 1));
    let text = bench.rig.cache.metrics();
    assert!(
        text.contains("tierstore_trees_record_refused_total 1\n"),
        "{text}"
    );

    // A tree held already adds nothing: another place for it, and a refresh, are taken.
    let again = store.create(bench.request(vec![fs_at("a2")])).unwrap();
    assert!(again.created && !again.new_tree);
    let refresh = store.create(bench.request(vec![fs_at("a")])).unwrap();
    assert!(!refresh.created);
    assert_eq!(store.sizes(), (2, 1));
    assert_eq!(store.record_counts(), (held_a, held_a, 1));

    // A tree that fills the budget to the byte is taken, and the next one is refused.
    store.limit_records_to(held_a + need);
    let second = store.create(dir_request("b", "b")).unwrap();
    assert!(second.new_tree);
    assert_eq!(store.record_counts(), (held_a + need, held_a + need, 1));
    assert!(matches!(
        store.create(dir_request("c", "c")),
        Err(CreateError::RecordsFull { .. })
    ));
    assert_eq!(store.record_counts().2, 2);

    // The first tree goes with both its placements; the room it held is taken by the next.
    store.release(&first.placement).unwrap();
    store.release(&again.placement).unwrap();
    assert_eq!(store.record_counts(), (need, held_a + need, 2));
    assert_eq!(store.sizes(), (1, 1));
    let third = store.create(bench.request(vec![fs_at("a")])).unwrap();
    assert!(third.new_tree);
    assert_eq!(store.record_counts(), (held_a + need, held_a + need, 2));
}

/// Asserts that the budget counts no image: with the bound at zero a tree that is a version 2 list
/// is placed and holds no bytes, while a tree of records is refused.
#[tokio::test]
async fn an_image_is_placed_past_the_budget_and_holds_none_of_it() {
    let bench = Bench::new("trees-budget-image").await;
    let store = &bench.store;
    store.limit_records_to(0);
    let image = store
        .create_image(bench.image_request(vec![fs_at("img")]))
        .unwrap();
    assert!(image.new_tree);
    assert_eq!(store.record_counts(), (0, 0, 0));
    let records = store.create(bench.request(vec![fs_at("rec")])).unwrap_err();
    assert!(matches!(
        records,
        CreateError::RecordsFull {
            held: 0,
            max: 0,
            ..
        }
    ));
    assert_eq!(store.record_counts(), (0, 0, 1));
    assert_eq!(store.sizes(), (1, 1));
}

/// Asserts that the store's account of the bytes of its trees of records is adopted by its
/// resource manager, not doubled: the manager's budget is the bound (lowered with it), what it
/// holds is the store's own count, all in use, a create refused for the bound is one refusal of
/// the manager beside the store's counter, the bytes go with the last placement, and the store's
/// three families are on the cache's page once each while the manager names none of them. Catches
/// a second count that drifts from the store's, a refusal not told to the manager, and the store's
/// families rendered again by the manager.
#[tokio::test]
async fn record_bytes_rows_report_budget_held_in_use() {
    use tierstore_limits::Resource;
    let bench = Bench::new("trees-budget-account").await;
    let store = &bench.store;
    let limits = store.limits();
    let row = || limits.row(Resource::RecordBytes);
    assert_eq!((row().budget, row().held), (MOST_V1_RECORD_BYTES, 0));
    let first = store.create(bench.request(vec![fs_at("a")])).unwrap();
    let held = store.record_counts().0;
    assert_eq!((row().held, row().in_use, row().unused), (held, held, 0));
    store.limit_records_to(held);
    assert!(matches!(
        store.create(dir_request("b", "b")),
        Err(CreateError::RecordsFull { .. })
    ));
    assert_eq!((row().budget, row().refusals), (held, 1));
    assert_eq!(store.record_counts().2, 1);
    store.release(&first.placement).unwrap();
    assert_eq!(row().held, 0);
    let page = bench.rig.cache.metrics();
    for family in [
        "tierstore_trees_record_bytes",
        "tierstore_trees_record_bytes_limit",
        "tierstore_trees_record_refused_total",
    ] {
        let typed = format!("# TYPE {family} ");
        assert_eq!(page.matches(&typed).count(), 1, "{family}\n{page}");
    }
    let rendered = limits.render();
    assert!(!rendered.contains("tierstore_trees_record"), "{rendered}");
    assert!(
        rendered.contains("tierstore_resource_refusals_total{resource=\"record_bytes\"} 1\n"),
        "{rendered}"
    );
}
