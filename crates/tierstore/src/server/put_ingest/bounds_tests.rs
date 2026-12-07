//! The bound of what the put ingest holds: the queue of files waiting for a put. The test drives
//! the queue past the bound and asserts the count held, by the structure and by the gauge, and
//! that no file is removed.

use super::bounds::Bounds;
use super::ledger::{FileId, Ledger};
use super::testing::{Bench, commit, put_dir, sha};
use super::{Ended, MOST_PUTS, PutIngest, Run};
use crate::server::treefs::PutDir;

/// The directory `cas/b/<build>/<job_name>`.
fn dir(build: &str, job_name: &str) -> PutDir {
    put_dir(&format!("cas/b/{build}/{job_name}"))
}

/// Asserts that, with every put slot taken, the queue holds at most its bound of files, that the
/// files past it are counted on the gauge and left on disk (none removed), and that a file
/// already queued is not counted again.
#[tokio::test]
async fn the_queue_holds_at_most_its_bound_while_every_put_is_running() {
    let bench = Bench::new("ingest-bound-queue");
    let bounds = Bounds { queued: 4 };
    let ingest =
        PutIngest::new(bench.cache.clone(), bench.root.clone(), &bench.prefixes).within(bounds);
    let mut run = Run::new(&ingest, Ledger::default());
    for _ in 0..MOST_PUTS {
        let _ = run.puts.spawn(std::future::pending::<Ended>());
    }
    let job = bench.job("b1", "n1");
    let ids: Vec<FileId> = (0..10)
        .map(|n| {
            let name = format!("pack{n}");
            commit(&job, &name, b"bytes", sha(b"bytes"));
            (dir("b1", "n1"), name)
        })
        .collect();
    for id in &ids {
        run.consider(id.clone());
        assert!(run.queue.len() <= 4);
    }
    // The same file again is queued once.
    run.consider(ids[0].clone());
    let gauges = bench.cache.ingest_gauges();
    assert_eq!(run.queue.len(), 4);
    assert_eq!(gauges.queue(), (4, 6));
    assert!(
        ids.iter().all(|(_, name)| job.join(name).exists()),
        "no file is removed"
    );
    // The metrics text names the same sizes.
    let text = bench.cache.metrics();
    assert!(text.contains("\ntierstore_put_ingest_queued 4\n"), "{text}");
    assert!(
        text.contains("\ntierstore_put_ingest_queue_full_total 6\n"),
        "{text}"
    );
}
