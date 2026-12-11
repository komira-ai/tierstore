//! The export: which resources are rendered, every family of each, carve-outs and external gauges.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::Resource::{Descriptors, Memory, S3Connections};
use crate::{Charge, Manager, Row, Snapshot};

/// The whole text for two charged resources: every family once, its `# HELP` and `# TYPE` lines,
/// one sample per resource in the order of `Resource::ALL`, the carve-out with its user. Catches a
/// family missing, a family split by resource (invalid text format) or a wrong value in a row.
#[test]
fn render_has_all_families_for_every_charged_resource() {
    let m = Manager::builder()
        .budget(Descriptors, 100, "rlimit")
        .budget(Memory, 1000, "ram")
        .build();
    m.carve(Descriptors, "s3", 30);
    let _three = m.try_reserve(&Charge::of(Descriptors, 3)).unwrap();
    let _lease = m.fixed(Charge::of(Memory, 64));
    m.try_reserve(&Charge::of(Memory, 1000)).unwrap_err();
    m.set_in_use(Memory, 10);
    let expected = "\
# HELP tierstore_resource_budget The budget of each resource: the limit read at start or set since, times this process's share, less the carve-outs.
# TYPE tierstore_resource_budget gauge
tierstore_resource_budget{resource=\"descriptors\"} 70
tierstore_resource_budget{resource=\"memory\"} 1000
# HELP tierstore_resource_held What is charged against each resource: reservations, leases and the gauges read at this scrape.
# TYPE tierstore_resource_held gauge
tierstore_resource_held{resource=\"descriptors\"} 3
tierstore_resource_held{resource=\"memory\"} 64
# HELP tierstore_resource_in_use What of held cannot be let go. Exact for reservations and fixed leases (counted as they change) and for the gauges read at this scrape; sampled at the last census for items held only through a reference count.
# TYPE tierstore_resource_in_use gauge
tierstore_resource_in_use{resource=\"descriptors\"} 3
tierstore_resource_in_use{resource=\"memory\"} 74
# HELP tierstore_resource_unused Held less in_use: what could be let go.
# TYPE tierstore_resource_unused gauge
tierstore_resource_unused{resource=\"descriptors\"} 0
tierstore_resource_unused{resource=\"memory\"} 0
# HELP tierstore_resource_in_use_peak The highest in_use seen since start: the exact part at each change, the sampled part at each census, the gauges at each scrape.
# TYPE tierstore_resource_in_use_peak gauge
tierstore_resource_in_use_peak{resource=\"descriptors\"} 3
tierstore_resource_in_use_peak{resource=\"memory\"} 74
# HELP tierstore_resource_waits_total The requests that waited for room in each resource.
# TYPE tierstore_resource_waits_total counter
tierstore_resource_waits_total{resource=\"descriptors\"} 0
tierstore_resource_waits_total{resource=\"memory\"} 0
# HELP tierstore_resource_refusals_total The requests refused for want of each resource.
# TYPE tierstore_resource_refusals_total counter
tierstore_resource_refusals_total{resource=\"descriptors\"} 0
tierstore_resource_refusals_total{resource=\"memory\"} 1
# HELP tierstore_resource_sweep_stuck 1 while the sweep of each resource backs off: its last pass let go of nothing, and no release, item turning unused, budget change or new item has come since; else 0.
# TYPE tierstore_resource_sweep_stuck gauge
tierstore_resource_sweep_stuck{resource=\"descriptors\"} 0
tierstore_resource_sweep_stuck{resource=\"memory\"} 0
# HELP tierstore_resource_carved What is taken out of each budget for a user bounded by a constant.
# TYPE tierstore_resource_carved gauge
tierstore_resource_carved{resource=\"descriptors\",user=\"s3\"} 30
";
    assert_eq!(m.render(), expected);
    assert_eq!(m.row(Descriptors).source, "rlimit");
    assert_eq!(Manager::unlimited().row(Memory).source, "unlimited");
}

/// A resource nothing has charged, carved, watched or adopted is left out, so no `held 0` row
/// claims a resource is bounded when nothing counts it; a manager with none renders nothing.
/// Catches rows for resources with no adopter.
#[test]
fn uncharged_resource_is_not_rendered() {
    let m = Manager::builder()
        .budget(Descriptors, 10, "test")
        .budget(Memory, 10, "test")
        .build();
    assert_eq!(m.render(), "");
    assert_eq!(
        m.snapshot(),
        Snapshot {
            rows: vec![],
            carves: vec![]
        }
    );
    let _one = m.try_reserve(&Charge::of(Descriptors, 1)).unwrap();
    let text = m.render();
    assert!(text.contains("resource=\"descriptors\""), "{text}");
    assert!(!text.contains("resource=\"memory\""), "{text}");
    assert!(!text.contains("tierstore_resource_carved"), "{text}");
}

/// Asserts that only `adopt` makes a resource adopted: a carve-out and a watch export its account
/// but leave it not adopted, and an adoption is seen at once. Catches an exporter that cannot tell
/// a resource an adopter charges from one a carve-out alone marked.
#[test]
fn only_an_adopter_makes_a_resource_adopted() {
    let m = Manager::builder()
        .budget(Descriptors, 100, "rlimit")
        .build();
    m.carve(Descriptors, "s3", 30);
    m.watch(S3Connections, Arc::new(|| (0, 0)));
    assert_eq!(m.snapshot().rows.len(), 2, "both are exported");
    assert!(!m.is_adopted(Descriptors));
    assert!(!m.is_adopted(S3Connections));
    m.adopt(Descriptors);
    assert!(m.is_adopted(Descriptors));
    assert!(!m.is_adopted(Memory));
}

/// An adopted resource with a budget of 0 renders its rows, every value 0. Catches a zero budget
/// left out or divided by.
#[test]
fn a_zero_budget_is_rendered() {
    let m = Manager::builder().budget(Memory, 0, "cgroup").build();
    m.adopt(Memory);
    assert_eq!(
        m.snapshot(),
        Snapshot {
            rows: vec![Row {
                resource: Memory,
                budget: 0,
                source: String::from("cgroup"),
                held: 0,
                in_use: 0,
                unused: 0,
                in_use_peak: 0,
                waits: 0,
                refusals: 0,
                carved: 0,
                sweep_stuck: false,
            }],
            carves: vec![],
        }
    );
    assert!(
        m.render()
            .contains("tierstore_resource_budget{resource=\"memory\"} 0\n")
    );
}

/// A carve-out lowers the budget used and is exported per user; a second carve-out of the same
/// user replaces the first, other users and resources add up apart. Catches a carve-out that is
/// exported but not taken from the budget, or counted twice when it is set again.
#[test]
fn carve_reduces_the_effective_budget_and_is_exported() {
    let m = Manager::builder().budget(Descriptors, 100, "test").build();
    m.carve(Descriptors, "s3", 30);
    assert_eq!(m.row(Descriptors).budget, 70);
    let over = m.try_reserve(&Charge::of(Descriptors, 71)).unwrap_err();
    assert_eq!(over.budget, 70);
    drop(m.try_reserve(&Charge::of(Descriptors, 70)).unwrap());
    m.carve(Descriptors, "front", 10);
    m.carve(Descriptors, "s3", 20);
    m.carve(Memory, "s3", 5);
    let row = m.row(Descriptors);
    assert_eq!((row.budget, row.carved), (70, 30));
    assert_eq!(
        m.snapshot().carves,
        vec![
            (Descriptors, "front", 10),
            (Descriptors, "s3", 20),
            (Memory, "s3", 5)
        ]
    );
    let text = m.render();
    assert!(text.contains(
        "tierstore_resource_carved{resource=\"descriptors\",user=\"front\"} 10\n\
         tierstore_resource_carved{resource=\"descriptors\",user=\"s3\"} 20\n\
         tierstore_resource_carved{resource=\"memory\",user=\"s3\"} 5\n"
    ));
    m.carve(Descriptors, "s3", 200);
    assert_eq!(m.row(Descriptors).budget, 0);
}

/// An external gauge is called at each export and not before, its `(held, in_use)` added to the
/// account's, several gauges of one resource summed, and the peak kept. Catches a gauge read once
/// at `watch` (a stale value) or one that replaces the account's own numbers.
#[test]
fn watch_source_is_read_at_render() {
    let m = Manager::unlimited();
    let numbers = Arc::new((AtomicU64::new(5), AtomicU64::new(3), AtomicU64::new(0)));
    let gauge = Arc::clone(&numbers);
    m.watch(
        S3Connections,
        Arc::new(move || {
            gauge.2.fetch_add(1, Ordering::Relaxed);
            (
                gauge.0.load(Ordering::Relaxed),
                gauge.1.load(Ordering::Relaxed),
            )
        }),
    );
    assert_eq!(numbers.2.load(Ordering::Relaxed), 0);
    let text = m.render();
    assert_eq!(numbers.2.load(Ordering::Relaxed), 1);
    for line in [
        "tierstore_resource_held{resource=\"s3_connections\"} 5\n",
        "tierstore_resource_in_use{resource=\"s3_connections\"} 3\n",
        "tierstore_resource_unused{resource=\"s3_connections\"} 2\n",
        "tierstore_resource_in_use_peak{resource=\"s3_connections\"} 3\n",
    ] {
        assert!(text.contains(line), "{line} in {text}");
    }
    m.watch(S3Connections, Arc::new(|| (2, 2)));
    let _own = m.try_reserve(&Charge::of(S3Connections, 1)).unwrap();
    numbers.0.store(7, Ordering::Relaxed);
    numbers.1.store(7, Ordering::Relaxed);
    let row = m.row(S3Connections);
    assert_eq!((row.held, row.in_use, row.in_use_peak), (10, 10, 10));
    numbers.0.store(1, Ordering::Relaxed);
    numbers.1.store(0, Ordering::Relaxed);
    let row = m.row(S3Connections);
    assert_eq!((row.held, row.in_use, row.in_use_peak), (4, 3, 10));
    assert_eq!(numbers.2.load(Ordering::Relaxed), 3);
}
