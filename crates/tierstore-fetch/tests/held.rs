//! A fill holds its pack's entry (`docs/design/resource-budgets.md`, 5a.3, "A fill with no
//! hold"): from the open of the entry until the engine forgets the fill, the entry has a holder of
//! the fill's own, so a removal (the evictor's `remove_unheld`) is refused under a fill that no
//! session holds, and the hold ends with the fill, leaving every other holder's.
//!
//! Catches: a fill that takes no hold, so the entry of a pack being filled is removed whole under
//! its parts; a hold the fill never gives back, so the entry can never be let go of; a fill that
//! ends the holds of other holders with its own; a lost fill that lets go of its entry before the
//! engine forgets it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod support;

use std::sync::Arc;

use support::{MIB, Pack, Rig, Script, generation, hot, location};
use tierstore_fetch::TimerKind;
use tierstore_fetch_api::engine::{Engine, WaitOutcome};
use tierstore_fetch_api::entry::{Entry, EntrySpec, EntryStore};
use tierstore_fetch_api::ids::{CellRun, Class, ClientId, HolderId, Rank};
use tierstore_fetch_api::upstream::DeviceRef;
use tierstore_format::ids::NodeId;
use tokio::sync::Semaphore;

const CLIENT: ClientId = ClientId(7);

/// A rig whose upstream holds `pack` on one hot replica, every GET held at `gate`.
fn gated(pack: &Pack, gate: &Arc<Semaphore>) -> Rig {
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
        CLIENT,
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
    let rig = gated(&pack, &gate);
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
    let outcome = rig.engine.wait(&pack.spec, pack.all(), CLIENT).await;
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
    let rig = gated(&pack, &gate);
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
    let outcome = rig.engine.wait(&pack.spec, pack.all(), CLIENT).await;
    assert_eq!(outcome, WaitOutcome::Ready);
    rig.until(|s| s.fills_held == 0).await;
    assert_eq!(entry.holders(), 1);
    assert!(!rig.store.remove(&pack.spec.id).unwrap());
    assert!(entry.release(HolderId(5)));
    assert_eq!(entry.holders(), 0);
}

/// A lost fill holds its entry for as long as the engine remembers it (`lost_ttl`), and lets go
/// of it when the TTL forgets the fill.
#[tokio::test]
async fn a_lost_fill_holds_its_entry_until_the_ttl_forgets_it() {
    // No copy anywhere: the upstream's LOCATE is a definitive miss.
    let pack = Pack::new("held/lost", 2 * MIB, 7);
    let rig = Rig::default_rig();
    let outcome = rig.engine.wait(&pack.spec, pack.all(), CLIENT).await;
    assert_eq!(outcome, WaitOutcome::Lost);
    rig.until(|s| s.armed(TimerKind::LostTtl) == 1).await;
    let entry = rig
        .store
        .get(&pack.spec.id)
        .expect("the fill opened the entry");
    assert_eq!(entry.holders(), 1);
    assert!(!rig.store.remove(&pack.spec.id).unwrap());

    rig.clock.advance(60_000);
    rig.until(|s| s.fills_held == 0).await;
    assert_eq!(entry.holders(), 0);
    assert!(rig.store.remove(&pack.spec.id).unwrap());
}
