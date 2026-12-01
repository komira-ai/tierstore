//! The lines of the lookups, opens and reads that fail, said through `Core::say_failed` and
//! `Core::unreadable`: once in ten seconds for a tree, with the count of those not said, and the
//! counts said by the look for idle trees and by a tree that leaves memory. And the report of the
//! requests the look sends (`Core::look_around`, `core/requests.rs`), as the node renders it.

use std::sync::Arc;
use std::time::Duration;

use super::super::Errno;
use super::SAY_EVERY_MS;
use crate::server::local_cache::opens::requests::RequestKind;
use crate::server::local_cache::trees::testing::Bench;
use crate::server::treefs::ino;
use crate::server::treefs::live_testing::Live;
use crate::server::treefs::testing::{
    Logged, Rig, attach_tree, file, logged, open_cached, sample, sha, until,
};

/// How long the core of the first test waits for the write role the cache does not take: short, as
/// the cache never takes it.
const WAIT: Duration = Duration::from_millis(100);

/// The lines said while `run` runs, at warn.
fn said(run: impl FnOnce()) -> Vec<String> {
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    run();
    drop(guard);
    log.text().lines().map(str::to_owned).collect()
}

/// Asserts that a lookup of a placement the node's cache cannot answer (it stays read-only for the
/// whole wait: another process holds the lock of its directory) is `EIO` said whole, that a second
/// within ten seconds is not said, and that the next after them carries the count.
#[tokio::test(flavor = "multi_thread")]
async fn a_placement_lookup_that_fails_is_said_once_in_ten_seconds_with_the_count() {
    let read_only = |bench: &Bench| {
        let _holder = bench.rig.locked();
        bench.rig.locked()
    };
    let live = Live::in_process_with("tfs-said-asked", read_only, WAIT).await;
    let clock = Arc::clone(&live.clock);
    let lines = live
        .on_core(move |core| {
            said(|| {
                for _ in 0..2 {
                    assert_eq!(core.lookup(ino::ROOT, "builds"), Err(Errno::Io));
                }
                clock.advance(Duration::from_millis(SAY_EVERY_MS));
                assert_eq!(core.lookup(ino::ROOT, "builds"), Err(Errno::Io));
            })
        })
        .await;
    let line = "tierstore fs: cannot look up the placement at \"builds\": the cache is read-only: \
                another process holds the lock of its directory";
    assert_eq!(
        lines,
        [
            line.to_owned(),
            format!("{line}; 1 more other failed request since the last line"),
        ]
    );
}

/// The entry of `empty.h`, a file of no bytes, in the sample tree (`testing::sample`), numbered 1.
const EMPTY: u32 = 5;

/// The entry of `bin/cc`, a file with bytes, in the sample tree, numbered 1.
const CC: u32 = 3;

/// Asserts that a lookup taking 3 ms and an open taking 40 ms on the core's clock, each timed as
/// a frontend times it, land in their kind of the histogram the node renders from the report of
/// the look for idle trees: one request of 0.003 s under `kind="lookup"`, one of 0.04 s under
/// `kind="open"`, and none under any other kind.
#[test]
fn a_lookup_and_an_open_each_land_in_their_kind_of_the_request_seconds_histogram() {
    let rig = Rig::new("tfs-said-requests", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let _ = rig.attach(&root);
    let core = &rig.core;
    let arrival = core.request_begins();
    rig.clock.advance(Duration::from_millis(3));
    assert!(core.lookup(ino::of(1, 2), "tool").is_ok());
    core.request_ends(arrival, RequestKind::Lookup);
    let arrival = core.request_begins();
    let timing = core.open_begins();
    rig.clock.advance(Duration::from_millis(40));
    let opened = core.open_from(ino::of(1, EMPTY), false);
    let ok = opened.is_ok();
    if let Ok(fh) = opened {
        core.release(fh);
    }
    assert!(ok, "empty.h opens");
    core.open_ends(timing, ok);
    core.request_ends(arrival, RequestKind::Open);
    core.look_around();
    let lookups = "tierstore_fs_request_seconds_count{kind=\"lookup\"} 1";
    until(|| rig.node.metrics().lines().any(|line| line == lookups));
    let rendered = rig.node.metrics();
    let series: Vec<&str> = rendered
        .lines()
        .filter(|line| {
            line.starts_with("tierstore_fs_request_seconds_")
                && (line.contains("_sum{") || line.contains("_count{"))
        })
        .collect();
    let mut want = Vec::new();
    for kind in [
        "lookup", "getattr", "access", "open", "read", "readdir", "readlink", "other",
    ] {
        let (sum, count) = match kind {
            "lookup" => ("0.003", 1),
            "open" => ("0.04", 1),
            _ => ("0", 0),
        };
        want.push(format!(
            "tierstore_fs_request_seconds_sum{{kind=\"{kind}\"}} {sum}"
        ));
        want.push(format!(
            "tierstore_fs_request_seconds_count{{kind=\"{kind}\"}} {count}"
        ));
    }
    assert_eq!(series, want);
}

/// Asserts the line said at warn for the open of a file of a tree that has no session, whole: said
/// once for the first failure of a tree; nothing for the failures within `SAY_EVERY_MS` of the
/// core's clock after it, a millisecond short of that time included; at that time the next
/// failure is said with the count of those not said (two, then one); and a failure of another tree
/// is said at once.
#[test]
fn a_failed_open_is_said_once_in_ten_seconds_for_each_tree() {
    let rig = Rig::new("tfs-said-open", sample());
    let core = &rig.core;
    let root = rig.upstream.built.lock().unwrap().root.clone();
    assert_eq!(rig.attach(&root), 1);
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    let line = |more: &str| {
        format!(
            "tierstore fs: cannot open /bin/cc in the tree {root} (number 1): the tree has no \
             session of the read path, and the files of a tree are read only through one{more}"
        )
    };
    assert_eq!(open_cached(core, ino::of(1, CC), false), Err(Errno::Io));
    assert_eq!(log.text().lines().collect::<Vec<_>>(), [line("")]);
    assert_eq!(open_cached(core, ino::of(1, CC), false), Err(Errno::Io));
    assert_eq!(open_cached(core, ino::of(1, CC), false), Err(Errno::Io));
    assert_eq!(log.text().lines().count(), 1, "{}", log.text());
    rig.clock.advance(Duration::from_millis(SAY_EVERY_MS));
    assert_eq!(open_cached(core, ino::of(1, CC), false), Err(Errno::Io));
    let two = "; 2 more failed opens since the last line";
    let said: Vec<String> = log.text().lines().map(str::to_owned).collect();
    assert_eq!(said, [line(""), line(two)]);
    rig.clock.advance(Duration::from_millis(SAY_EVERY_MS - 1));
    assert_eq!(open_cached(core, ino::of(1, CC), false), Err(Errno::Io));
    rig.clock.advance(Duration::from_millis(1));
    assert_eq!(open_cached(core, ino::of(1, CC), false), Err(Errno::Io));
    let one = "; 1 more failed open since the last line";
    let said: Vec<String> = log.text().lines().map(str::to_owned).collect();
    assert_eq!(said, [line(""), line(two), line(one)]);
    // Another tree has its own count of lines.
    let other = rig
        .upstream
        .built
        .lock()
        .unwrap()
        .add_tree(vec![("x", file(b"other bytes"))]);
    assert_eq!(attach_tree(core, &other), 2);
    assert_eq!(open_cached(core, ino::of(2, 1), false), Err(Errno::Io));
    drop(guard);
    let text = log.text();
    assert_eq!(text.lines().count(), 4, "{text}");
    assert_eq!(
        text.lines().last().unwrap(),
        format!(
            "tierstore fs: cannot open /x in the tree {other} (number 2): the tree has no \
             session of the read path, and the files of a tree are read only through one"
        )
    );
}

/// The lines said, whole, for a read of `bin/cc` of the sample tree that failed at `offset`.
fn read_line(rig: &Rig, offset: u64, more: &str) -> String {
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let cc = sha(&(0..3000u32).map(|i| (i % 241) as u8).collect::<Vec<u8>>());
    let cc_at = rig.upstream.built.lock().unwrap().offsets[&cc];
    format!(
        "tierstore fs: cannot read /bin/cc in the tree {root} (number 1) at {offset}: the blob \
         {cc} of 3000 bytes from packs/one @ {cc_at}: boom{more}"
    )
}

/// Asserts the line said at warn for a read that failed, whole: the path, the tree, the offset, the
/// blob and where it is read from, and why; that the read is `EIO`; that a second within ten
/// seconds is not said, and the next after them carries the count of those not said.
#[test]
fn a_read_that_fails_is_said_with_the_file_and_the_error() {
    let rig = Rig::new("tfs-said-read", sample());
    let core = &rig.core;
    let root = rig.upstream.built.lock().unwrap().root.clone();
    assert_eq!(rig.attach(&root), 1);
    let cc = ino::of(1, CC);
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    assert_eq!(core.unreadable(cc, 10, "boom"), Errno::Io);
    assert_eq!(core.unreadable(cc, 20, "boom"), Errno::Io);
    rig.clock.advance(Duration::from_millis(SAY_EVERY_MS - 1));
    assert_eq!(core.unreadable(cc, 30, "boom"), Errno::Io);
    rig.clock.advance(Duration::from_millis(1));
    assert_eq!(core.unreadable(cc, 40, "boom"), Errno::Io);
    drop(guard);
    let more = "; 2 more failed reads of open files of this tree since the last line";
    let said: Vec<String> = log.text().lines().map(str::to_owned).collect();
    assert_eq!(said, [read_line(&rig, 10, ""), read_line(&rig, 40, more)]);
}

/// Asserts that the line after one failed read not said carries the count in the singular.
#[test]
fn one_failed_read_not_said_is_counted_in_the_singular() {
    let rig = Rig::new("tfs-said-one-more", sample());
    let core = &rig.core;
    let root = rig.upstream.built.lock().unwrap().root.clone();
    assert_eq!(rig.attach(&root), 1);
    let cc = ino::of(1, CC);
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    assert_eq!(core.unreadable(cc, 10, "boom"), Errno::Io);
    assert_eq!(core.unreadable(cc, 20, "boom"), Errno::Io);
    rig.clock.advance(Duration::from_millis(SAY_EVERY_MS));
    assert_eq!(core.unreadable(cc, 30, "boom"), Errno::Io);
    drop(guard);
    let more = "; 1 more failed read of an open file of this tree since the last line";
    let said: Vec<String> = log.text().lines().map(str::to_owned).collect();
    assert_eq!(said, [read_line(&rig, 10, ""), read_line(&rig, 30, more)]);
}

/// Asserts that a failed read of a tree that has left memory names the inode.
#[test]
fn a_failed_read_of_a_tree_not_in_memory_names_the_inode() {
    let rig = Rig::new("tfs-said-inode", sample());
    let core = &rig.core;
    let root = rig.upstream.built.lock().unwrap().root.clone();
    assert_eq!(rig.attach(&root), 1);
    let cc = ino::of(1, CC);
    core.detach_tree(1);
    core.forget(ino::of(1, 0), 1);
    assert_eq!(core.trees_in_memory(), 0);
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    assert_eq!(core.unreadable(cc, 5, "boom"), Errno::Io);
    drop(guard);
    let said: Vec<String> = log.text().lines().map(str::to_owned).collect();
    assert_eq!(
        said,
        [format!(
            "tierstore fs: cannot read the inode {cc} at 5: boom"
        )]
    );
}

/// Asserts that a look of the sweep says the counts of failed opens not said once their last line
/// is ten seconds old, and not before.
#[test]
fn a_look_says_the_counts_not_said() {
    let rig = Rig::new("tfs-said-look", sample());
    let core = &rig.core;
    let root = rig.upstream.built.lock().unwrap().root.clone();
    assert_eq!(rig.attach(&root), 1);
    let header = ino::of(1, 7);
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    for _ in 0..3 {
        assert_eq!(open_cached(core, header, false), Err(Errno::Io));
    }
    core.look_around();
    rig.clock.advance(Duration::from_millis(SAY_EVERY_MS - 1));
    core.look_around();
    assert_eq!(log.text().lines().count(), 1, "{}", log.text());
    rig.clock.advance(Duration::from_millis(1));
    core.look_around();
    drop(guard);
    let said: Vec<String> = log.text().lines().map(str::to_owned).collect();
    assert_eq!(
        said,
        [
            format!(
                "tierstore fs: cannot open /include/a.h in the tree {root} (number 1): the tree \
                 has no session of the read path, and the files of a tree are read only through \
                 one"
            ),
            format!(
                "tierstore fs: 2 more failed opens of the tree {root} (number 1) since the last \
                 line, not said"
            ),
        ]
    );
}

/// Asserts that a tree that leaves memory says the counts of its failures not said as it leaves,
/// within ten seconds of its last line.
#[test]
fn a_tree_that_leaves_memory_says_its_counts_not_said() {
    let rig = Rig::new("tfs-said-leave", sample());
    let core = &rig.core;
    let root = rig.upstream.built.lock().unwrap().root.clone();
    assert_eq!(rig.attach(&root), 1);
    // The kernel's lookup of the tree's root, which the forget below ends.
    core.count(ino::of(1, 0));
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    for _ in 0..3 {
        assert_eq!(open_cached(core, ino::of(1, CC), false), Err(Errno::Io));
    }
    core.detach_tree(1);
    assert_eq!(log.text().lines().count(), 1, "{}", log.text());
    core.forget(ino::of(1, 0), 1);
    drop(guard);
    assert_eq!(core.trees_in_memory(), 0);
    let said: Vec<String> = log.text().lines().map(str::to_owned).collect();
    assert_eq!(
        said[1],
        format!(
            "tierstore fs: 2 more failed opens of the tree {root} (number 1) since the last line, \
             not said"
        )
    );
    assert_eq!(said.len(), 2, "{}", log.text());
}
