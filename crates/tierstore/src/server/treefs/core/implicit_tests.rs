//! Trees that resolve on lookup: a lookup of a digest (the tests' stand-in for the lookup that
//! finds a placement's tree, `Core::lookup_digest`) reads and attaches the tree with no run; the
//! answers for a tree that cannot be read; the end of an implicit attachment
//! after `fs.tree_idle_secs` of no use, on the rig's clock, which only the test moves; a lookup and
//! an idle detach while a successor takes over; and the thread that detaches.

use std::sync::{Arc, mpsc};
use std::time::Duration;

use super::super::{Core, Errno, Looked};
use super::{look_every, sweep};
use crate::server::treefs::testing::{
    Built, Logged, Rig, TREE_IDLE, file, logged, open_cached, sample, sha, until,
};

/// The inode number of the root of the tree numbered 1.
const ROOT: u64 = 1 << 24;

/// The root digest of the rig's tree.
fn root_of(rig: &Rig) -> String {
    rig.upstream.built.lock().unwrap().root.clone()
}

/// The inode number `trees/<digest>` resolves to.
fn resolved(core: &Core, digest: &str) -> u64 {
    match core.lookup_digest(digest).unwrap() {
        Looked::Found(entry) => entry.attr.ino,
        other => panic!("{digest}: {other:?}"),
    }
}

/// The inode number of `name` in the directory `parent`.
fn child(core: &Core, parent: u64, name: &str) -> u64 {
    match core.lookup(parent, name).unwrap() {
        Looked::Found(entry) => entry.attr.ino,
        other => panic!("{name}: {other:?}"),
    }
}

/// The digests of the manifests of the rig's tree.
fn root_manifests(rig: &Rig) -> Vec<String> {
    rig.upstream
        .built
        .lock()
        .unwrap()
        .manifests
        .keys()
        .cloned()
        .collect()
}

/// The manifest fills the upstream was asked for.
fn manifest_fills(rig: &Rig) -> Vec<String> {
    rig.upstream
        .asked("fill")
        .into_iter()
        .filter(|line| !line.contains(" from "))
        .collect()
}

/// Asserts that a lookup of a digest has the tree's root fetched, as `fill <digest>`, once;
/// answers the tree's root, numbered 1, with no timeout; and attaches it with no run: listed as
/// implicit, and told to the cache by `tell_live` (which has no placement to tell). A second lookup
/// reads nothing more.
#[test]
fn a_lookup_reads_the_tree_and_attaches_it_with_no_run() {
    let rig = Rig::new("tfs-imp-lookup", sample());
    let root = root_of(&rig);
    let Looked::Found(entry) = rig.core.lookup_digest(&root).unwrap() else {
        panic!("not found");
    };
    assert_eq!((entry.attr.ino, entry.ttl), (ROOT, Duration::ZERO));
    assert_eq!(manifest_fills(&rig), [format!("fill {root}")]);
    assert_eq!(rig.core.implicit(), vec![1]);
    rig.core.tell_live().unwrap();
    assert_eq!(resolved(&rig.core, &root), ROOT);
    assert_eq!(manifest_fills(&rig).len(), 1);
    assert_eq!(child(&rig.core, ROOT, "big.bin"), ROOT + 1);
}

/// Asserts that a digest whose root manifest the upstream does not have is `ENOENT`, asked of the
/// upstream again at each lookup (a tree written later is found), and takes no tree number: the
/// tree that resolves next is numbered 1.
#[test]
fn a_digest_the_upstream_has_no_tree_of_is_not_there_and_takes_no_number() {
    let rig = Rig::new("tfs-imp-absent", sample());
    let other = sha(b"a tree nobody wrote");
    let mut seen = 0;
    for _ in 0..2 {
        assert_eq!(rig.core.lookup_digest(&other), Err(Errno::NoEnt));
        let fills = manifest_fills(&rig);
        assert!(fills.len() > seen, "{fills:?}");
        assert!(fills.iter().all(|line| *line == format!("fill {other}")));
        seen = fills.len();
    }
    assert!(rig.core.implicit().is_empty());
    assert_eq!(
        rig.core
            .table
            .find(&crate::tree_manifest::TreeDigest::from_hex(&other).unwrap()),
        None
    );
    let later = Built::of(vec![("only", file(b"later"))]);
    let digest = later.root.clone();
    {
        let mut built = rig.upstream.built.lock().unwrap();
        built.manifests.extend(later.manifests);
        built.blobs.extend(later.blobs);
    }
    assert_eq!(resolved(&rig.core, &digest), ROOT);
}

/// Asserts that a tree that cannot be read for any reason but its root's absence is `EIO` and
/// takes no tree number: a manifest below the root that the upstream does not have, a root the
/// cache refuses (`mismatch`), and a table of tree numbers with every number taken.
#[test]
fn a_tree_that_cannot_be_read_or_numbered_is_an_io_error() {
    let rig = Rig::new("tfs-imp-broken", sample());
    let root = root_of(&rig);
    let kept = {
        let mut built = rig.upstream.built.lock().unwrap();
        let below: Vec<String> = built
            .manifests
            .keys()
            .filter(|digest| **digest != root)
            .cloned()
            .collect();
        below
            .iter()
            .map(|digest| (digest.clone(), built.manifests.remove(digest).unwrap()))
            .collect::<Vec<_>>()
    };
    assert_eq!(rig.core.lookup_digest(&root), Err(Errno::Io));
    assert!(rig.core.implicit().is_empty());
    rig.upstream.built.lock().unwrap().manifests.extend(kept);

    let refused = Rig::new("tfs-imp-refused", sample());
    let digest = root_of(&refused);
    let _ = refused
        .upstream
        .failing
        .lock()
        .unwrap()
        .insert(digest.clone(), "mismatch".to_owned());
    assert_eq!(refused.core.lookup_digest(&digest), Err(Errno::Io));
    assert!(refused.core.implicit().is_empty());

    rig.core.table.exhaust();
    assert_eq!(rig.core.lookup_digest(&root), Err(Errno::Io));
    assert!(rig.core.implicit().is_empty());
}

/// Asserts that many lookups at once of one tree no run has attached give one tree number and one
/// implicit attachment.
#[test]
fn lookups_of_one_tree_at_once_attach_it_once() {
    let rig = Rig::new("tfs-imp-race", sample());
    let root = root_of(&rig);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let _ = scope.spawn(|| assert_eq!(resolved(&rig.core, &root), ROOT));
        }
    });
    assert_eq!(rig.core.implicit(), vec![1]);
    assert_eq!(
        rig.core
            .table
            .find(&crate::tree_manifest::TreeDigest::from_hex(&root).unwrap()),
        Some(1)
    );
}

/// Asserts the idle time of an implicit attachment, on the rig's clock: a tree is not detached
/// before `fs.tree_idle_secs` with no use; a request on one of its inodes is a use that starts the
/// time again; at the full time the tree is detached, and leaves memory at that
/// sweep though the kernel holds its root, whose forget then changes nothing; and a lookup
/// attaches it again, under the same number.
#[test]
fn an_implicit_attachment_ends_after_the_idle_time_with_no_use() {
    let rig = Rig::new("tfs-imp-idle", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    let step = TREE_IDLE / 2;
    rig.clock.advance(step);
    assert_eq!(rig.core.detach_idle(), 0);
    assert!(rig.core.getattr(ROOT + 1).is_ok());
    rig.clock.advance(step);
    assert_eq!(rig.core.detach_idle(), 0);
    assert_eq!(rig.core.implicit(), vec![1]);
    rig.clock.advance(step - Duration::from_millis(1));
    assert_eq!(rig.core.detach_idle(), 0);
    rig.clock.advance(Duration::from_millis(1));
    assert_eq!(rig.core.detach_idle(), 1);
    assert!(rig.core.implicit().is_empty());
    // The kernel holds the root; the tree leaves all the same, and the forget finds nothing.
    assert_eq!(rig.core.trees_in_memory(), 0);
    rig.core.forget(ROOT, 1);
    assert_eq!(rig.core.trees_in_memory(), 0);
    assert_eq!(rig.core.detach_idle(), 0);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    assert_eq!(rig.core.implicit(), vec![1]);
}

/// Asserts that a tree a lookup attaches while it is still in memory (its attachment ended, the
/// kernel holds an inode of it, and it is not idle yet) is not read again: the upstream answers 404
/// for each manifest, and the lookup still answers it.
#[test]
fn a_tree_in_memory_is_attached_again_without_a_read() {
    let rig = Rig::new("tfs-imp-again", sample());
    let root = root_of(&rig);
    let _ = rig.attach(&root);
    let _ = child(&rig.core, ROOT, "bin");
    rig.core.detach_tree(1);
    assert_eq!(rig.core.trees_in_memory(), 1);
    let manifests: Vec<String> = root_manifests(&rig);
    for sha in manifests {
        let _ = rig
            .upstream
            .failing
            .lock()
            .unwrap()
            .insert(sha, "upstream 404".to_owned());
    }
    let before = manifest_fills(&rig).len();
    assert_eq!(resolved(&rig.core, &root), ROOT);
    assert_eq!(manifest_fills(&rig).len(), before);
    assert_eq!(rig.core.implicit(), vec![1]);
}

/// Asserts that, for a frontend with no forget (NFS), a tree whose implicit attachment ends leaves
/// memory at once, and a request that names one of its inodes reads it again.
#[test]
fn an_uncounted_tree_leaves_memory_when_its_implicit_attachment_ends() {
    let rig = Rig::uncounted("tfs-imp-nfs", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    rig.clock.advance(TREE_IDLE);
    assert_eq!(rig.core.detach_idle(), 1);
    assert_eq!(rig.core.trees_in_memory(), 0);
    assert!(rig.core.getattr(ROOT + 1).is_ok());
    assert_eq!(rig.core.trees_in_memory(), 1);
    assert!(rig.core.implicit().is_empty());
}

/// Asserts what a lookup does while a successor takes over (`hold`): a tree that has a tree number
/// is answered and not attached, one that has none is `EIO` and gets none, and no idle tree is
/// detached; when the hold ends, the idle tree is.
#[test]
fn while_held_a_lookup_numbers_and_attaches_nothing_and_nothing_is_detached() {
    let rig = Rig::new("tfs-imp-held", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    let other = rig
        .upstream
        .built
        .lock()
        .unwrap()
        .add_tree(vec![("x", file(b"x"))]);
    assert_eq!(rig.attach(&other), 2);
    rig.core.detach_tree(2);
    rig.clock.advance(TREE_IDLE);
    rig.core.hold(true);
    assert_eq!(rig.core.detach_idle(), 0);
    assert_eq!(rig.core.implicit(), vec![1]);
    assert_eq!(resolved(&rig.core, &other), 2 << 24);
    assert_eq!(rig.core.implicit(), vec![1]);
    let third = rig
        .upstream
        .built
        .lock()
        .unwrap()
        .add_tree(vec![("y", file(b"y"))]);
    assert_eq!(rig.core.lookup_digest(&third), Err(Errno::Io));
    assert_eq!(
        rig.core
            .table
            .find(&crate::tree_manifest::TreeDigest::from_hex(&third).unwrap()),
        None
    );
    rig.core.hold(false);
    assert_eq!(rig.core.detach_idle(), 1);
    assert!(rig.core.implicit().is_empty());
}

/// Asserts that the thread started by `sweep_idle` detaches a tree once the clock is past its idle
/// time, without a call from the test.
#[test]
fn the_idle_thread_detaches_an_idle_tree() {
    let rig = Rig::new("tfs-imp-thread", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    rig.core.sweep_idle(Duration::from_millis(1)).unwrap();
    rig.clock.advance(TREE_IDLE);
    until(|| rig.core.implicit().is_empty());
}

/// Asserts that the loop of the idle thread detaches the idle trees of the core between its waits,
/// and ends when the other end of its channel sends, or is dropped.
#[test]
fn the_idle_loop_ends_when_its_channel_ends() {
    let rig = Rig::new("tfs-imp-loop", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    rig.clock.advance(TREE_IDLE);
    let (stop, wait) = mpsc::channel::<()>();
    let core = Arc::downgrade(&rig.core);
    let weak = core.clone();
    let looping = std::thread::spawn(move || sweep(&wait, &weak, Duration::from_millis(1)));
    until(|| rig.core.implicit().is_empty());
    stop.send(()).unwrap();
    looping.join().unwrap();
    let (stop, wait) = mpsc::channel::<()>();
    drop(stop);
    sweep(&wait, &core, Duration::from_secs(3600));
}

/// Asserts how often the idle trees are looked for: a quarter of the idle time, at least a second
/// and at most a minute apart.
#[test]
fn idle_trees_are_looked_for_every_quarter_of_the_idle_time_within_bounds() {
    assert_eq!(
        look_every(Duration::from_secs(900)),
        Duration::from_secs(60)
    );
    assert_eq!(look_every(Duration::from_secs(40)), Duration::from_secs(10));
    assert_eq!(look_every(Duration::from_secs(1)), Duration::from_secs(1));
}

/// What `detach_idle` says at warn, with the clock past the idle time: the failures of the
/// attachments that end, and the counts of the failed opens not said yet of the trees that leave
/// memory with them.
fn said_at_idle_end(rig: &Rig) -> String {
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    rig.clock.advance(TREE_IDLE);
    let _ = rig.core.detach_idle();
    drop(guard);
    log.text()
}

/// Asserts that an implicit attachment that ends says nothing.
#[test]
fn an_implicit_attachment_that_ends_with_no_failure_says_nothing() {
    let rig = Rig::new("tfs-imp-quiet", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    let empty = child(&rig.core, ROOT, "empty.h");
    assert!(open_cached(&rig.core, empty, false).is_ok());
    assert_eq!(said_at_idle_end(&rig), "");
    assert!(rig.core.implicit().is_empty());
}

/// Asserts that ending the implicit attachment of a number no tree has ends nothing: the tree that
/// is attached stays attached and numbered.
#[test]
fn ending_the_attachment_of_a_number_no_tree_has_ends_none() {
    let rig = Rig::new("tfs-imp-detach-none", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    rig.core.detach_tree(7);
    assert_eq!(rig.core.implicit(), vec![1]);
}
