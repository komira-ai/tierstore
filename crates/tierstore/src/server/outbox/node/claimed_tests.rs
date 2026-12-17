//! The outbox under claims (slice C1 of `docs/design/write-behind-ownership.md`): no write is
//! taken behind without a live claim on its key's claimable prefix, a trailer that finds the claim
//! gone makes its record void with its body still readable once, and a release counts what has
//! not passed.

use std::io;
use std::num::NonZeroU32;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use tierstore_journal::fake::MemFs;
use tierstore_limits::Manager;

use crate::blocking::{Lane, slots};
use crate::server::local_cache::testing::wait_until;
use crate::server::outbox::claims::{Asked, ClaimError};
use crate::server::outbox::files::{LaneFiles, LaneName};
use crate::server::outbox::format::Level;
use crate::server::outbox::node::{
    Behind, Gate, OpenPrefix, Outbox, Reserve, Slot, Through, Wrote,
};
use crate::server::outbox::node_tests::settings;
use crate::{Backend, Clock, MemoryBackend, Mono, PartBody, TestClock, TokioSleeper};

const MINUTE: u64 = 60_000;

/// An outbox whose keys under `wb/` are claimed a segment below it, by the node of the id
/// generated into its lane files, with its claim objects in `store` and its deadlines on `boot`.
fn claiming(store: &Arc<MemoryBackend>, boot: &Arc<Mono>) -> Outbox {
    claiming_over(Arc::new(MemFs::<LaneName>::default()), store, boot)
}

/// [`claiming`], over the lane files `files`.
fn claiming_over(
    files: Arc<dyn LaneFiles>,
    store: &Arc<MemoryBackend>,
    boot: &Arc<Mono>,
) -> Outbox {
    let mut settings = settings();
    settings.open[0].claim_segments = NonZeroU32::new(1);
    settings.state_prefix = Some("state/".to_owned());
    let upstream: Arc<dyn Backend> = store.clone();
    let opened = Outbox::open(
        files,
        &settings,
        Arc::clone(&upstream),
        Arc::new(TestClock::new()),
        Arc::new(TokioSleeper),
        Manager::unlimited(),
    );
    let boot: Arc<dyn Clock> = boot.clone();
    opened.unwrap().with_claims(upstream, boot)
}

/// A `disk` write under `wb/`, whose keys are claimed a segment below it.
fn behind() -> Behind {
    Behind {
        level: Level::Disk,
        open: OpenPrefix {
            prefix: "wb/".to_owned(),
            order: None,
            claim_segments: NonZeroU32::new(1),
        },
    }
}

fn body(bytes: &'static [u8]) -> PartBody<'static> {
    stream::iter([Ok(Bytes::from_static(bytes))]).boxed()
}

fn slot(outbox: &Outbox, key: &str) -> Slot {
    match outbox.reserve(&behind(), key) {
        Reserve::Behind(slot) => slot,
        _ => panic!("{key} goes behind"),
    }
}

async fn put(outbox: &Outbox, key: &str) {
    let way = behind();
    let wrote = outbox.put_or_void(slot(outbox, key), &way, key, false, None, body(b"x"));
    assert!(matches!(wrote.await.unwrap(), Wrote::Behind(_)), "{key}");
}

/// Asserts that no write is taken behind (answered at `page` or `disk`) under a claimable prefix
/// the node holds no live claim on: before the claim, after its deadline and after its release; a
/// write is taken only while the claim is live, under the generation the node holds. A write that
/// reaches the outbox without the claim (it ended after the front routed the write) goes through,
/// counted `unclaimed`, unless its key has a record not yet passed: that one is refused, since a
/// write through would go around it upstream.
#[tokio::test]
async fn no_page_or_disk_answer_without_a_live_claim() {
    let (store, boot) = (Arc::new(MemoryBackend::new()), Arc::new(Mono::new()));
    let outbox = claiming(&store, &boot);
    let through = |outbox: &Outbox, key: &str| {
        assert!(
            matches!(outbox.reserve(&behind(), key), Reserve::Through),
            "{key} goes through"
        );
    };
    assert_eq!(outbox.gate_for("wb/t1/a"), None);
    through(&outbox, "wb/t1/a");
    assert_eq!(outbox.written_through(Through::Unclaimed), 1);
    let claims = outbox.claims();
    claims.claim("wb/t1/", Asked::At(2), MINUTE).await.unwrap();
    let held = Gate::Held {
        prefix: "wb/t1/".to_owned(),
        generation: 2,
    };
    assert_eq!(outbox.gate_for("wb/t1/a"), Some(held));
    assert_eq!(outbox.gate_for("wb/t2/a"), None, "another claimable prefix");
    assert_eq!(
        outbox.gate_for("other/a"),
        Some(Gate::Free),
        "under no open prefix"
    );
    put(&outbox, "wb/t1/a").await;
    assert_eq!(outbox.unpassed_under("wb/t1/"), 1);
    boot.advance(Duration::from_millis(MINUTE));
    let Reserve::Refused(why) = outbox.reserve(&behind(), "wb/t1/a") else {
        panic!("wb/t1/a, which has a record not yet passed, is refused");
    };
    assert_eq!(
        why,
        "wb/t1/a has a write behind that has not reached the upstream yet, and this node's claim on its prefix ended"
    );
    through(&outbox, "wb/t1/b");
    claims.claim("wb/t1/", Asked::At(2), MINUTE).await.unwrap();
    drop(slot(&outbox, "wb/t1/b"));
    outbox.release("wb/t1/", 2).unwrap();
    through(&outbox, "wb/t1/b");
    assert_eq!(outbox.written_through(Through::Unclaimed), 3);
    assert!(outbox.is_claimable("wb/t1/"));
    assert!(!outbox.is_claimable("wb/t1/a/"));
    assert!(!outbox.is_claimable("other/t1/"));
}

/// Asserts that a key under a prefix with claim segments that has none of its own (too few
/// segments) is never taken behind, whatever the node holds.
#[tokio::test]
async fn a_key_of_a_claimed_prefix_with_too_few_segments_goes_through() {
    let (store, boot) = (Arc::new(MemoryBackend::new()), Arc::new(Mono::new()));
    let outbox = claiming(&store, &boot);
    outbox
        .claims()
        .claim("wb/t1/", Asked::At(1), MINUTE)
        .await
        .unwrap();
    for key in ["wb/a", "wb/t1", "wb//a"] {
        assert_eq!(outbox.gate_for(key), None, "{key}");
    }
}

/// Asserts that a record whose trailer is written after the claim's deadline (its slot was taken
/// while the claim was live) ends void: it is not indexed, not served and not counted unpassed, so
/// no copier finds it, and its body, of its length and SHA-256, reads back from its lane to be
/// written through; a delete whose claim is released before its trailer does the same; and the
/// test-only `put` names a void record as an error.
#[tokio::test]
async fn a_trailer_after_the_deadline_is_void_and_written_through() {
    let (store, boot) = (Arc::new(MemoryBackend::new()), Arc::new(Mono::new()));
    let outbox = claiming(&store, &boot);
    outbox
        .claims()
        .claim("wb/t1/", Asked::At(1), MINUTE)
        .await
        .unwrap();
    let taken = slot(&outbox, "wb/t1/a");
    boot.advance(Duration::from_millis(MINUTE));
    let way = behind();
    let wrote = outbox.put_or_void(taken, &way, "wb/t1/a", false, None, body(b"bytes"));
    let Wrote::Void(void) = wrote.await.unwrap() else {
        panic!("the record is void");
    };
    assert_eq!(void.len(), 5);
    let sha256: [u8; 32] = <sha2::Sha256 as sha2::Digest>::digest(b"bytes").into();
    assert_eq!(void.sha256(), sha256);
    assert!(outbox.lookup("wb/t1/a").is_none());
    assert_eq!(outbox.unpassed(), 0);
    let read: Vec<Bytes> = void.body().try_collect().await.unwrap();
    assert_eq!(read.concat(), b"bytes");

    outbox
        .claims()
        .claim("wb/t1/", Asked::At(1), MINUTE)
        .await
        .unwrap();
    let taken = slot(&outbox, "wb/t1/b");
    outbox.release("wb/t1/", 1).unwrap();
    let wrote = outbox.delete_or_void(taken, &behind(), "wb/t1/b").await;
    assert!(matches!(wrote.unwrap(), Wrote::Void(_)));
    assert!(!outbox.has_record("wb/t1/b"));
    assert!(
        store
            .list("")
            .await
            .unwrap()
            .iter()
            .all(|o| !o.key.starts_with("wb/"))
    );
    let way = behind();
    let void = outbox.put(
        slot_after_claim(&outbox).await,
        &way,
        "wb/t1/c",
        false,
        None,
        body(b"c"),
    );
    assert_eq!(
        void.await.unwrap_err().to_string(),
        crate::Error::Other("the record ended void".to_owned()).to_string()
    );
}

/// A slot of `wb/t1/c` taken under a fresh claim, which is then released.
async fn slot_after_claim(outbox: &Outbox) -> Slot {
    let claims = outbox.claims();
    claims.claim("wb/t1/", Asked::At(1), MINUTE).await.unwrap();
    let taken = slot(outbox, "wb/t1/c");
    outbox.release("wb/t1/", 1).unwrap();
    taken
}

/// Asserts that a release answers the records of this node under the prefix that have not passed
/// (puts and deletes, none of another prefix), and that it is refused at another generation.
#[tokio::test]
async fn release_reports_the_unpassed_count() {
    let (store, boot) = (Arc::new(MemoryBackend::new()), Arc::new(Mono::new()));
    let outbox = claiming(&store, &boot);
    assert_eq!(outbox.release("wb/t1/", 1).unwrap(), 0, "no lanes yet");
    let claims = outbox.claims();
    claims.claim("wb/t1/", Asked::At(1), MINUTE).await.unwrap();
    claims.claim("wb/t2/", Asked::At(1), MINUTE).await.unwrap();
    put(&outbox, "wb/t1/a").await;
    put(&outbox, "wb/t1/a").await;
    put(&outbox, "wb/t2/a").await;
    let way = behind();
    let deleted = outbox.delete_or_void(slot(&outbox, "wb/t1/b"), &way, "wb/t1/b");
    assert!(matches!(deleted.await.unwrap(), Wrote::Behind(_)));
    let refused = outbox.release("wb/t1/", 2).unwrap_err();
    assert!(matches!(refused, ClaimError::NotHeld { .. }), "{refused:?}");
    assert_eq!(outbox.release("wb/t1/", 1).unwrap(), 3);
    assert_eq!(outbox.unpassed_under("wb/t2/"), 1);
    let metrics = outbox.metrics();
    assert_eq!(
        metrics.claims,
        [1, 0, 1],
        "held, lapsed, released with records"
    );
    boot.advance(Duration::from_millis(MINUTE));
    assert_eq!(outbox.metrics().claims, [0, 1, 1]);
}

/// Lane files over memory whose writes, once [`HeldWrites::hold`] is called, wait until
/// [`HeldWrites::release`]: a record's trailer, its one write when its body is small, can be
/// held on its blocking thread while the test acts.
#[derive(Default)]
struct HeldWrites {
    fs: MemFs<LaneName>,
    state: Mutex<(bool, usize)>,
    changed: Condvar,
}

impl HeldWrites {
    fn held(&self) -> std::sync::MutexGuard<'_, (bool, usize)> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// From now on a write waits for [`HeldWrites::release`].
    fn hold(&self) {
        self.held().0 = true;
    }

    /// Lets the writes through.
    fn release(&self) {
        self.held().0 = false;
        self.changed.notify_all();
    }

    /// The writes waiting now.
    fn waiting(&self) -> usize {
        self.held().1
    }
}

impl LaneFiles for HeldWrites {
    fn list(&self) -> io::Result<Vec<LaneName>> {
        self.fs.list()
    }

    fn create(&self, name: LaneName) -> io::Result<()> {
        LaneFiles::create(&self.fs, name)
    }

    fn len(&self, name: LaneName) -> io::Result<u64> {
        LaneFiles::len(&self.fs, name)
    }

    fn read_at(&self, name: LaneName, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        LaneFiles::read_at(&self.fs, name, offset, len)
    }

    fn write_at(&self, name: LaneName, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut held = self.held();
        if held.0 {
            held.1 += 1;
            held = crate::blocking::busy::parked(|| {
                while held.0 {
                    held = self
                        .changed
                        .wait(held)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                held
            });
            held.1 -= 1;
        }
        drop(held);
        LaneFiles::write_at(&self.fs, name, offset, bytes)
    }

    fn sync_data(&self, name: LaneName) -> io::Result<()> {
        LaneFiles::sync_data(&self.fs, name)
    }

    fn sync_dir(&self) -> io::Result<()> {
        LaneFiles::sync_dir(&self.fs)
    }

    fn make_dir(&self) -> io::Result<()> {
        LaneFiles::make_dir(&self.fs)
    }

    fn remove(&self, name: LaneName) -> io::Result<()> {
        LaneFiles::remove(&self.fs, name)
    }

    fn read_floor(&self) -> io::Result<Option<Vec<u8>>> {
        LaneFiles::read_floor(&self.fs)
    }

    fn write_floor(&self, bytes: &[u8]) -> io::Result<()> {
        LaneFiles::write_floor(&self.fs, bytes)
    }

    fn read_node(&self) -> io::Result<Option<Vec<u8>>> {
        LaneFiles::read_node(&self.fs)
    }

    fn write_node(&self, bytes: &[u8]) -> io::Result<()> {
        LaneFiles::write_node(&self.fs, bytes)
    }
}

/// Asserts that a void record's hold on its lane file goes with its answer when the request goes
/// away while its trailer is being written: the trailer, held on its blocking thread, finds the
/// claim lapsed after the request was dropped, and once the write has ended no lane file is held,
/// so the file can still be let go when its records have passed.
#[tokio::test]
async fn a_void_record_whose_request_went_away_holds_no_lane_file() {
    let (store, boot) = (Arc::new(MemoryBackend::new()), Arc::new(Mono::new()));
    let files = Arc::new(HeldWrites::default());
    let outbox = Arc::new(claiming_over(files.clone(), &store, &boot));
    outbox
        .claims()
        .claim("wb/t1/", Asked::At(1), MINUTE)
        .await
        .unwrap();
    // The lanes open with the first write; from then on a small record's one write is its trailer.
    put(&outbox, "wb/t1/z").await;
    let taken = slot(&outbox, "wb/t1/a");
    boot.advance(Duration::from_millis(MINUTE));
    files.hold();
    let request = tokio::spawn({
        let outbox = Arc::clone(&outbox);
        async move {
            let way = behind();
            let wrote = outbox.put_or_void(taken, &way, "wb/t1/a", false, None, body(b"gone"));
            wrote.await.map(drop)
        }
    });
    wait_until("the trailer's write is held", || files.waiting() == 1).await;
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    files.release();
    wait_until("the trailer's write has ended", || {
        slots().running(Lane::Wait) == 0
    })
    .await;
    wait_until("no lane file is held", || outbox.held_files() == 0).await;
    assert_eq!(outbox.unpassed(), 1, "wb/t1/z alone");
    assert!(outbox.lookup("wb/t1/a").is_none());
}
