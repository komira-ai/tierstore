//! What a holder that bounds its users itself reports: the waits and refusals it noted, counted
//! with no lock, and the usage families a page renders beside its own budget family.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;

use crate::Resource::{Descriptors, FetchBufferBytes, FrontConnections, Memory, S3Connections};
use crate::{Charge, Manager, Snapshot};

/// Asserts that a noted wait and a noted refusal are counted in the resource's row and in no
/// other, and that neither takes the manager's lock. Catches a note that is dropped, counted in
/// the wrong family, or that locks (which would block a semaphore's waiter under the lock).
#[test]
fn noted_waits_and_refusals_are_counted_and_take_no_lock() {
    let m = Manager::unlimited();
    m.watch(S3Connections, Arc::new(|| (0, 0)));
    let before = m.inner_locks();
    m.note_wait(S3Connections);
    m.note_wait(S3Connections);
    m.note_refusal(S3Connections);
    assert_eq!(m.inner_locks(), before, "a note takes no lock");
    let row = m.row(S3Connections);
    assert_eq!((row.waits, row.refusals), (2, 1));
    let other = m.row(FrontConnections);
    assert_eq!((other.waits, other.refusals), (0, 0));
}

/// Asserts that the usage families are exactly the text of `render` less the budget family and
/// the carve-outs, for a snapshot with a carve-out and two rows. Catches a usage text that
/// repeats the budget family (two `# TYPE` lines of one family on one page) or drops a family.
#[test]
fn render_usage_is_render_without_the_budget_and_the_carve_outs() {
    let m = Manager::builder()
        .budget(Descriptors, 100, "rlimit")
        .build();
    m.carve(Descriptors, "s3", 30);
    let _held = m.try_reserve(&Charge::of(Descriptors, 3)).unwrap();
    m.watch(S3Connections, Arc::new(|| (5, 4)));
    m.note_wait(S3Connections);
    let snapshot = m.snapshot();
    let whole = snapshot.render();
    let usage = snapshot.render_usage();
    let (budget, rest) = whole.split_at(whole.find("# HELP tierstore_resource_held").unwrap());
    let carved = rest.find("# HELP tierstore_resource_carved").unwrap();
    assert!(
        budget.starts_with("# HELP tierstore_resource_budget"),
        "{whole}"
    );
    assert_eq!(usage, rest[..carved]);
    for line in [
        "tierstore_resource_held{resource=\"s3_connections\"} 5\n",
        "tierstore_resource_in_use{resource=\"s3_connections\"} 4\n",
        "tierstore_resource_unused{resource=\"s3_connections\"} 1\n",
        "tierstore_resource_waits_total{resource=\"s3_connections\"} 1\n",
        "tierstore_resource_refusals_total{resource=\"s3_connections\"} 0\n",
        "tierstore_resource_held{resource=\"descriptors\"} 3\n",
    ] {
        assert!(usage.contains(line), "{line}\n{usage}");
    }
    assert!(!usage.contains("tierstore_resource_budget"), "{usage}");
    assert!(!usage.contains("tierstore_resource_carved"), "{usage}");
    let empty = Snapshot {
        rows: Vec::new(),
        carves: Vec::new(),
    };
    assert_eq!(empty.render_usage(), "");
}

/// Asserts that the test hook holds the manager's lock while its closure runs, on another thread
/// too, and lets it go after: the lock is seen held from this thread while the other runs inside
/// the hook, and free once it has returned. Catches a hook that runs the closure unlocked, which
/// would make another crate's lock-free test prove nothing.
#[test]
fn hold_lock_while_holds_the_lock_on_another_thread() {
    let m = Manager::unlimited();
    let (inside, entered) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let holder = {
        let m = m.clone();
        std::thread::spawn(move || {
            m.hold_lock_while(|| {
                inside.send(()).unwrap();
                released.recv().unwrap();
                7
            })
        })
    };
    entered.recv().unwrap();
    assert!(m.inner_held(), "the lock is held while the closure runs");
    release.send(()).unwrap();
    assert_eq!(holder.join().unwrap(), 7);
    assert!(!m.inner_held(), "and let go after");
}

/// Asserts that a peak a holder records is the resource's `in_use_peak` while it is above what is
/// in use, that what is in use raises the peak past it, that the peak is kept when the holder's
/// own goes down (a holder made again), that two holders' peaks give their highest and not their
/// sum, and that a peak counts in no other resource. Catches a recorded peak that is ignored (the
/// peak of a gate between two scrapes lost), summed like a source, or kept from falling only by
/// the holder.
#[test]
fn a_recorded_peak_raises_in_use_peak_and_is_kept() {
    let (now, peak) = (Arc::new(AtomicU64::new(2)), Arc::new(AtomicU64::new(9)));
    let m = Manager::unlimited();
    let read = Arc::clone(&now);
    m.watch(
        FetchBufferBytes,
        Arc::new(move || {
            let n = read.load(Ordering::SeqCst);
            (n, n)
        }),
    );
    let recorded = Arc::clone(&peak);
    m.watch_peak(
        FetchBufferBytes,
        Arc::new(move || recorded.load(Ordering::SeqCst)),
    );
    m.watch_peak(FetchBufferBytes, Arc::new(|| 4));
    let row = m.row(FetchBufferBytes);
    assert_eq!((row.held, row.in_use, row.in_use_peak), (2, 2, 9));
    now.store(12, Ordering::SeqCst);
    assert_eq!(m.row(FetchBufferBytes).in_use_peak, 12);
    now.store(1, Ordering::SeqCst);
    peak.store(0, Ordering::SeqCst);
    assert_eq!(m.row(FetchBufferBytes).in_use_peak, 12);
    let only = Manager::unlimited();
    only.watch_peak(Memory, Arc::new(|| 7));
    let snapshot = only.snapshot();
    let rows: Vec<_> = snapshot
        .rows
        .iter()
        .map(|r| (r.resource, r.held, r.in_use_peak))
        .collect();
    assert_eq!(rows, [(Memory, 0, 7)]);
}
