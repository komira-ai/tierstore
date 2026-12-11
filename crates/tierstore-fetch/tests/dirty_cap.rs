//! The memory bounds of 4.8: the dirty-byte cap a cell waits on before its publish, with the
//! `dirty_bytes` gauge and `writeback_stall_seconds`, and the pool of 1 MiB cell buffers parts
//! are received into. Publishes are held on a gate of the test's entry store, as a slow `pwrite`
//! would hold them; nothing waits on time.
//!
//! The other local wait of a part, the upstream's for a connection of its own pool before the
//! part's request leaves (4.3: local time is excluded), as the upstream says on the part's `Sent`
//! (`Upstream::get_sent`): it is neither a stall nor first-byte time, the pre-first-byte timeout
//! runs from the send, and a request sent again, or waiting again, is timed from its last send.
//! Each step of the upstream is held on a gate the test opens; the clock moves only by hand.
//!
//! Catches: a cell handed to its publish past the cap, or a cap that stops at fewer cells than it
//! holds; a gauge that does not follow the cells in flight or does not come back to zero; a wait
//! that records no stall; a cap that is not `min(256 MiB, 2 x ceiling)`; a failed publish that
//! keeps its share; a hedge's loser counted as dirty; more cell buffers in use than the pool has;
//! a demand cell admitted after prepare cells that waited before it; a cap below one cell that
//! admits nothing; a first-byte time told to the budget that counts the upstream's own wait for a
//! connection (a store device decreased by its client's pool); a pre-first-byte timeout that runs
//! while the request has not left, or that does not run once it has; a timeout judged against the
//! first send of a request sent again.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::sync::Arc;

use support::gated::{GatedStore, PublishGate};
use support::{MIB, Pack, Rig, Script, SendStep, generation, hot, location};
use tierstore_fetch::config::{
    DEFAULT_CEILING_BYTES, DIRTY_CAP_MAX_BYTES, buffer_bytes_for, dirty_cap_for,
};
use tierstore_fetch::{EngineConfig, GetKind, TimerKind};
use tierstore_fetch_api::budget::{Observation, Outcome};
use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::engine::{Engine, WaitOutcome};
use tierstore_fetch_api::fake::MemEntryStore;
use tierstore_fetch_api::ids::{CellRun, Class, ClientId, Rank};
use tierstore_fetch_api::upstream::DeviceRef;
use tierstore_format::ids::NodeId;
use tokio::sync::Semaphore;

const CLIENT: ClientId = ClientId(1);

/// An engine whose publishes wait on the returned gate, with `config`.
fn gated(config: EngineConfig) -> (Rig, Arc<PublishGate>) {
    let mem = Arc::new(MemEntryStore::new());
    let store = Arc::new(GatedStore::new(mem.clone()));
    let gate = store.gate.clone();
    (Rig::with_store(64, config, store, mem), gate)
}

/// The default configuration with a dirty-byte cap of `bytes`.
fn capped(bytes: u64) -> EngineConfig {
    EngineConfig {
        dirty_cap_bytes: bytes,
        ..EngineConfig::default()
    }
}

/// A pack of `size` bytes under `key`, held by hot node 1 of `rig`.
fn pack_on(rig: &Rig, key: &str, size: u64, seed: u8) -> Pack {
    let pack = Pack::new(key, size, seed);
    rig.upstream
        .add(&pack, location(generation(1), size, vec![hot(1, size)]));
    pack
}

fn all_cells(pack: &Pack) -> [CellRun; 1] {
    [CellRun {
        first: 0,
        count: u32::try_from(pack.spec.size.div_ceil(MIB)).expect("cells fit"),
    }]
}

fn prepare(rig: &Rig, pack: &Pack) {
    rig.engine.ensure(
        &pack.spec,
        &all_cells(pack),
        Class::Prepare,
        CLIENT,
        Rank(0),
    );
}

fn present(rig: &Rig, pack: &Pack) -> usize {
    rig.cells(pack)
        .iter()
        .filter(|c| **c == CellState::Present)
        .count()
}

/// With a dirty cap of 4 cells and publishes held, exactly 4 of 8 verified cells are handed to
/// their publish and the gauge reads 4 MiB; the other 4 are not handed over. Once the publishes
/// return, all 8 are present, the gauge is back at 0 and each wait was a stall sample.
#[tokio::test]
async fn cells_wait_before_publish_when_dirty_bytes_reach_the_cap() {
    let (rig, gate) = gated(capped(4 * MIB));
    let pack = pack_on(&rig, "dirty/eight", 8 * MIB, 3);
    prepare(&rig, &pack);
    gate.until(|p| p.in_flight == 4).await;
    let stats = rig.until(|s| s.dirty_waiting >= 1).await;
    let held = gate.publishes();
    assert_eq!(
        (held.started.len(), held.in_flight, held.returned),
        (4, 4, 0)
    );
    assert_eq!(stats.dirty_bytes, 4 * MIB);
    assert_eq!(rig.dirty_gauge(), (4 * MIB) as f64);
    assert_eq!(stats.cells_published, 0);
    assert_eq!(present(&rig, &pack), 0);

    gate.open();
    let stats = rig
        .until(|s| s.cells_published == 8 && s.dirty_bytes == 0)
        .await;
    assert_eq!(rig.entry_bytes(&pack, 0, 8 * MIB), pack.bytes.to_vec());
    assert_eq!(present(&rig, &pack), 8);
    assert_eq!(rig.dirty_gauge(), 0.0);
    assert_eq!(gate.publishes().started.len(), 8);
    assert_eq!(stats.dirty_bytes_peak, 4 * MIB);
    assert_eq!(stats.dirty_bytes_admitted, 8 * MIB);
    assert!(stats.dirty_stalls >= 1);
    assert_eq!(rig.writeback_stalls(), stats.dirty_stalls);
}

/// The cap is `min(256 MiB, 2 x ceiling)` and the pool `ceiling + 32 MiB`: twice a small
/// ceiling, exactly 256 MiB at a ceiling of 128 MiB, 256 MiB above it (and at a ceiling too large
/// to double); the defaults are those of the 384 MiB ceiling of 4.3's table.
#[test]
fn the_dirty_cap_is_the_smaller_of_256_mib_and_twice_the_ceiling() {
    assert_eq!(dirty_cap_for(MIB), 2 * MIB);
    assert_eq!(dirty_cap_for(16 * MIB), 32 * MIB);
    assert_eq!(dirty_cap_for(127 * MIB), 254 * MIB);
    assert_eq!(dirty_cap_for(128 * MIB), DIRTY_CAP_MAX_BYTES);
    assert_eq!(dirty_cap_for(384 * MIB), DIRTY_CAP_MAX_BYTES);
    assert_eq!(dirty_cap_for(u64::MAX), DIRTY_CAP_MAX_BYTES);
    assert_eq!(DIRTY_CAP_MAX_BYTES, 256 * MIB);
    assert_eq!(buffer_bytes_for(16 * MIB), 48 * MIB);
    assert_eq!(buffer_bytes_for(u64::MAX), u64::MAX);
    let small = EngineConfig::default().with_ceiling(16 * MIB);
    assert_eq!(
        (small.buffer_bytes, small.dirty_cap_bytes),
        (48 * MIB, 32 * MIB)
    );
    let d = EngineConfig::default();
    assert_eq!(DEFAULT_CEILING_BYTES, 384 * MIB);
    assert_eq!((d.buffer_bytes, d.dirty_cap_bytes), (416 * MIB, 256 * MIB));
    assert_eq!(d.clone().with_ceiling(DEFAULT_CEILING_BYTES), d);
}

/// An engine made for a ceiling of 1 MiB has a cap of 2 MiB: of 4 cells with their publishes
/// held, 2 are handed over.
#[tokio::test]
async fn a_small_ceiling_caps_dirty_bytes_at_twice_the_ceiling() {
    let (rig, gate) = gated(EngineConfig::default().with_ceiling(MIB));
    let pack = pack_on(&rig, "dirty/small-ceiling", 4 * MIB, 4);
    prepare(&rig, &pack);
    gate.until(|p| p.in_flight == 2).await;
    let stats = rig.until(|s| s.dirty_waiting >= 1).await;
    assert_eq!(gate.publishes().started.len(), 2);
    assert_eq!(stats.dirty_bytes, 2 * MIB);
    gate.open();
    let stats = rig
        .until(|s| s.cells_published == 4 && s.dirty_bytes == 0)
        .await;
    assert_eq!(stats.dirty_bytes_peak, 2 * MIB);
    assert_eq!(rig.entry_bytes(&pack, 0, 4 * MIB), pack.bytes.to_vec());
}

/// A publish that fails gives its share of the cap back at once: with a cap of 2 cells, cell 0's
/// publish fails and cells 1 and 2 are both handed over while cell 3 waits. The failed cell is
/// left absent and the others are published.
#[tokio::test]
async fn a_failed_publish_releases_its_share_of_the_cap() {
    let (rig, gate) = gated(capped(2 * MIB));
    let pack = pack_on(&rig, "dirty/failed", 4 * MIB, 5);
    gate.fail(&pack.key(), 0);
    prepare(&rig, &pack);
    let stats = rig
        .until(|s| s.dirty_waiting == 1 && s.dirty_bytes_admitted == 3 * MIB)
        .await;
    assert_eq!(stats.total_gets(), 1);
    let held = gate.until(|p| p.in_flight == 2).await;
    assert_eq!(held.returned, 1);
    // The publishes run on threads of the blocking pool: they may start in any order.
    let mut started = held.started;
    started.sort();
    assert_eq!(
        started,
        vec![(pack.key(), 0), (pack.key(), 1), (pack.key(), 2)]
    );
    assert_eq!(stats.dirty_bytes, 2 * MIB);

    gate.open();
    let stats = rig
        .until(|s| s.cells_published == 3 && s.dirty_bytes == 0)
        .await;
    assert_eq!(stats.bytes_wasted, MIB);
    assert_eq!(stats.dirty_bytes_admitted, 4 * MIB);
    assert_eq!(rig.dirty_gauge(), 0.0);
    assert_eq!(
        rig.cells(&pack),
        vec![
            CellState::Absent,
            CellState::Present,
            CellState::Present,
            CellState::Present
        ]
    );
}

fn hot_dev(node: u8) -> DeviceRef {
    DeviceRef::Hot(NodeId(node))
}

/// A hedge's loser never counts as dirty: the hedge delivers cells 0 and 1 and stalls, then the
/// original delivers all three cells. Its copies of cells 0 and 1, whose tokens were already
/// spent, are dropped before the cap; only the three published cells were ever dirty.
#[tokio::test]
async fn a_hedge_losers_bytes_never_count_as_dirty() {
    let rig = Rig::new(8, EngineConfig::default());
    let size = 3 * MIB;
    let pack = Pack::new("dirty/hedge", size, 6);
    rig.upstream.add(
        &pack,
        location(generation(1), size, vec![hot(1, size), hot(2, size)]),
    );
    let original = Arc::new(Semaphore::new(0));
    rig.upstream
        .script(hot_dev(1), Script::Gated(original.clone()));
    rig.upstream
        .script(hot_dev(2), Script::StallAfter(2 * MIB as usize));
    let driver = async {
        rig.until(|s| s.armed(TimerKind::Hedge) == 1 && s.armed(TimerKind::FirstByte) == 1)
            .await;
        rig.clock.advance(30);
        rig.until(|s| s.gets(GetKind::Hedge) == 1 && s.cells_published == 2)
            .await;
        original.add_permits(1);
    };
    let (outcome, ()) = tokio::join!(rig.engine.wait(&pack.spec, pack.all(), CLIENT), driver);
    assert_eq!(outcome, WaitOutcome::Ready);
    let stats = rig
        .until(|s| s.cells_published == 3 && s.dirty_bytes == 0)
        .await;
    assert_eq!(stats.bytes_wasted, 2 * MIB);
    assert_eq!(stats.dirty_bytes_admitted, 3 * MIB);
    assert_eq!(stats.bytes_published, 3 * MIB);
    assert_eq!(rig.entry_bytes(&pack, 0, size), pack.bytes.to_vec());
}

/// Across six packs fetched at once into a pool of 4 cell buffers, with a cap of 2 cells and the
/// publishes held, every buffer is in use and parts wait for one, but never more than 4 are in
/// use; once the publishes return every cell is published and every buffer is back.
#[tokio::test]
async fn in_flight_cell_buffers_never_exceed_the_pool_across_many_parts() {
    let config = EngineConfig {
        buffer_bytes: 4 * MIB,
        dirty_cap_bytes: 2 * MIB,
        ..EngineConfig::default()
    };
    let (rig, gate) = gated(config);
    let packs: Vec<Pack> = (0..6u8)
        .map(|i| pack_on(&rig, &format!("dirty/many-{i}"), 4 * MIB, 10 + i))
        .collect();
    for pack in &packs {
        prepare(&rig, pack);
    }
    let stats = rig
        .until(|s| s.buffers == 4 && s.buffers_waiting >= 1)
        .await;
    assert_eq!(stats.buffers_peak, 4);
    gate.until(|p| p.in_flight == 2).await;

    gate.open();
    let stats = rig
        .until(|s| s.cells_published == 24 && s.buffers == 0 && s.buffers_waiting == 0)
        .await;
    assert_eq!(stats.buffers_peak, 4);
    assert_eq!(stats.dirty_bytes, 0);
    for pack in &packs {
        assert_eq!(rig.entry_bytes(pack, 0, 4 * MIB), pack.bytes.to_vec());
    }
}

/// A demand cell is not starved behind prepare cells that wait on the cap: with a cap of 2 cells
/// held by a prepare pack whose next cell waits, a reader's cell of another pack waits too, and
/// the first share given back goes to the reader's cell, not to the prepare cell queued first.
#[tokio::test]
async fn a_demand_cell_is_not_starved_behind_prepare_cells_that_wait_on_the_cap() {
    let (rig, gate) = gated(capped(2 * MIB));
    let background = pack_on(&rig, "dirty/prepare", 4 * MIB, 7);
    let read = pack_on(&rig, "dirty/demand", MIB, 8);
    prepare(&rig, &background);
    gate.until(|p| p.in_flight == 2).await;
    rig.until(|s| s.dirty_waiting == 1).await;
    let driver = async {
        rig.until(|s| s.dirty_waiting == 2).await;
        gate.release(1);
        let p = gate.until(|p| p.started.len() == 3).await;
        assert_eq!(p.started[2], (read.key(), 0));
        gate.open();
    };
    let (outcome, ()) = tokio::join!(rig.engine.wait(&read.spec, read.all(), CLIENT), driver);
    assert_eq!(outcome, WaitOutcome::Ready);
    let stats = rig
        .until(|s| s.cells_published == 5 && s.dirty_bytes == 0)
        .await;
    assert_eq!(stats.dirty_waiting, 0);
    assert_eq!(
        rig.entry_bytes(&background, 0, 4 * MIB),
        background.bytes.to_vec()
    );
    assert_eq!(rig.entry_bytes(&read, 0, MIB), read.bytes.to_vec());
}

/// A cap below one cell still publishes, one cell at a time: a cell is let in whenever nothing is
/// being published, so the dirty bytes reach one cell and no more.
#[tokio::test]
async fn a_cap_below_one_cell_publishes_one_cell_at_a_time() {
    let (rig, gate) = gated(capped(MIB / 2));
    let pack = pack_on(&rig, "dirty/below-a-cell", 3 * MIB, 9);
    prepare(&rig, &pack);
    gate.until(|p| p.in_flight == 1).await;
    let stats = rig.until(|s| s.dirty_waiting == 1).await;
    assert_eq!(stats.dirty_bytes, MIB);
    assert_eq!(gate.publishes().started.len(), 1);
    gate.open();
    let stats = rig
        .until(|s| s.cells_published == 3 && s.dirty_bytes == 0)
        .await;
    assert_eq!(stats.dirty_bytes_peak, MIB);
    assert_eq!(rig.entry_bytes(&pack, 0, 3 * MIB), pack.bytes.to_vec());
}

/// A wait for a cell buffer is local time, not the drive's. With a pool of one buffer, held by a
/// cell whose publish is held, a part waits 5 s for a buffer after its headers: it is not taken
/// for stalled (its pre-first-byte timeout of 2 s is moved on by the wait), and the first-byte
/// time the controller is told leaves the wait out. A second wait of 3 s, for the buffer of its
/// second cell after its first byte, is left out of the network time the controller is told.
#[tokio::test]
async fn a_wait_for_a_cell_buffer_is_neither_a_stall_nor_a_time_told_to_the_controller() {
    let config = EngineConfig {
        buffer_bytes: MIB,
        ..EngineConfig::default()
    };
    let (rig, gate) = gated(config);
    let holder = pack_on(&rig, "dirty/buffer-holder", MIB, 21);
    let waiter = Pack::new("dirty/buffer-waiter", 2 * MIB, 22);
    rig.upstream.add(
        &waiter,
        location(generation(1), 2 * MIB, vec![hot(2, 2 * MIB)]),
    );
    let body = Arc::new(Semaphore::new(0));
    rig.upstream.script(hot_dev(2), Script::Gated(body.clone()));

    // The holder's one cell takes the only buffer and keeps it while its publish is held.
    prepare(&rig, &holder);
    gate.until(|p| p.in_flight == 1).await;
    rig.until(|s| s.buffers == 1).await;

    // The waiter's part has its headers and waits for a buffer, with no timer armed.
    prepare(&rig, &waiter);
    let s = rig.until(|s| s.buffers_waiting == 1).await;
    assert_eq!(s.armed(TimerKind::FirstByte), 0);
    rig.clock.advance(5_000);
    gate.release(1);
    rig.until(|s| s.armed(TimerKind::FirstByte) == 1 && s.buffers_waiting == 0)
        .await;

    // Its first byte: cell 0 goes to its (held) publish and keeps the buffer, so the buffer of
    // cell 1 is waited for again.
    body.add_permits(1);
    gate.until(|p| p.in_flight == 1 && p.returned == 1).await;
    rig.until(|s| s.buffers_waiting == 1).await;
    rig.clock.advance(3_000);
    gate.open();
    let stats = rig.until(|s| s.cells_published == 3).await;

    assert_eq!((stats.stall_retries, stats.gets(GetKind::Retry)), (0, 0));
    assert_eq!(rig.entry_bytes(&waiter, 0, 2 * MIB), waiter.bytes.to_vec());
    let observations = rig.budget.observations();
    let first_bytes: Vec<Option<u32>> = observations
        .iter()
        .filter_map(|o| match o {
            Observation::Response {
                device,
                first_byte_ms,
                ..
            } if *device == hot_dev(2) => Some(*first_byte_ms),
            _ => None,
        })
        .collect();
    assert_eq!(first_bytes, vec![Some(0)]);
    let network: Vec<u32> = observations
        .iter()
        .filter_map(|o| match o {
            Observation::Network { node, ms_per_mib } if *node == Some(NodeId(2)) => {
                Some(*ms_per_mib)
            }
            _ => None,
        })
        .collect();
    assert_eq!(network, vec![0]);
}

/// The floor of the pre-first-byte timeout (4.6), the timeout of a part with no first-byte
/// baseline yet.
const FIRST_BYTE_FLOOR: u64 = 2_000;

/// The device of `pack_on`: the hot device of node 1.
const DEVICE: DeviceRef = DeviceRef::Hot(NodeId(1));

/// The answers of [`DEVICE`] the budget was told of: each one's outcome and first-byte time.
fn responses(rig: &Rig) -> Vec<(Outcome, Option<u32>)> {
    rig.budget
        .observations()
        .iter()
        .filter_map(|o| match o {
            Observation::Response {
                device,
                first_byte_ms,
                outcome,
                ..
            } if *device == DEVICE => Some((*outcome, *first_byte_ms)),
            _ => None,
        })
        .collect()
}

fn closed_gate() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(0))
}

/// A part whose upstream waits 10 s for a connection of its own (five pre-first-byte timeouts)
/// and is then answered at once: no pre-first-byte timer runs during the wait, the part is not
/// taken for stalled, and the first-byte time the budget is told is 0, not 10 s.
#[tokio::test]
async fn a_wait_for_a_connection_before_the_send_is_neither_a_stall_nor_first_byte_time() {
    let rig = Rig::default_rig();
    let place = closed_gate();
    rig.upstream.script_sends(
        DEVICE,
        vec![
            SendStep::Waiting,
            SendStep::Hold(place.clone()),
            SendStep::Out,
        ],
    );
    let pack = pack_on(&rig, "sent/waits-for-a-connection", MIB, 5);
    prepare(&rig, &pack);
    rig.upstream.until_holds(1).await;
    assert_eq!(rig.engine.stats().armed(TimerKind::FirstByte), 0);

    rig.clock.advance(5 * FIRST_BYTE_FLOOR);
    place.add_permits(1);
    let stats = rig.until(|s| s.cells_published == 1).await;

    assert_eq!((stats.stall_retries, stats.gets(GetKind::Retry)), (0, 0));
    assert_eq!(responses(&rig), vec![(Outcome::Served, Some(0))]);
    assert_eq!(rig.entry_bytes(&pack, 0, MIB), pack.bytes.to_vec());
}

/// The pre-first-byte timeout still runs once the request is out, from its send: a part sent
/// after a 10 s wait, whose answer never comes, has its timer due exactly the timeout after its
/// send (no sleep is due 1 ms before), is stalled then (told to the budget as a failure with no first-byte time), and its
/// retry is served.
#[tokio::test]
async fn the_pre_first_byte_timeout_runs_from_the_send() {
    let rig = Rig::default_rig();
    let place = closed_gate();
    rig.upstream.script_sends(
        DEVICE,
        vec![
            SendStep::Waiting,
            SendStep::Hold(place.clone()),
            SendStep::Out,
        ],
    );
    rig.upstream.script(DEVICE, Script::NoAnswer);
    let pack = pack_on(&rig, "sent/no-answer-after-the-send", MIB, 5);
    prepare(&rig, &pack);
    rig.upstream.until_holds(1).await;
    rig.clock.advance(5 * FIRST_BYTE_FLOOR);
    place.add_permits(1);
    rig.until(|s| s.armed(TimerKind::FirstByte) == 1).await;

    // The timer's deadline is the send plus the timeout: a millisecond before it no sleep is
    // due, and at it one is.
    let sleeping = rig.clock.sleepers();
    rig.clock.advance(FIRST_BYTE_FLOOR - 1);
    assert_eq!(rig.clock.sleepers(), sleeping);
    rig.clock.advance(1);
    assert_eq!(rig.clock.sleepers(), sleeping - 1);
    let stats = rig.until(|s| s.cells_published == 1).await;

    assert_eq!((stats.stall_retries, stats.gets(GetKind::Retry)), (1, 1));
    assert_eq!(
        responses(&rig),
        vec![(Outcome::Transport, None), (Outcome::Served, Some(0))]
    );
    assert_eq!(rig.entry_bytes(&pack, 0, MIB), pack.bytes.to_vec());
}

/// A request sent again (as to the next endpoint after a failed connect) is timed from its last
/// send: sent at 0 and again at 1.5 s, it is not stalled when the timeout of its first send ends
/// at 2 s, and answered at 3 s its first-byte time is 1.5 s.
#[tokio::test]
async fn a_request_sent_again_is_timed_from_its_last_send() {
    let rig = Rig::default_rig();
    let (first, second) = (closed_gate(), closed_gate());
    rig.upstream.script_sends(
        DEVICE,
        vec![
            SendStep::Hold(first.clone()),
            SendStep::Out,
            SendStep::Hold(second.clone()),
        ],
    );
    let pack = pack_on(&rig, "sent/sent-again", MIB, 5);
    prepare(&rig, &pack);
    rig.upstream.until_holds(1).await;
    rig.until(|s| s.armed(TimerKind::FirstByte) == 1).await;
    rig.clock.advance(1_500);
    first.add_permits(1);
    rig.upstream.until_holds(2).await;

    rig.clock.advance(FIRST_BYTE_FLOOR - 1_500);
    rig.clock.advance(1_000);
    second.add_permits(1);
    let stats = rig.until(|s| s.cells_published == 1).await;

    assert_eq!(stats.stall_retries, 0);
    assert_eq!(responses(&rig), vec![(Outcome::Served, Some(1_500))]);
    assert_eq!(rig.entry_bytes(&pack, 0, MIB), pack.bytes.to_vec());
}

/// A request out and then waiting again in this process (its connection failed, and it waits for
/// another) runs no timeout while it waits: its first timer ends with no stall, none is armed
/// during a 10 s wait, and once it is out again and answered at once its first-byte time is 0.
#[tokio::test]
async fn a_request_waiting_again_runs_no_timeout_until_it_is_out_again() {
    let rig = Rig::default_rig();
    let (first, second) = (closed_gate(), closed_gate());
    rig.upstream.script_sends(
        DEVICE,
        vec![
            SendStep::Hold(first.clone()),
            SendStep::Waiting,
            SendStep::Hold(second.clone()),
            SendStep::Out,
        ],
    );
    let pack = pack_on(&rig, "sent/waiting-again", MIB, 5);
    prepare(&rig, &pack);
    rig.upstream.until_holds(1).await;
    rig.until(|s| s.armed(TimerKind::FirstByte) == 1).await;
    first.add_permits(1);
    rig.upstream.until_holds(2).await;

    rig.clock.advance(FIRST_BYTE_FLOOR);
    rig.until(|s| s.armed(TimerKind::FirstByte) == 0).await;
    rig.clock.advance(5 * FIRST_BYTE_FLOOR);
    assert_eq!(rig.engine.stats().armed(TimerKind::FirstByte), 0);
    second.add_permits(1);
    let stats = rig.until(|s| s.cells_published == 1).await;

    assert_eq!((stats.stall_retries, stats.gets(GetKind::Retry)), (0, 0));
    assert_eq!(responses(&rig), vec![(Outcome::Served, Some(0))]);
    assert_eq!(rig.entry_bytes(&pack, 0, MIB), pack.bytes.to_vec());
}
