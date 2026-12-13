//! What a lookup that attaches a tree tells the cache (its metrics) and says on stderr, on the
//! rig's clock, which only the test moves: an attach that read its tree, a digest the upstream has
//! no tree of, and a tree whose record is not one.

use std::sync::Arc;
use std::time::Duration;

use super::super::{Errno, Looked};
use crate::server::treefs::ino;
use crate::server::treefs::testing::{Built, Logged, Rig, Upstream, logged, sample, sha};
use crate::server::treefs::testing_records::{self, put};
use crate::{TreeDigest, tree_record_key};

/// The value of the series `name` (with its labels) in the metrics of the node's cache, as
/// rendered: what the core reported reaches them at once, on the thread that reports it.
fn series(rig: &Rig, name: &str) -> String {
    let text = rig.node.metrics();
    let prefix = format!("{name} ");
    let found = text.lines().find_map(|line| line.strip_prefix(&prefix));
    found
        .unwrap_or_else(|| panic!("no series {name} in {text}"))
        .to_owned()
}

/// The attaches the node counted, that ended `ok`, `absent` and `failed`.
fn attaches(rig: &Rig) -> [u64; 3] {
    ["ok", "absent", "failed"].map(|outcome| {
        let name = format!("tierstore_fs_tree_attach_seconds_count{{outcome=\"{outcome}\"}}");
        series(rig, &name).parse().unwrap()
    })
}

/// The lines a lookup said of its attaches.
fn said(log: &Logged) -> Vec<String> {
    let text = log.text();
    let ours = |line: &&str| line.starts_with("tierstore fs: lookup of ");
    text.lines().filter(ours).map(str::to_owned).collect()
}

/// Lets every fill of a manifest go on when dropped: a test whose fill never comes ends with the
/// lookup answered, not waiting at the gate.
struct Opens(Arc<Upstream>);

impl Drop for Opens {
    fn drop(&mut self) {
        self.0.permit_manifests(1 << 20);
    }
}

/// Asserts that a lookup of a tree whose root the upstream holds as a manifest, which waits for
/// the fill of that manifest, reports the attach `ok` with the time it took on the rig's clock
/// (65 ms, which the test moves while the fill waits), and says so on stderr.
#[test]
fn a_lookup_reports_the_attach_and_the_time_it_waited() {
    let rig = Rig::new("tfs-imp-levels", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    rig.upstream.gate_manifests();
    let driver = {
        let upstream = Arc::clone(&rig.upstream);
        let clock = Arc::clone(&rig.clock);
        std::thread::spawn(move || {
            let opens = Opens(upstream);
            opens.0.wait_for_manifest_fills(1);
            clock.advance(Duration::from_millis(65));
            opens.0.permit_manifests(1);
        })
    };
    let log = Logged::default();
    let found = {
        let _logging = logged(&log, tracing::Level::INFO);
        rig.core.lookup(ino::TREES, &root).unwrap()
    };
    driver.join().unwrap();
    assert!(matches!(found, Looked::Found(_)), "{found:?}");
    assert_eq!(attaches(&rig), [1, 0, 0]);
    assert_eq!(
        series(&rig, "tierstore_fs_tree_attach_seconds_sum{outcome=\"ok\"}"),
        "0.065"
    );
    let line = format!("tierstore fs: lookup of {root}: ok in 65 ms");
    assert_eq!(said(&log), [line]);
}

/// Asserts that a lookup of a tree of folder records reports the attach `ok` in 0 ms (the rig's
/// clock did not move), and asks the upstream for no manifest.
#[test]
fn a_lookup_of_a_tree_of_folder_records_reports_the_attach() {
    let rig = Rig::reading("tfs-imp-records", Built::default());
    let tree = testing_records::sample(&rig);
    let log = Logged::default();
    let found = {
        let _logging = logged(&log, tracing::Level::INFO);
        rig.core.lookup(ino::TREES, &tree.root.to_string())
    };
    assert!(matches!(found, Ok(Looked::Found(_))), "{found:?}");
    assert_eq!(attaches(&rig), [1, 0, 0]);
    assert_eq!(
        series(&rig, "tierstore_fs_tree_attach_seconds_sum{outcome=\"ok\"}"),
        "0"
    );
    assert_eq!(
        said(&log),
        [format!("tierstore fs: lookup of {}: ok in 0 ms", tree.root)]
    );
    assert!(rig.upstream.asked("fill").is_empty());
}

/// Asserts that a digest the upstream has no tree of is `ENOENT` and reported `absent`, and that
/// a tree whose record does not hash to its digest is `EIO` and reported `failed`: no tree is
/// attached by either.
#[test]
fn an_absent_and_a_malformed_tree_are_reported_by_their_outcome() {
    let rig = Rig::reading("tfs-imp-refused", Built::default());
    let absent = sha(b"a tree nobody wrote");
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::INFO);
    assert_eq!(rig.core.lookup(ino::TREES, &absent), Err(Errno::NoEnt));
    assert_eq!(attaches(&rig), [0, 1, 0]);

    let malformed = TreeDigest::of(b"the record that was meant");
    put(&rig, &tree_record_key(&malformed), b"TSTR not this record");
    assert_eq!(
        rig.core.lookup(ino::TREES, &malformed.to_string()),
        Err(Errno::Io)
    );
    assert_eq!(attaches(&rig), [0, 1, 1]);
    assert_eq!(
        said(&log),
        [
            format!("tierstore fs: lookup of {absent}: absent in 0 ms"),
            format!("tierstore fs: lookup of {malformed}: failed in 0 ms"),
        ]
    );
    assert!(rig.core.implicit().is_empty());
}
