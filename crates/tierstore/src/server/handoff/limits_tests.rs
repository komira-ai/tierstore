//! The budgets of a hand-over's two processes: the running instance splits them at the taker's
//! `ack` and lets go of its unused entries down to its share, and makes them whole again when the
//! taker is gone before `ready`; the successor splits them before it serves when it follows a
//! predecessor, and makes them whole once that predecessor has exited; a start with no
//! predecessor process (the image a Mac's process executed from) splits nothing. Each end logs
//! each budget it splits or makes whole.

use std::io::{self, Write};
use std::os::unix::net::UnixStream as StdStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tierstore_entry::inproc::{FDS_PER_ENTRY, InProcStore};
use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{PackId, PackKey, PackRoot};
use tierstore_limits::Manager;
use tierstore_limits::Resource::{Descriptors, Memory, S3Connections};
use tokio::net::UnixStream;
use tracing::Level;
use tracing::subscriber::set_default;

use super::super::testing::{ask, connect, listening, scratch, send, socket};
use super::super::written::Predecessor;
use super::super::{Front, Offer, wire};
use super::{End, begin, end, successor};
use crate::server::build_info::stderr_log::LineLog;
use crate::server::local_cache::testing::{Rig, wait_until};
use crate::server::local_cache::{LocalCache, Mode};
use crate::server::lock::Received;

/// A wait that only a hung test reaches.
const WAIT: Duration = Duration::from_secs(3600);

/// The length of a predecessor's drain no test reaches.
const LONG: Duration = Duration::from_secs(3600);

const GIB: u64 = 1 << 30;

/// A manager whose memory budget is 1 GiB, whose descriptors' machine's part is `machine` and own
/// limit `own`, and whose S3 connections are 64.
fn manager(machine: u64, own: u64) -> Manager {
    Manager::builder()
        .budget(Memory, GIB, "test")
        .budget(Descriptors, machine, "test")
        .process_limit(Descriptors, own)
        .budget(S3Connections, 64, "test")
        .build()
}

/// The budgets of the memory and the descriptors of `m`.
fn split(m: &Manager) -> (u64, u64) {
    (m.row(Memory).budget, m.row(Descriptors).budget)
}

/// The pack of `name`.
fn pack(name: &str) -> PackId {
    PackId {
        key: PackKey(name.to_owned()),
        root: PackRoot::Digest([5; 32]),
    }
}

/// A writer whose bytes the test reads back: the log.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// An offer of one NFS socket that takes part in the `ready` step and splits the budgets of
/// `limits`, serving.
fn serving(path: &std::path::Path, limits: &Manager) -> tokio::task::JoinHandle<()> {
    let (nfs, _) = listening();
    let offer = Offer::bind(path, vec![socket(Front::Nfs, &nfs)])
        .unwrap()
        .with_ready_wait(WAIT)
        .with_limits(limits.clone());
    tokio::spawn(offer.serve())
}

/// A taker that asks for the `ready` step, answers `ack`, and reads `done`: the connection.
async fn through_done(path: &std::path::Path) -> UnixStream {
    let taker = connect(path).await;
    let offer = ask(&taker, &["take 1", "ready"]).await;
    assert_eq!(offer.lines[0], "offer");
    let done = ask(&taker, &["ack"]).await;
    assert_eq!(done.lines, ["done"]);
    taker
}

/// The inode of the file at `path`.
fn inode(path: &std::path::Path) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::symlink_metadata(path).unwrap().ino()
}

/// Waits until the file at `path` is another one than the inode `was`: the instance has made its
/// control socket again.
async fn remade(path: &std::path::Path, was: u64) {
    use std::os::unix::fs::MetadataExt as _;
    crate::server::handoff::testing::within("the control socket made again", async {
        while std::fs::symlink_metadata(path).map_or(true, |meta| meta.ino() == was) {
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// A store in `dir` charging `limits`, with 16 entries open: the first held (in use), the rest
/// unused; the store and the held entry.
fn sixteen_entries(
    dir: &std::path::Path,
    limits: &Manager,
) -> (InProcStore, Arc<dyn tierstore_fetch_api::entry::Entry>) {
    let store = InProcStore::new(dir, None)
        .unwrap()
        .with_limits(limits.clone());
    let spec = |n: u32| EntrySpec {
        pack: pack(&format!("p{n:02}")),
        size: 1 << 20,
    };
    let held = store.open(&spec(0)).unwrap();
    for n in 1..16 {
        drop(store.open(&spec(n)).unwrap());
    }
    (store, held)
}

/// Asserts that the running instance splits its budgets at the taker's `ack`: the memory from 1
/// GiB to half of it, the descriptors' machine's part (20 entries' worth, under an own limit of
/// 100 entries') to 10 entries', while the S3 connections keep their 64; that the split sweeps:
/// of 16 open entries (80 percent of the whole budget, so no sweep before), the unused ones go
/// until 8 entries' descriptors are held (80 percent of the split), and the one held in use stays;
/// that the split is kept once the taker says `ready` and the instance ends; and that each split
/// budget is logged with this end and its share. Catches a predecessor that keeps its whole budgets
/// beside its successor (both together would take the machine's whole table of open files, as two
/// processes of a Mac's hand-over did), a split left to the next sweep of the loops, an entry in
/// use let go of, and a split undone when the hand-over completes.
#[tokio::test]
async fn predecessor_halves_memory_and_the_system_cap_at_ack_and_sweeps_unused_down() {
    let (dir, path) = scratch();
    let m = manager(20 * FDS_PER_ENTRY, 100 * FDS_PER_ENTRY);
    let (store, held) = sixteen_entries(dir.path(), &m);
    assert_eq!(m.row(Descriptors).held, 16 * FDS_PER_ENTRY);
    assert_eq!(split(&m), (GIB, 20 * FDS_PER_ENTRY));
    let log = Log::default();
    let _log = set_default(LineLog::new(log.clone(), Level::INFO));
    let serve = serving(&path, &m);
    let taker = through_done(&path).await;
    assert!(m.overlapping());
    assert_eq!(split(&m), (GIB / 2, 10 * FDS_PER_ENTRY));
    assert_eq!(m.row(S3Connections).budget, 64);
    assert_eq!(m.row(Descriptors).held, 8 * FDS_PER_ENTRY);
    let open = store.packs();
    assert_eq!(open.len(), 8);
    assert!(open.contains(&pack("p00")), "the entry in use stays");
    assert!(open.contains(&pack("p15")), "the most recently used stay");
    send(&taker, &["ready"]).await;
    serve.await.unwrap();
    assert!(
        m.overlapping(),
        "the instance keeps its share until it exits"
    );
    assert_eq!(split(&m), (GIB / 2, 10 * FDS_PER_ENTRY));
    let text = log.text();
    assert!(
        text.contains(
            "tierstore: a hand-over began: the budgets of what the machine has once are split \
             end=\"predecessor\" let_go=8"
        ),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "tierstore: the budget of a resource in a hand-over end=\"predecessor\" \
             resource=\"memory\" budget={} unit=\"bytes\" share=500",
            GIB / 2
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "tierstore: the budget of a resource in a hand-over end=\"predecessor\" \
             resource=\"descriptors\" budget={} unit=\"descriptors\" share=500 held={}",
            10 * FDS_PER_ENTRY,
            8 * FDS_PER_ENTRY
        )),
        "{text}"
    );
    drop(held);
}

/// Asserts that a taker gone after `done` and before `ready` leaves the running instance with its
/// whole budgets again (the memory and the descriptors as before the `ack`), logged as made whole,
/// and that the entries the split let go of are not opened again by it; and that the next taker
/// splits them again at its own `ack`. Catches a predecessor left on half its budgets for the rest
/// of its life by a successor that died before it was ready.
#[tokio::test]
async fn predecessor_restores_full_shares_when_the_taker_dies_before_ready() {
    let (dir, path) = scratch();
    let m = manager(20 * FDS_PER_ENTRY, 100 * FDS_PER_ENTRY);
    let (store, held) = sixteen_entries(dir.path(), &m);
    let log = Log::default();
    let _log = set_default(LineLog::new(log.clone(), Level::INFO));
    let serve = serving(&path, &m);
    let was = inode(&path);
    drop(through_done(&path).await);
    remade(&path, was).await;
    assert!(!serve.is_finished());
    assert!(!m.overlapping());
    assert_eq!(split(&m), (GIB, 20 * FDS_PER_ENTRY));
    assert_eq!(store.packs().len(), 8, "what went stays closed");
    let text = log.text();
    assert!(
        text.contains(
            "tierstore: a hand-over ended: the budgets of what the machine has once are whole \
             end=\"predecessor\""
        ),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "tierstore: the budget of a resource in a hand-over end=\"predecessor\" \
             resource=\"memory\" budget={GIB} unit=\"bytes\" share=1000"
        )),
        "{text}"
    );

    let later = through_done(&path).await;
    assert_eq!(split(&m), (GIB / 2, 10 * FDS_PER_ENTRY));
    send(&later, &["ready"]).await;
    serve.await.unwrap();
    drop(held);
}

/// Asserts that a second `begin` of either end leaves the budgets split once and logs nothing
/// more, and that an `end` with the budgets whole, or a second one, changes nothing and logs
/// nothing: the predecessor's undo after a failed hand-over and the successor's end can each come
/// with no split before them. Catches a second begin that halves the budgets again (a quarter of
/// the memory) and an end that logs a split it never undid.
#[tokio::test]
async fn a_second_begin_or_an_end_with_nothing_split_changes_nothing() {
    let m = manager(2000, 1500);
    let log = Log::default();
    let _log = set_default(LineLog::new(log.clone(), Level::INFO));
    end(&m, End::Predecessor);
    assert_eq!(log.text(), "");
    begin(&m, End::Successor).await;
    begin(&m, End::Predecessor).await;
    assert_eq!(split(&m), (GIB / 2, 1000));
    end(&m, End::Successor);
    end(&m, End::Successor);
    assert_eq!(split(&m), (GIB, 1500));
    let text = log.text();
    assert_eq!(text.matches("a hand-over began").count(), 1, "{text}");
    assert_eq!(text.matches("a hand-over ended").count(), 1, "{text}");
    assert!(!text.contains("end=\"predecessor\""), "{text}");
}

/// A connected pair of the conversation's streams: the running instance's end, the successor's.
fn pair() -> (UnixStream, UnixStream) {
    let (a, b) = StdStream::pair().unwrap();
    for end in [&a, &b] {
        end.set_nonblocking(true).unwrap();
    }
    (
        UnixStream::from_std(a).unwrap(),
        UnixStream::from_std(b).unwrap(),
    )
}

/// The old instance's cache, handed at `ready`, and the descriptor its successor received.
fn handed(rig: &Rig) -> (LocalCache, Received) {
    let old = rig.locked();
    let (path, fd) = old.lock_to_hand().unwrap().unwrap();
    let received = Received::of(fd, &path).unwrap();
    old.hand_writes();
    (old, received)
}

/// Asserts that a successor that follows a predecessor has its budgets split once its take of the
/// hand-over returns, before it serves: the memory halved, the descriptors' machine's part (2,000)
/// halved to 1,000 beneath its own limit of 1,500, the S3 connections whole; and that its cache is
/// promised the write role. Catches a successor that starts on its whole budgets beside a
/// predecessor that still holds its own.
#[tokio::test]
async fn successor_starts_with_the_split_when_it_has_a_predecessor() {
    let rig = Rig::new("handoff-limits-split");
    let (old, received) = handed(&rig);
    let new = rig.locked();
    let m = manager(2000, 1500);
    assert_eq!(split(&m), (GIB, 1500));
    let (near, far) = pair();
    successor(m.clone(), Some((Predecessor(far), received)), &new, LONG).await;
    assert!(m.overlapping());
    assert_eq!(split(&m), (GIB / 2, 1000));
    assert_eq!(m.row(S3Connections).budget, 64);
    assert!(new.is_promised());
    drop((near, old));
}

/// Asserts that the successor keeps the split while its predecessor lives (past its `written`,
/// once the write role is the successor's) and makes its budgets whole once the predecessor has
/// exited (its end of the connection closed), logged as made whole by the successor. Catches a
/// successor left on half its memory and descriptors for its whole life, and one that ends the
/// split at `written`, while the predecessor still drains beside it.
#[tokio::test]
async fn successor_restores_full_shares_when_the_predecessor_exits() {
    let rig = Rig::new("handoff-limits-whole");
    let (old, received) = handed(&rig);
    let new = rig.locked();
    let m = manager(2000, 1500);
    let log = Log::default();
    let _log = set_default(LineLog::new(log.clone(), Level::INFO));
    let (near, far) = pair();
    successor(m.clone(), Some((Predecessor(far), received)), &new, LONG).await;
    wire::send(&near, &["written".to_owned()], &[])
        .await
        .unwrap();
    wait_until("the write role", || new.mode() == Mode::ReadWrite).await;
    assert!(m.overlapping(), "the predecessor lives");
    assert_eq!(split(&m), (GIB / 2, 1000));
    drop((near, old));
    wait_until("the end of the overlap", || !m.overlapping()).await;
    assert_eq!(split(&m), (GIB, 1500));
    let text = log.text();
    assert!(
        text.contains(
            "tierstore: a hand-over began: the budgets of what the machine has once are split \
             end=\"successor\""
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "tierstore: a hand-over ended: the budgets of what the machine has once are whole \
             end=\"successor\""
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "tierstore: the budget of a resource in a hand-over end=\"successor\" \
             resource=\"descriptors\" budget=1500 unit=\"descriptors\" share=1000"
        ),
        "{text}"
    );
}

/// Asserts that a start with no predecessor process to follow (on macOS the offer executes the
/// next image in the same process, which takes the lock with no connection: `follow` is none)
/// splits nothing: the budgets stay whole, no overlap is on and the cache is not promised the
/// write role by it. Catches a Mac's process that would halve its budgets at each update with no
/// second process to share the machine with, and keep them halved, since no predecessor ever ends.
#[tokio::test]
async fn macos_exec_hand_over_applies_no_split() {
    let rig = Rig::new("handoff-limits-exec");
    let new = rig.locked();
    let m = manager(2000, 1500);
    successor(m.clone(), None, &new, LONG).await;
    assert!(!m.overlapping());
    assert_eq!(split(&m), (GIB, 1500));
    assert!(!new.is_promised());
}
