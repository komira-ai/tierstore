//! The bound of the cells the engine's fills want (`most_wants`, [`tierstore_fetch::MOST_WANTS`]
//! by default): a want of a cell nothing wants yet, other than a demand read's, is declined and
//! counted while the bound is reached, and a demand read's is recorded whatever the count. The
//! publishes are held on a gate of the test's entry store, so the wants stay until the test opens
//! it; nothing waits on time.
//!
//! Catches: wants that grow past the bound; a decline that is not counted; a demand want
//! refused; a cell wanted twice counted twice; a count that does not fall as cells land or that
//! leaves room unused after they did; a declined hint that still asks `LOCATE` for its pack.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::sync::Arc;

use support::gated::{GatedStore, PublishGate};
use support::{MIB, Pack, Rig, generation, hot, location};
use tierstore_fetch::{EngineConfig, MOST_WANTS};
use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::engine::Engine;
use tierstore_fetch_api::fake::MemEntryStore;
use tierstore_fetch_api::ids::{CellRun, Class, ClientId, Rank};

const CLIENT: ClientId = ClientId(1);

/// An engine whose publishes wait on the returned gate, with a bound of `most` wants.
fn gated(most: u64) -> (Rig, Arc<PublishGate>) {
    let mem = Arc::new(MemEntryStore::new());
    let store = Arc::new(GatedStore::new(mem.clone()));
    let gate = store.gate.clone();
    let config = EngineConfig {
        most_wants: most,
        ..EngineConfig::default()
    };
    (Rig::with_store(64, config, store, mem), gate)
}

/// A pack of `cells` cells under `key`, held by hot node 1 of `rig`.
fn pack_on(rig: &Rig, key: &str, cells: u64, seed: u8) -> Pack {
    let size = cells * MIB;
    let pack = Pack::new(key, size, seed);
    rig.upstream
        .add(&pack, location(generation(1), size, vec![hot(1, size)]));
    pack
}

fn ask(rig: &Rig, pack: &Pack, first: u32, count: u32, class: Class) {
    rig.engine.ensure(
        &pack.spec,
        &[CellRun { first, count }],
        class,
        CLIENT,
        Rank(0),
    );
}

/// The wants held, the bound, the wants declined and the fills held, now.
fn counts(rig: &Rig) -> (u64, u64, u64, u64) {
    let s = rig.engine.stats();
    (s.wants_held, s.wants_limit, s.wants_declined, s.fills_held)
}

/// The bound is 4,194,304 cells by default, and the stats carry it.
#[tokio::test]
async fn the_default_bound_is_4_194_304_cells() {
    assert_eq!(MOST_WANTS, 4_194_304);
    assert_eq!(EngineConfig::default().most_wants, MOST_WANTS);
    let rig = Rig::default_rig();
    assert_eq!(counts(&rig), (0, MOST_WANTS, 0, 0));
}

/// With a bound of 4 and the publishes held, a `Prepare` of 8 cells holds 4 wants and counts 4
/// declined. A demand read of cells 4 and 5 is recorded past the bound (6 held, none more
/// declined), and a `Prepare` of cells 6 and 7 is declined while the count is above the bound.
/// Once the publishes return the count falls to 0, a `Prepare` of cells 6 and 7 is taken again
/// (room freed and taken again), and every cell of the pack ends present.
#[tokio::test]
async fn a_prepare_past_the_bound_is_declined_and_a_read_is_not() {
    let (rig, gate) = gated(4);
    let pack = pack_on(&rig, "wants/eight", 8, 1);

    ask(&rig, &pack, 0, 8, Class::Prepare);
    assert_eq!(counts(&rig), (4, 4, 4, 1));

    ask(&rig, &pack, 4, 2, Class::Demand);
    assert_eq!(counts(&rig), (6, 4, 4, 1));

    ask(&rig, &pack, 6, 2, Class::Prepare);
    assert_eq!(counts(&rig), (6, 4, 6, 1));

    gate.open();
    let stats = rig
        .until(|s| s.cells_published == 6 && s.wants_held == 0)
        .await;
    assert_eq!(stats.wants_declined, 6);

    ask(&rig, &pack, 6, 2, Class::Prepare);
    assert_eq!(counts(&rig).0, 2);
    let stats = rig
        .until(|s| s.cells_published == 8 && s.wants_held == 0)
        .await;
    assert_eq!(stats.wants_declined, 6);
    assert!(rig.cells(&pack).iter().all(|c| *c == CellState::Present));
}

/// At the bound exactly (4 wants of a bound of 4) nothing is declined; the fifth cell is, once.
/// A cell wanted already is not counted again, whether a `Prepare` asks it again or a demand read
/// raises it, and neither is declined.
#[tokio::test]
async fn the_bound_is_reached_without_a_decline_and_one_past_it_is_declined() {
    let (rig, gate) = gated(4);
    let pack = pack_on(&rig, "wants/boundary", 8, 2);

    ask(&rig, &pack, 0, 4, Class::Prepare);
    assert_eq!(counts(&rig), (4, 4, 0, 1));

    ask(&rig, &pack, 4, 1, Class::Prepare);
    assert_eq!(counts(&rig), (4, 4, 1, 1));

    ask(&rig, &pack, 0, 4, Class::Prepare);
    assert_eq!(counts(&rig), (4, 4, 1, 1));

    ask(&rig, &pack, 0, 1, Class::Demand);
    assert_eq!(counts(&rig), (4, 4, 1, 1));

    gate.open();
    rig.until(|s| s.cells_published == 4 && s.wants_held == 0)
        .await;
}

/// A `Prepare` of a pack the bound declined whole leaves no fill and asks no `LOCATE` for the
/// pack: its cells are read when first opened, and a read of them is served.
#[tokio::test]
async fn a_pack_declined_whole_asks_no_locate_and_is_read_when_wanted() {
    let (rig, gate) = gated(2);
    let held = pack_on(&rig, "wants/held", 2, 3);
    let declined = pack_on(&rig, "wants/declined", 2, 4);

    ask(&rig, &held, 0, 2, Class::Prepare);
    ask(&rig, &declined, 0, 2, Class::Prepare);
    assert_eq!(counts(&rig), (2, 2, 2, 1));
    assert!(!rig.upstream.locates().contains(&declined.key()));

    gate.open();
    rig.until(|s| s.cells_published == 2 && s.wants_held == 0)
        .await;
    ask(&rig, &declined, 0, 2, Class::Demand);
    let stats = rig
        .until(|s| s.cells_published == 4 && s.wants_held == 0)
        .await;
    assert_eq!(stats.wants_declined, 2);
    assert_eq!(
        rig.entry_bytes(&declined, 0, 2 * MIB),
        declined.bytes.to_vec()
    );
}
