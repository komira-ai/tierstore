//! Single flight per pack (4.1), cell claims (4.2), demand sub-ranges (4.5) and a fill's hold of its
//! entry (`docs/design/resource-budgets.md`, 5a.3), driven through
//! the frozen `Engine` on the rig: concurrent readers and ensures of one pack share one fill,
//! one `LOCATE` and one GET per cell; a demand for a few cells of a part that has not started is
//! fetched on its own and the part skips those cells; a demand inside a started part waits for
//! it; parts finish in any order and a read is served as soon as its own cells land.
//!
//! Catches: a second fill (or second `LOCATE`) for a pack that is already being filled; a cell
//! fetched twice, or a GET range overlapping another; a part that re-fetches cells a demand
//! sub-range already claimed; a demand sub-range for a wide demand (or none for a narrow one);
//! an extra GET for a demand inside a part that is already in flight; a read that waits for
//! cells outside its range; GETs that do not carry the class, client and rank of the want; bytes
//! fetched that differ from bytes published when nothing fails; a fill that takes no hold of its
//! entry, so the entry of a pack being filled is removed whole under its parts; a hold the fill
//! never gives back, or that ends other holders' holds with its own; a lost fill that keeps its
//! entry held though nothing more is fetched into it, or that lets go of it while a part of its
//! earlier life may still publish into it; a wait answered while an op that settled its cells,
//! or that fetches nothing more (no copy left, or the fill lost by the `LOCATE` it asked again),
//! has not ended, which leaves the fill's hold on the entry after the answer.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::collections::BTreeSet;
use std::sync::Arc;

use support::gated::GatedStore;
use support::{MIB, Pack, Rig, Script, SendStep, cold, drive, generation, hot, location};
use tierstore_fetch::plan::{PlanInput, plan};
use tierstore_fetch::{EngineConfig, GetKind, TimerKind};
use tierstore_fetch_api::budget::Budget;
use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::engine::{Engine, WaitOutcome};
use tierstore_fetch_api::entry::{EntrySpec, EntryStore};
use tierstore_fetch_api::fake::MemEntryStore;
use tierstore_fetch_api::ids::{ByteRange, CellRun, Class, ClientId, HolderId, Rank};
use tierstore_fetch_api::upstream::{DeviceRef, Located, UpstreamError};
use tierstore_format::ids::NodeId;
use tokio::sync::Semaphore;

/// A rig whose upstream holds `pack` on one hot replica.
fn rig_for(pack: &Pack, permits: usize, config: EngineConfig) -> Rig {
    let rig = Rig::new(permits, config);
    let size = pack.spec.size;
    rig.upstream
        .add(pack, location(generation(1), size, vec![hot(1, size)]));
    rig
}

fn all_cells(pack: &Pack) -> [CellRun; 1] {
    [CellRun {
        first: 0,
        count: (pack.spec.size / MIB) as u32,
    }]
}

/// The `(offset, len)` of every GET of `pack`, ascending.
fn sorted_ranges(rig: &Rig, pack: &Pack) -> Vec<(u64, u64)> {
    let mut ranges = rig.get_ranges(pack);
    ranges.sort_unstable();
    ranges
}

/// Whether no range of the ascending `ranges` overlaps the next.
fn disjoint(ranges: &[(u64, u64)]) -> bool {
    ranges.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0)
}

fn lens(ranges: &[(u64, u64)]) -> u64 {
    ranges.iter().map(|r| r.1).sum()
}

/// Which cells of `pack` are present.
fn present(rig: &Rig, pack: &Pack) -> Vec<bool> {
    rig.cells(pack)
        .iter()
        .map(|c| *c == CellState::Present)
        .collect()
}

/// A `present` vector with exactly the cells `first..end` set.
fn only(cells: usize, first: usize, end: usize) -> Vec<bool> {
    (0..cells).map(|c| (first..end).contains(&c)).collect()
}

/// Concurrent waits and an ensure on one pack: one fill, one `LOCATE`, every cell fetched once.
#[tokio::test]
async fn concurrent_readers_and_an_ensure_on_one_pack_start_one_fill_and_fetch_every_cell_once() {
    let pack = Pack::new("many-readers", 12 * MIB, 3);
    let rig = rig_for(&pack, 64, EngineConfig::default());
    rig.engine.ensure(
        &pack.spec,
        &all_cells(&pack),
        Class::Prepare,
        ClientId(1),
        Rank(0),
    );
    // Reader spans in MiB: disjoint ones, an overlapping one and the whole pack.
    let spans = [
        (0, 2),
        (2, 2),
        (4, 2),
        (6, 2),
        (8, 2),
        (10, 2),
        (3, 4),
        (0, 12),
    ];
    let outcomes = futures::future::join_all(spans.iter().map(|(at, len)| {
        rig.engine
            .wait(&pack.spec, pack.range(at * MIB, len * MIB), ClientId(2))
    }))
    .await;
    assert_eq!(outcomes, vec![WaitOutcome::Ready; spans.len()]);
    // A wait is ready once its cells are present; the op counts them just after (`until`).
    let stats = rig.until(|s| s.cells_published >= 12).await;
    assert_eq!(stats.fills, 1);
    assert_eq!(stats.locates, 1);
    assert_eq!(rig.upstream.locates().len(), 1);
    let ranges = sorted_ranges(&rig, &pack);
    assert!(disjoint(&ranges), "GET ranges overlap: {ranges:?}");
    assert_eq!(lens(&ranges), 12 * MIB);
    assert_eq!(rig.entry_bytes(&pack, 0, 12 * MIB), pack.bytes.to_vec());
    assert_eq!(stats.cells_published, 12);
    assert_eq!(stats.bytes_fetched, 12 * MIB);
    assert_eq!(stats.bytes_published, 12 * MIB);
}

/// Readers alone fetch the union of their cells once and leave the other cells absent.
#[tokio::test]
async fn readers_on_overlapping_spans_fetch_the_union_of_their_cells_once() {
    let pack = Pack::new("union", 16 * MIB, 4);
    let rig = rig_for(&pack, 64, EngineConfig::default());
    // Reader `i` reads cells `i..i + 4`: together cells 0..11.
    let outcomes = futures::future::join_all((0..8u64).map(|i| {
        rig.engine
            .wait(&pack.spec, pack.range(i * MIB, 4 * MIB), ClientId(i))
    }))
    .await;
    assert_eq!(outcomes, vec![WaitOutcome::Ready; 8]);
    // A wait is ready once its cells are present; the op counts them just after (`until`).
    let stats = rig.until(|s| s.cells_published >= 11).await;
    assert_eq!(stats.fills, 1);
    assert_eq!(stats.locates, 1);
    let ranges = sorted_ranges(&rig, &pack);
    assert!(disjoint(&ranges), "GET ranges overlap: {ranges:?}");
    assert_eq!(lens(&ranges), 11 * MIB);
    assert_eq!(
        rig.entry_bytes(&pack, 0, 11 * MIB),
        pack.bytes[..(11 * MIB) as usize].to_vec()
    );
    assert_eq!(present(&rig, &pack), only(16, 0, 11));
    assert_eq!(stats.bytes_fetched, 11 * MIB);
    assert_eq!(stats.bytes_published, 11 * MIB);
}

/// `ensure` returns at once, and repeating it (also for a subset, or at another class) never
/// starts a second fill.
#[tokio::test]
async fn ensure_is_idempotent_and_returns_before_any_get() {
    let pack = Pack::new("idempotent", 16 * MIB, 5);
    let rig = rig_for(&pack, 64, EngineConfig::default());
    let whole = all_cells(&pack);
    rig.engine
        .ensure(&pack.spec, &whole, Class::Prepare, ClientId(1), Rank(0));
    assert_eq!(rig.engine.stats().fills, 1);
    assert!(rig.upstream.gets().is_empty());
    rig.engine
        .ensure(&pack.spec, &whole, Class::Prepare, ClientId(1), Rank(0));
    rig.engine.ensure(
        &pack.spec,
        &[CellRun { first: 4, count: 4 }],
        Class::Background,
        ClientId(2),
        Rank(7),
    );
    assert_eq!(rig.engine.stats().fills, 1);
    let outcome = rig.engine.wait(&pack.spec, pack.all(), ClientId(1)).await;
    assert_eq!(outcome, WaitOutcome::Ready);
    let stats = rig.engine.stats();
    assert_eq!(stats.fills, 1);
    assert_eq!(stats.locates, 1);
    let ranges = sorted_ranges(&rig, &pack);
    assert!(disjoint(&ranges), "GET ranges overlap: {ranges:?}");
    assert_eq!(lens(&ranges), 16 * MIB);
    assert_eq!(stats.bytes_fetched, 16 * MIB);
}

/// A wait after an ensure joins that fill: it is served by it and the rest of the ensure goes on.
#[tokio::test]
async fn a_wait_after_an_ensure_attaches_to_the_same_fill() {
    let pack = Pack::new("attach", 16 * MIB, 6);
    let rig = rig_for(&pack, 64, EngineConfig::default());
    rig.engine.ensure(
        &pack.spec,
        &all_cells(&pack),
        Class::Prepare,
        ClientId(1),
        Rank(0),
    );
    let outcome = rig
        .engine
        .wait(&pack.spec, pack.range(9 * MIB, 2 * MIB), ClientId(2))
        .await;
    assert_eq!(outcome, WaitOutcome::Ready);
    assert_eq!(rig.engine.stats().fills, 1);
    rig.until(|s| s.bytes_published == 16 * MIB).await;
    let stats = rig.engine.stats();
    assert_eq!(stats.fills, 1);
    assert_eq!(stats.locates, 1);
    assert_eq!(rig.entry_bytes(&pack, 0, 16 * MIB), pack.bytes.to_vec());
    assert_eq!(stats.bytes_fetched, 16 * MIB);
}

/// A demand for the first cell of a part that has not started: a one-cell demand GET, and the
/// part then fetches only the cells after it (GETs <= parts + sub-ranges).
#[tokio::test]
async fn a_demand_for_one_cell_of_a_part_not_started_is_fetched_alone_and_the_part_skips_it() {
    let pack = Pack::new("sub-edge", 16 * MIB, 7);
    let config = EngineConfig {
        acquire_slots: 1,
        ..EngineConfig::default()
    };
    let rig = rig_for(&pack, 2, config);
    // The plan of a 16 MiB pack first touched at cell 0 for 16 cells: cells 0..4 and 4..16.
    rig.engine.ensure(
        &pack.spec,
        &all_cells(&pack),
        Class::Prepare,
        ClientId(7),
        Rank(3),
    );
    let outcome = rig
        .engine
        .wait(&pack.spec, pack.range(4 * MIB, MIB), ClientId(9))
        .await;
    assert_eq!(outcome, WaitOutcome::Ready);
    rig.until(|s| s.bytes_published == 16 * MIB).await;
    let stats = rig.engine.stats();
    assert_eq!(stats.gets(GetKind::DemandSub), 1);
    assert_eq!(stats.gets(GetKind::GridPart), 2);
    assert_eq!(stats.total_gets(), 3);
    assert_eq!(
        sorted_ranges(&rig, &pack),
        vec![(0, 4 * MIB), (4 * MIB, MIB), (5 * MIB, 11 * MIB)]
    );
    let sub = rig
        .upstream
        .gets()
        .into_iter()
        .find(|g| g.range.offset == 4 * MIB)
        .unwrap();
    assert_eq!((sub.class, sub.client), (Class::Demand, ClientId(9)));
    assert_eq!(stats.bytes_fetched, 16 * MIB);
    assert_eq!(stats.bytes_published, 16 * MIB);
    assert_eq!(rig.entry_bytes(&pack, 0, 16 * MIB), pack.bytes.to_vec());
}

/// A demand for a cell in the middle of a part not started: the part later fetches the runs of
/// cells before and after it.
#[tokio::test]
async fn a_demand_for_a_middle_cell_splits_the_part_into_the_runs_around_it() {
    let pack = Pack::new("sub-middle", 16 * MIB, 8);
    let config = EngineConfig {
        acquire_slots: 1,
        ..EngineConfig::default()
    };
    let rig = rig_for(&pack, 2, config);
    rig.engine.ensure(
        &pack.spec,
        &all_cells(&pack),
        Class::Prepare,
        ClientId(7),
        Rank(3),
    );
    let outcome = rig
        .engine
        .wait(&pack.spec, pack.range(10 * MIB, MIB), ClientId(9))
        .await;
    assert_eq!(outcome, WaitOutcome::Ready);
    rig.until(|s| s.bytes_published == 16 * MIB).await;
    let stats = rig.engine.stats();
    assert_eq!(stats.gets(GetKind::DemandSub), 1);
    assert_eq!(stats.gets(GetKind::GridPart), 3);
    assert_eq!(
        sorted_ranges(&rig, &pack),
        vec![
            (0, 4 * MIB),
            (4 * MIB, 6 * MIB),
            (10 * MIB, MIB),
            (11 * MIB, 5 * MIB)
        ]
    );
    assert_eq!(stats.bytes_fetched, 16 * MIB);
    assert_eq!(stats.bytes_published, 16 * MIB);
    assert_eq!(rig.entry_bytes(&pack, 0, 16 * MIB), pack.bytes.to_vec());
}

/// A demand of exactly `sub_range_max_cells` cells is still a sub-range of exactly those cells.
#[tokio::test]
async fn a_demand_of_sub_range_max_cells_cells_is_a_sub_range_of_exactly_those_cells() {
    let pack = Pack::new("sub-max", 16 * MIB, 9);
    let rig = rig_for(&pack, 64, EngineConfig::default());
    assert_eq!(EngineConfig::default().sub_range_max_cells, 4);
    rig.engine.ensure(
        &pack.spec,
        &all_cells(&pack),
        Class::Prepare,
        ClientId(7),
        Rank(0),
    );
    let outcome = rig
        .engine
        .wait(&pack.spec, pack.range(6 * MIB, 4 * MIB), ClientId(9))
        .await;
    assert_eq!(outcome, WaitOutcome::Ready);
    rig.until(|s| s.bytes_published == 16 * MIB).await;
    let stats = rig.engine.stats();
    assert_eq!(stats.gets(GetKind::DemandSub), 1);
    let sub = rig
        .upstream
        .gets()
        .into_iter()
        .find(|g| g.range.offset == 6 * MIB)
        .unwrap();
    assert_eq!((sub.range.len, sub.class), (4 * MIB, Class::Demand));
    assert_eq!(stats.bytes_fetched, 16 * MIB);
}

/// A demand wider than `sub_range_max_cells` promotes the whole part to demand class.
#[tokio::test]
async fn a_demand_wider_than_sub_range_max_cells_promotes_the_part_to_demand_class() {
    let pack = Pack::new("promote", 16 * MIB, 10);
    let rig = rig_for(&pack, 64, EngineConfig::default());
    rig.engine.ensure(
        &pack.spec,
        &all_cells(&pack),
        Class::Prepare,
        ClientId(7),
        Rank(0),
    );
    // Five cells inside the part of cells 4..16.
    let outcome = rig
        .engine
        .wait(&pack.spec, pack.range(6 * MIB, 5 * MIB), ClientId(9))
        .await;
    assert_eq!(outcome, WaitOutcome::Ready);
    rig.until(|s| s.bytes_published == 16 * MIB).await;
    let stats = rig.engine.stats();
    assert_eq!(stats.gets(GetKind::DemandSub), 0);
    assert_eq!(stats.gets(GetKind::GridPart), 2);
    let gets = rig.upstream.gets();
    let class_of = |offset: u64| {
        gets.iter()
            .find(|g| g.range.offset == offset)
            .map(|g| (g.range.len, g.class))
            .unwrap()
    };
    assert_eq!(class_of(0), (4 * MIB, Class::Prepare));
    assert_eq!(class_of(4 * MIB), (12 * MIB, Class::Demand));
}

/// A demand for a cell of a part already in flight adds no GET and is served when that cell
/// lands, not when the next part does.
#[tokio::test]
async fn a_demand_inside_a_started_part_issues_no_get_and_is_served_when_the_cell_lands() {
    let pack = Pack::new("started", 16 * MIB, 11);
    let config = EngineConfig {
        acquire_slots: 1,
        ..EngineConfig::default()
    };
    let rig = rig_for(&pack, 1, config);
    let gates = [Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0))];
    for gate in &gates {
        rig.upstream
            .script(DeviceRef::Hot(NodeId(1)), Script::Gated(gate.clone()));
    }
    rig.engine.ensure(
        &pack.spec,
        &all_cells(&pack),
        Class::Prepare,
        ClientId(7),
        Rank(0),
    );
    // With one permit the part of cells 0..4 is the only GET, held at its gate.
    rig.until(|s| s.total_gets() >= 1).await;
    let (outcome, ()) = tokio::join!(
        rig.engine
            .wait(&pack.spec, pack.range(2 * MIB, MIB), ClientId(9)),
        async { gates[0].add_permits(1) }
    );
    assert_eq!(outcome, WaitOutcome::Ready);
    // The second part is still held: no cell after the first part is present.
    let cells = present(&rig, &pack);
    assert!(cells[2]);
    assert!(cells[4..].iter().all(|c| !c));
    gates[1].add_permits(1);
    rig.until(|s| s.bytes_published == 16 * MIB).await;
    let stats = rig.engine.stats();
    assert_eq!(stats.gets(GetKind::DemandSub), 0);
    assert_eq!(stats.gets(GetKind::GridPart), 2);
    assert_eq!(stats.total_gets(), 2);
    assert_eq!(stats.bytes_fetched, 16 * MIB);
    assert_eq!(rig.entry_bytes(&pack, 0, 16 * MIB), pack.bytes.to_vec());
}

/// Every GET carries the class, client and rank of the want that caused it.
#[tokio::test]
async fn gets_carry_the_class_client_and_rank_of_the_want() {
    let rig = Rig::default_rig();
    let mut published_before = 0;
    for (class, client, rank) in [
        (Class::Prepare, 7, 3),
        (Class::Background, 5, 9),
        (Class::Demand, 2, 1),
    ] {
        let pack = Pack::new(&format!("headers-{client}"), 8 * MIB, client as u8);
        rig.upstream.add(
            &pack,
            location(generation(1), 8 * MIB, vec![hot(1, 8 * MIB)]),
        );
        rig.engine.ensure(
            &pack.spec,
            &all_cells(&pack),
            class,
            ClientId(client),
            Rank(rank),
        );
        rig.until(|s| s.bytes_published == published_before + 8 * MIB)
            .await;
        published_before += 8 * MIB;
        let seen: Vec<_> = rig
            .upstream
            .gets()
            .iter()
            .filter(|g| g.key == pack.key())
            .map(|g| (g.class, g.client, g.rank))
            .collect();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen,
            vec![(class, ClientId(client), Rank(rank)); 2],
            "{class:?}"
        );
    }
}

/// With every part held at a gate and released from the last to the first, each read is served
/// once its own part lands and the parts before it are still absent.
#[tokio::test]
async fn parts_released_in_reverse_order_serve_each_read_when_its_own_part_lands() {
    let pack = Pack::new("reverse", 16 * MIB, 12);
    let config = EngineConfig {
        small_pack_max: 0,
        ..EngineConfig::default()
    };
    let rig = rig_for(&pack, 64, config.clone());
    rig.budget.set_part_size(4 * MIB);
    let pieces = plan(
        &config,
        PlanInput {
            pack_size: pack.spec.size,
            part_size: 4 * MIB,
            first_touch: 0,
            first_touch_cells: 16,
        },
        &BTreeSet::new(),
    );
    assert!(pieces.len() >= 3);
    let gates: Vec<Arc<Semaphore>> = pieces.iter().map(|_| Arc::new(Semaphore::new(0))).collect();
    for gate in &gates {
        rig.upstream
            .script(DeviceRef::Hot(NodeId(1)), Script::Gated(gate.clone()));
    }
    rig.engine.ensure(
        &pack.spec,
        &all_cells(&pack),
        Class::Prepare,
        ClientId(1),
        Rank(0),
    );
    let parts = pieces.len();
    rig.until(|s| s.total_gets() >= parts as u64).await;
    // The script of a device is consumed in GET order, so GET `i` waits at gate `i`.
    let mut by_offset: Vec<(u64, u64, usize)> = rig
        .upstream
        .gets()
        .iter()
        .enumerate()
        .map(|(i, g)| (g.range.offset, g.range.len, i))
        .collect();
    by_offset.sort_unstable();
    assert_eq!(by_offset.len(), parts);
    for (offset, len, i) in by_offset.into_iter().rev() {
        gates[i].add_permits(1);
        let outcome = rig
            .engine
            .wait(&pack.spec, pack.range(offset, len), ClientId(1))
            .await;
        assert_eq!(outcome, WaitOutcome::Ready);
        assert_eq!(present(&rig, &pack), only(16, (offset / MIB) as usize, 16));
    }
    assert_eq!(rig.entry_bytes(&pack, 0, 16 * MIB), pack.bytes.to_vec());
    // A wait is ready once its cells are present; the op counts them just after (`until`).
    let stats = rig.until(|s| s.bytes_published >= 16 * MIB).await;
    assert_eq!(stats.bytes_fetched, 16 * MIB);
    assert_eq!(stats.bytes_published, 16 * MIB);
}

/// A read at the end of a large pack is served while every earlier part is still in flight.
#[tokio::test]
async fn a_read_at_the_end_of_a_large_pack_waits_only_for_its_own_cells() {
    let size = 100 * MIB;
    let pack = Pack::new("large-span", size, 13);
    let config = EngineConfig::default();
    let rig = rig_for(&pack, 64, config.clone());
    let pieces = plan(
        &config,
        PlanInput {
            pack_size: size,
            part_size: rig.budget.part_size(size),
            first_touch: 0,
            first_touch_cells: 100,
        },
        &BTreeSet::new(),
    );
    let gates: Vec<Arc<Semaphore>> = pieces.iter().map(|_| Arc::new(Semaphore::new(0))).collect();
    for gate in &gates {
        rig.upstream
            .script(DeviceRef::Hot(NodeId(1)), Script::Gated(gate.clone()));
    }
    rig.engine.ensure(
        &pack.spec,
        &all_cells(&pack),
        Class::Prepare,
        ClientId(1),
        Rank(0),
    );
    let parts = pieces.len() as u64;
    rig.until(|s| s.total_gets() >= parts).await;
    let last = *pieces.last().unwrap();
    let held_at = rig
        .upstream
        .gets()
        .iter()
        .position(|g| g.range.offset == u64::from(last.first) * MIB)
        .unwrap();
    gates[held_at].add_permits(1);
    let outcome = rig
        .engine
        .wait(&pack.spec, pack.range(size - MIB, MIB), ClientId(2))
        .await;
    assert_eq!(outcome, WaitOutcome::Ready);
    let cells = present(&rig, &pack);
    assert!(cells[99]);
    assert!(cells[..last.first as usize].iter().all(|c| !c));
    for gate in &gates {
        gate.add_permits(1);
    }
    rig.until(|s| s.bytes_published == size).await;
    assert_eq!(rig.engine.stats().bytes_fetched, size);
}

// A fill holds its pack's entry (`docs/design/resource-budgets.md`, 5a.3, "A fill with no hold"):
// from the open of the entry until the engine forgets the fill, the entry has a holder of the
// fill's own, so a removal (the evictor's `remove_unheld`) is refused under a fill that no session
// holds, and the hold ends with the fill, leaving every other holder's.

/// The client of the fills of the tests of holds.
const HELD_CLIENT: ClientId = ClientId(7);

/// A rig whose upstream holds `pack` on one hot replica, every GET held at `gate`.
fn gated_rig(pack: &Pack, gate: &Arc<Semaphore>) -> Rig {
    let rig = Rig::default_rig();
    let size = pack.spec.size;
    rig.upstream
        .add(pack, location(generation(1), size, vec![hot(1, size)]));
    rig.upstream
        .script(DeviceRef::Hot(NodeId(1)), Script::Gated(gate.clone()));
    rig
}

/// Every cell of `pack`, ensured at class `prepare`.
fn ensure_all(rig: &Rig, pack: &Pack) {
    let count = u32::try_from(pack.spec.size / MIB).unwrap();
    rig.engine.ensure(
        &pack.spec,
        &[CellRun { first: 0, count }],
        Class::Prepare,
        HELD_CLIENT,
        Rank(0),
    );
}

/// A Prepare's fill of a pack no session holds: while its part is in flight the entry has one
/// holder and its removal is refused; once the fill is forgotten the entry has none, and it can
/// be removed.
#[tokio::test]
async fn a_fill_no_session_holds_keeps_its_entry_until_the_engine_forgets_it() {
    let pack = Pack::new("held/fill", 4 * MIB, 5);
    let gate = Arc::new(Semaphore::new(0));
    let rig = gated_rig(&pack, &gate);
    ensure_all(&rig, &pack);
    rig.until(|s| s.total_gets() >= 1).await;

    let entry = rig
        .store
        .get(&pack.spec.id)
        .expect("the fill opened the entry");
    assert_eq!(entry.holders(), 1);
    assert!(!rig.store.remove(&pack.spec.id).unwrap());
    assert!(rig.store.get(&pack.spec.id).is_some());

    gate.add_permits(64);
    let outcome = rig.engine.wait(&pack.spec, pack.all(), HELD_CLIENT).await;
    assert_eq!(outcome, WaitOutcome::Ready);
    rig.until(|s| s.fills_held == 0).await;
    assert_eq!(entry.holders(), 0);
    assert!(rig.store.remove(&pack.spec.id).unwrap());
}

/// A fill's hold is its own: an entry a session held before the fill keeps that holder when the
/// fill ends, and only the fill's hold goes.
#[tokio::test]
async fn the_end_of_a_fill_keeps_the_holds_of_the_entrys_other_holders() {
    let pack = Pack::new("held/shared", 4 * MIB, 6);
    let gate = Arc::new(Semaphore::new(0));
    let rig = gated_rig(&pack, &gate);
    let spec = EntrySpec {
        pack: pack.spec.id.clone(),
        size: pack.spec.size,
    };
    let entry = rig.store.open(&spec).unwrap();
    entry.hold(HolderId(5));
    ensure_all(&rig, &pack);
    rig.until(|s| s.total_gets() >= 1).await;
    assert_eq!(entry.holders(), 2);

    gate.add_permits(64);
    let outcome = rig.engine.wait(&pack.spec, pack.all(), HELD_CLIENT).await;
    assert_eq!(outcome, WaitOutcome::Ready);
    rig.until(|s| s.fills_held == 0).await;
    assert_eq!(entry.holders(), 1);
    assert!(!rig.store.remove(&pack.spec.id).unwrap());
    assert!(entry.release(HolderId(5)));
    assert_eq!(entry.holders(), 0);
}

/// A lost fill lets go of its entry as it is lost, though the engine remembers the fill until
/// `lost_ttl` forgets it: nothing more is fetched into the entry, so its waiters are told `lost`
/// with the entry held by nobody, and the cache may remove it.
#[tokio::test]
async fn a_lost_fill_lets_go_of_its_entry_as_it_is_lost() {
    // No copy anywhere: the upstream's LOCATE is a definitive miss.
    let pack = Pack::new("held/lost", 2 * MIB, 7);
    let rig = Rig::default_rig();
    let outcome = rig.engine.wait(&pack.spec, pack.all(), HELD_CLIENT).await;
    assert_eq!(outcome, WaitOutcome::Lost);
    let entry = rig
        .store
        .get(&pack.spec.id)
        .expect("the fill opened the entry");
    assert_eq!(entry.holders(), 0);
    rig.until(|s| s.armed(TimerKind::LostTtl) == 1).await;
    assert_eq!(
        rig.engine.stats().fills_held,
        1,
        "the lost fill is remembered"
    );
    assert!(rig.store.remove(&pack.spec.id).unwrap());

    rig.clock.advance(60_000);
    rig.until(|s| s.fills_held == 0).await;
}

/// A fill lost while a part of its earlier life is in flight (a second part's GET answered 404
/// and the `LOCATE` it asked again found nothing) keeps its entry held until that part ends,
/// since the part may still publish into the entry; then it lets go, though the engine remembers
/// the lost fill.
#[tokio::test]
async fn a_fill_lost_with_a_part_in_flight_holds_its_entry_until_the_part_ends() {
    let pack = Pack::new("held/lost-in-flight", 4 * MIB, 8);
    let size = pack.spec.size;
    let rig = Rig::default_rig();
    let two_extents = location(
        generation(1),
        size,
        vec![cold(1, 1, 0, 2 * MIB), cold(2, 2, 2 * MIB, 2 * MIB)],
    );
    rig.upstream.add(&pack, two_extents);
    // The first part's body waits for the gate; the second part waits before it is sent.
    let gate = Arc::new(Semaphore::new(0));
    rig.upstream
        .script(drive(1, 1), Script::Gated(gate.clone()));
    let send = Arc::new(Semaphore::new(0));
    rig.upstream
        .script_sends(drive(2, 2), vec![SendStep::Hold(send.clone())]);
    ensure_all(&rig, &pack);
    rig.upstream.until_holds(1).await;
    rig.until(|s| s.total_gets() >= 2).await;

    // The object is gone: the second part gets 404, and its LOCATE is a definitive miss.
    rig.upstream.remove(&pack.key());
    send.add_permits(1);
    rig.until(|s| s.packs_lost == 1).await;
    let entry = rig
        .store
        .get(&pack.spec.id)
        .expect("the fill opened the entry");
    assert_eq!(entry.holders(), 1, "the first part is still in flight");
    assert!(!rig.store.remove(&pack.spec.id).unwrap());

    gate.add_permits(64);
    rig.until(|_| entry.holders() == 0).await;
    assert_eq!(
        rig.engine.stats().fills_held,
        1,
        "the lost fill is remembered"
    );
    assert!(rig.store.remove(&pack.spec.id).unwrap());
}

// A wait's answer comes after the op that settled its cells has ended (`Engine::wait`): the
// fill's hold of its entry is gone by the time the waiter hears its answer, when nothing else of
// the fill is in progress or wanted. Each waiter below runs as a task of the test's
// single-threaded runtime, which runs woken tasks in the order they were woken: the publish that
// settles the last cell wakes the waiter before its own end wakes the op, so a waiter answered
// on that wake looks at the entry before the op ends.

/// What a waiter of `pack` on `range`, run as its own task, saw as it was answered: its outcome,
/// the holders of the entry, and whether the entry could be removed, all read before it yields.
async fn answered(rig: &Arc<Rig>, pack: &Pack, range: ByteRange) -> (WaitOutcome, u32, bool) {
    let (rig, spec) = (rig.clone(), pack.spec.clone());
    let waiter = tokio::spawn(async move {
        let outcome = rig.engine.wait(&spec, range, HELD_CLIENT).await;
        let entry = rig.store.get(&spec.id).expect("the fill opened the entry");
        let removed = rig.store.remove(&spec.id).unwrap();
        (outcome, entry.holders(), removed)
    });
    waiter.await.unwrap()
}

/// A wait answered `ready` for every cell of a pack nothing else wants finds the entry held by
/// nobody: the fill let go of it before the answer, and the entry can be removed at once.
#[tokio::test]
async fn a_wait_answered_ready_finds_the_entry_unheld_by_a_fill_nothing_else_wants() {
    let pack = Pack::new("held/answered", 2 * MIB, 9);
    let rig = Arc::new(rig_for(&pack, 64, EngineConfig::default()));
    let seen = answered(&rig, &pack, pack.all()).await;
    assert_eq!(seen, (WaitOutcome::Ready, 0, true));
    assert_eq!(rig.engine.stats().fills_held, 0, "the fill is forgotten");
}

/// A wait answered `eio` (the publish of its cell failed) finds the entry unheld too: the failed
/// cell's op ended before the answer.
#[tokio::test]
async fn a_wait_answered_eio_finds_the_entry_unheld_by_a_fill_nothing_else_wants() {
    let mem = Arc::new(MemEntryStore::new());
    let store = Arc::new(GatedStore::new(mem.clone()));
    let gate = store.gate.clone();
    let rig = Arc::new(Rig::with_store(64, EngineConfig::default(), store, mem));
    let pack = Pack::new("held/eio", MIB, 10);
    rig.upstream
        .add(&pack, location(generation(1), MIB, vec![hot(1, MIB)]));
    gate.pass(&pack.key());
    gate.fail(&pack.key(), 0);
    let seen = answered(&rig, &pack, pack.all()).await;
    assert_eq!(seen, (WaitOutcome::Eio { cell: 0 }, 0, true));
}

/// A wait answered while another part of the fill is still fetching is not held back for it: the
/// waiter of the first part's cells hears `ready` with the entry still held by the fill, whose
/// second part may still publish into it; once that part lands the fill lets go.
#[tokio::test]
async fn a_wait_answered_while_another_part_fetches_finds_the_entry_held_by_the_fill() {
    let pack = Pack::new("held/answered-in-flight", 4 * MIB, 11);
    let size = pack.spec.size;
    let rig = Arc::new(Rig::default_rig());
    let two_extents = location(
        generation(1),
        size,
        vec![cold(1, 1, 0, 2 * MIB), cold(2, 2, 2 * MIB, 2 * MIB)],
    );
    rig.upstream.add(&pack, two_extents);
    let gate = Arc::new(Semaphore::new(0));
    rig.upstream
        .script(drive(2, 2), Script::Gated(gate.clone()));
    ensure_all(&rig, &pack);
    let seen = answered(&rig, &pack, pack.range(0, 2 * MIB)).await;
    assert_eq!(seen, (WaitOutcome::Ready, 1, false));

    gate.add_permits(64);
    let seen = answered(&rig, &pack, pack.all()).await;
    assert_eq!(seen, (WaitOutcome::Ready, 0, true));
}

/// The `NotFound` a GET of `pack` from hot node 1 is answered with.
fn gone(pack: &Pack) -> UpstreamError {
    UpstreamError::NotFound {
        key: pack.key(),
        device: hot(1, 0).device,
    }
}

/// A wait answered `eio` because no copy is left (the only one answered 404, and the `LOCATE`
/// that 404 asked again named it still) finds the entry unheld: the op that found no copy owned
/// its cells still, and ended before the answer.
#[tokio::test]
async fn a_wait_answered_eio_for_no_copy_finds_the_entry_unheld() {
    let pack = Pack::new("held/no-copy", 2 * MIB, 12);
    let rig = Arc::new(rig_for(&pack, 64, EngineConfig::default()));
    rig.upstream
        .script(hot(1, 0).device, Script::Fail(gone(&pack)));
    let seen = answered(&rig, &pack, pack.all()).await;
    assert_eq!(seen, (WaitOutcome::Eio { cell: 0 }, 0, true));
    let s = rig.engine.stats();
    assert_eq!((s.locates, s.fills_failed), (2, 1));
}

/// A wait answered `lost` because the `LOCATE` an op asked again after a 404 found nothing finds
/// the entry unheld: that op owned its cells still, fetches nothing more, and ended before the
/// answer.
#[tokio::test]
async fn a_wait_answered_lost_by_the_locate_of_a_404_finds_the_entry_unheld() {
    let pack = Pack::new("held/lost-on-404", 2 * MIB, 13);
    let rig = Arc::new(rig_for(&pack, 64, EngineConfig::default()));
    let found = location(generation(1), pack.spec.size, vec![hot(1, pack.spec.size)]);
    rig.upstream
        .script_locate(&pack.key(), Ok(Located::Found(found)));
    rig.upstream
        .script_locate(&pack.key(), Ok(Located::DefinitiveMiss));
    rig.upstream
        .script(hot(1, 0).device, Script::Fail(gone(&pack)));
    let seen = answered(&rig, &pack, pack.all()).await;
    assert_eq!(seen, (WaitOutcome::Lost, 0, true));
    assert_eq!(rig.engine.stats().packs_lost, 1);
}

/// A wait that starts once its cell is present in the entry, while the publish that wrote it has
/// not returned to its op (held at the gate after the write), is not answered until the publish
/// returns and the op ends: then it hears `ready` with the entry unheld. The waiter runs its first
/// look before the gate opens (the test yields to it on the single-threaded runtime).
#[tokio::test]
async fn a_wait_on_a_cell_written_before_its_publish_returned_is_answered_after_the_op() {
    let mem = Arc::new(MemEntryStore::new());
    let store = Arc::new(GatedStore::new(mem.clone()));
    let gate = store.gate.clone();
    let rig = Arc::new(Rig::with_store(64, EngineConfig::default(), store, mem));
    let pack = Pack::new("held/written-first", MIB, 14);
    rig.upstream
        .add(&pack, location(generation(1), MIB, vec![hot(1, MIB)]));
    gate.write_first(&pack.key());
    ensure_all(&rig, &pack);
    gate.until(|_| {
        rig.store.get(&pack.spec.id).is_some() && rig.cells(&pack) == [CellState::Present]
    })
    .await;

    let (waiting, spec, all) = (rig.clone(), pack.spec.clone(), pack.all());
    let waiter = tokio::spawn(async move {
        let outcome = waiting.engine.wait(&spec, all, HELD_CLIENT).await;
        let entry = waiting
            .store
            .get(&spec.id)
            .expect("the fill opened the entry");
        let removed = waiting.store.remove(&spec.id).unwrap();
        (outcome, entry.holders(), removed)
    });
    tokio::task::yield_now().await;
    gate.open();
    assert_eq!(waiter.await.unwrap(), (WaitOutcome::Ready, 0, true));
}
