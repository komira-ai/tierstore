//! The turns of the pack opens: a mount whose tree has few packs is not held behind the whole
//! pack list of a mount that asked first, the waits are timed on the server's clock, and an open
//! whose call never ran or panicked is answered as such. Each test orders its steps by the
//! server's counts and the store's gates, never by time.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use tierstore_fetch_api::clock::{Clock, ManualClock};
use tierstore_fetch_api::ids::HolderId;
use tierstore_fetch_api::wire::{Message, RefusalCode};
use tierstore_mount_server::{Call, Lane, Ran, Waited};

use crate::common::{Conn, Fixture, MountProc, pack_id, until};

/// The clock of a fixture's server: a [`ManualClock`] a test moves, which counts its reads, so
/// that a test knows the server has read it (a handshake reads it before it waits for the holder
/// lock) before the test moves it.
#[derive(Default)]
pub struct CountedClock {
    clock: ManualClock,
    reads: AtomicUsize,
}

impl CountedClock {
    /// Moves the clock `ms` on.
    pub fn advance(&self, ms: u64) {
        self.clock.advance(ms);
    }

    /// The reads of the clock so far.
    pub fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl Clock for CountedClock {
    fn now_ms(&self) -> u64 {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.clock.now_ms()
    }
}

/// A lane that drops every call it is given without running it, as a runtime that stops drops
/// the calls it has not run.
struct DroppingLane;

impl Lane for DroppingLane {
    fn limit(&self) -> NonZeroUsize {
        NonZeroUsize::MIN
    }

    fn run(&self, call: Call) -> Ran {
        drop(call);
        Box::pin(async { Ok(()) })
    }
}

/// Gates the next attach of `fx`'s store: the receiver that hears it began, and the sender that
/// lets it go on.
fn gate_attach(fx: &Fixture) -> (Receiver<()>, Sender<()>) {
    let (began_tx, began_rx) = channel();
    let (proceed_tx, proceed_rx) = channel();
    *fx.store.attach_gate.lock().unwrap() = Some((began_tx, proceed_rx));
    (began_rx, proceed_tx)
}

/// Waits, off the runtime's workers, until `began` hears its gated call began.
async fn began(began: Receiver<()>) {
    tokio::task::spawn_blocking(move || began.recv().unwrap())
        .await
        .unwrap();
}

/// A mount of `holder` handshaken on a connection of its own to `fx`'s server.
async fn mount(fx: &Fixture, holder: u64) -> (MountProc, Conn) {
    let mount = MountProc::new(holder, 4096);
    let mut conn = fx.connect();
    assert_eq!(conn.handshake(&mount).await, Message::HandshakeOk);
    (mount, conn)
}

/// Sends the `open-pack` of pack `i` at `offset`, then waits until `waiting` opens wait for their
/// turn.
async fn open_waiting(
    fx: &Fixture,
    (mount, conn): &mut (MountProc, Conn),
    i: usize,
    offset: u64,
    waiting: u64,
) {
    conn.send(mount.open(i, offset), &[]).await;
    fx.server.wait_for(|s| s.opens_waiting == waiting).await;
}

/// Whether every reply `conn` gets to its next `n` requests is `PackOpened`.
async fn all_opened(conn: &Conn, n: usize) -> bool {
    let mut opened = true;
    for _ in 0..n {
        let (frame, _) = conn.recv().await;
        opened &= matches!(frame.message, Message::PackOpened { .. });
    }
    opened
}

#[tokio::test]
async fn a_mount_of_one_pack_waits_behind_one_open_of_each_other_mount_not_a_whole_pack_list() {
    // One open at once. Mount 1 asks for its three packs first (the first held at its attach, so
    // the other two wait), then mounts 2 and 3 for one pack each. Mounts 2 and 3 each wait
    // behind one more open of mount 1, not behind both of its opens that wait.
    let fx = Fixture::opening(1);
    let mut first = mount(&fx, 1).await;
    let mut second = mount(&fx, 2).await;
    let mut third = mount(&fx, 3).await;
    let (attaching, proceed) = gate_attach(&fx);
    first.1.send(first.0.open(0, 0), &[]).await;
    began(attaching).await;
    open_waiting(&fx, &mut first, 1, 8, 1).await;
    open_waiting(&fx, &mut first, 2, 16, 2).await;
    open_waiting(&fx, &mut second, 0, 0, 3).await;
    open_waiting(&fx, &mut third, 0, 0, 4).await;
    proceed.send(()).unwrap();
    assert!(all_opened(&first.1, 3).await);
    assert!(all_opened(&second.1, 1).await);
    assert!(all_opened(&third.1, 1).await);
    let holders: Vec<u64> = fx
        .store
        .attached
        .lock()
        .unwrap()
        .iter()
        .map(|(holder, _)| holder.0)
        .collect();
    assert_eq!(
        holders,
        [1, 1, 2, 3, 1],
        "each mount in turn, one open at a time"
    );
    assert_eq!(fx.server.stats().opens_waiting, 0);
}

#[tokio::test]
async fn the_wait_of_an_open_for_its_turn_is_timed_on_the_servers_clock() {
    let fx = Fixture::opening(1);
    let mut first = mount(&fx, 1).await;
    let mut second = mount(&fx, 2).await;
    let (attaching, proceed) = gate_attach(&fx);
    first.1.send(first.0.open(0, 0), &[]).await;
    began(attaching).await;
    open_waiting(&fx, &mut second, 0, 0, 1).await;
    fx.clock.advance(7);
    proceed.send(()).unwrap();
    assert!(all_opened(&first.1, 1).await);
    assert!(all_opened(&second.1, 1).await);
    let none = Waited::default();
    assert_eq!(
        fx.server.waited(HolderId(1)),
        Some(none),
        "its open ran at once"
    );
    assert_eq!(
        fx.server.waited(HolderId(2)),
        Some(Waited {
            holders_ms: 0,
            turn_ms: 7
        })
    );
    assert_eq!(fx.server.waited(HolderId(9)), None, "no such holder");
}

#[tokio::test]
async fn a_handshake_that_waits_for_the_end_of_another_holder_is_timed_on_the_servers_clock() {
    let fx = Fixture::new();
    let (ending, mut ending_conn) = mount(&fx, 1).await;
    let (dropping_tx, dropping_rx) = channel();
    let (proceed_tx, proceed_rx) = channel();
    *fx.store.drop_gate.lock().unwrap() = Some((dropping_tx, proceed_rx));
    // The mount that ends opened a pack, so its end drops its holder on it, under the holder
    // lock, held at the gate.
    let (reply, _) = ending_conn.call(ending.open(0, 0), &[]).await;
    assert!(matches!(reply.message, Message::PackOpened { .. }));
    let release = Message::Release {
        holder: ending.holder,
    };
    ending_conn.send(release, &[]).await;
    began(dropping_rx).await;
    let mount = MountProc::new(2, 4096);
    let mut conn = fx.connect();
    let reads = fx.clock.reads();
    conn.send(mount.handshake(), &mount.fds()).await;
    // The handshake has read the clock, and waits for the lock.
    until(|| fx.clock.reads() > reads).await;
    fx.clock.advance(9);
    proceed_tx.send(()).unwrap();
    assert_eq!(ending_conn.recv().await.0.message, Message::Released);
    assert_eq!(conn.recv().await.0.message, Message::HandshakeOk);
    let waited = fx.server.waited(mount.holder).unwrap();
    assert_eq!(
        waited,
        Waited {
            holders_ms: 9,
            turn_ms: 0
        }
    );
}

#[tokio::test]
async fn an_open_whose_call_the_lane_never_ran_is_refused_as_a_failed_entry() {
    let fx = Fixture::on_lane(Arc::new(DroppingLane));
    let (mount, mut conn) = mount(&fx, 1).await;
    let (reply, fds) = conn.call(mount.open(0, 0), &[]).await;
    assert_eq!(
        reply.message,
        Message::Refused {
            code: RefusalCode::EntryFailed
        }
    );
    assert!(fds.is_empty());
    assert!(fx.store.attached.lock().unwrap().is_empty(), "nothing ran");
}

#[tokio::test]
async fn an_open_whose_call_panics_is_never_answered_and_the_connection_goes_on() {
    let fx = Fixture::new();
    let (mount, mut conn) = mount(&fx, 1).await;
    fx.store.panic_attach.store(true, Ordering::SeqCst);
    conn.send(mount.open(0, 0), &[]).await;
    // The next attach, the first open's, panics; the second open's does not.
    until(|| fx.store.attached.lock().unwrap().len() == 1).await;
    let id = conn.send(mount.open(1, 8), &[]).await;
    let (frame, _) = conn.recv().await;
    assert_eq!(
        frame.id, id,
        "the first open got no reply: its task ended with the panic"
    );
    assert!(matches!(frame.message, Message::PackOpened { .. }));
    assert_eq!(
        fx.store.attached.lock().unwrap()[1],
        (mount.holder, pack_id(1))
    );
}
