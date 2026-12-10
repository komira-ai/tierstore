//! Trees that resolve on lookup: a lookup of a digest no run has attached reads and attaches the
//! tree with no run; the answers for a tree that cannot be read; the end of an implicit attachment
//! after `fs.tree_idle_secs` of no use, on the rig's clock, which only the test moves; the pins of
//! such a tree; a lookup and an idle detach while a successor takes over, and from the start of a
//! hand-over's settle; the unpins a hand-over cuts short, left to the next announcement; and the
//! thread that detaches.

use std::sync::{Arc, mpsc};
use std::time::Duration;

use super::super::{Core, Errno, Looked};
use super::{look_every, sweep};
use crate::server::local_cache::manifest_path;
use crate::server::treefs::ino;
use crate::server::treefs::testing::{
    Built, Logged, Rig, TREE_IDLE, file, logged, open_cached, sample, sha, until,
};

/// The inode number of the root of the tree numbered 1.
const ROOT: u64 = 1 << 24;

/// The mount the rigs' core pins and attaches for.
const MOUNT: &str = "mount-1";

/// The bytes of `big.bin` of the sample tree: what the cache pins when it is opened.
const BIG: u64 = 300_000;

/// The digest of the blob of the sample tree that is `len` bytes long.
fn blob_of_len(rig: &Rig, len: usize) -> String {
    let built = rig.upstream.built.lock().unwrap();
    built
        .blobs
        .iter()
        .find(|(_, bytes)| bytes.len() == len)
        .map(|(sha, _)| sha.clone())
        .unwrap()
}

/// Opens and lets go the file `ino`, which pins its blob for its tree when the tree is attached.
fn opened(rig: &Rig, ino: u64) {
    rig.core
        .release(open_cached(&rig.core, ino, false).unwrap());
}

/// The root digest of the rig's tree.
fn root_of(rig: &Rig) -> String {
    rig.upstream.built.lock().unwrap().root.clone()
}

/// The inode number `trees/<digest>` resolves to.
fn resolved(core: &Core, digest: &str) -> u64 {
    match core.lookup(ino::TREES, digest).unwrap() {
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

/// Asserts that a lookup of a digest no run has attached has the cache fill the tree's manifests,
/// the root as `fill <digest>`, once each; answers the tree's root, numbered 1, with no timeout;
/// and attaches it with no run: listed as implicit, absent from the runs' listing and the
/// attachments file, and told to the cache as an attached tree by `tell_live`: the pins of the
/// tree stay, those of a tree that is not attached go. A second lookup reads nothing more.
#[test]
fn a_lookup_reads_the_tree_and_attaches_it_with_no_run() {
    let rig = Rig::new("tfs-imp-lookup", sample());
    let root = root_of(&rig);
    let Looked::Found(entry) = rig.core.lookup(ino::TREES, &root).unwrap() else {
        panic!("not found");
    };
    assert_eq!((entry.attr.ino, entry.ttl), (ROOT, Duration::ZERO));
    let fills = manifest_fills(&rig);
    assert_eq!(fills.len(), 3);
    assert_eq!(fills[0], format!("fill {root}"));
    assert_eq!(rig.core.implicit(), vec![1]);
    assert!(rig.core.attachments().is_empty());
    assert!(!rig.runtime.join("attachments").exists());
    let big = child(&rig.core, ROOT, "big.bin");
    opened(&rig, big);
    assert_eq!(rig.node.pinned_bytes(), BIG);
    let blob = blob_of_len(&rig, 300_000);
    let stale = rig.node.pin(MOUNT, "a-tree-no-run-has", &[blob]).unwrap();
    assert_eq!((stale.pinned, stale.refused, stale.absent), (1, 0, 0));
    rig.core.tell_live().unwrap();
    assert_eq!(rig.node.unpin(MOUNT, "a-tree-no-run-has").unwrap(), 0);
    assert_eq!(rig.node.unpin(MOUNT, &root).unwrap(), 1);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    assert_eq!(manifest_fills(&rig).len(), 3);
    assert_eq!(child(&rig.core, ROOT, "big.bin"), ROOT + 1);
}

/// Asserts that a digest whose root manifest the upstream does not have is `ENOENT`, asked of the
/// upstream again at each lookup (a tree written later is found; the root is asked for by the
/// cache's fill of the tree and by the read's own fill), and takes no tree number: the tree that
/// resolves next is numbered 1.
#[test]
fn a_digest_the_upstream_has_no_tree_of_is_not_there_and_takes_no_number() {
    let rig = Rig::new("tfs-imp-absent", sample());
    let other = sha(b"a tree nobody wrote");
    let mut seen = 0;
    for _ in 0..2 {
        assert_eq!(rig.core.lookup(ino::TREES, &other), Err(Errno::NoEnt));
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
    assert_eq!(rig.core.lookup(ino::TREES, &root), Err(Errno::Io));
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
    assert_eq!(refused.core.lookup(ino::TREES, &digest), Err(Errno::Io));
    assert!(refused.core.implicit().is_empty());

    rig.core.table.exhaust();
    assert_eq!(rig.core.lookup(ino::TREES, &root), Err(Errno::Io));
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
/// time again; at the full time the tree is detached and unpinned, and leaves memory at that
/// sweep though the kernel holds its root, whose forget then changes nothing; and a lookup
/// attaches it again, under the same number.
#[test]
fn an_implicit_attachment_ends_after_the_idle_time_with_no_use() {
    let rig = Rig::new("tfs-imp-idle", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    opened(&rig, child(&rig.core, ROOT, "big.bin"));
    assert_eq!(rig.node.pinned_bytes(), BIG);
    let step = TREE_IDLE / 2;
    rig.clock.advance(step);
    assert_eq!(rig.core.detach_idle(), 0);
    assert!(rig.core.getattr(ROOT + 1).is_ok());
    rig.clock.advance(step);
    assert_eq!(rig.core.detach_idle(), 0);
    assert_eq!(rig.core.implicit(), vec![1]);
    assert_eq!(rig.node.pinned_bytes(), BIG);
    rig.clock.advance(step - Duration::from_millis(1));
    assert_eq!(rig.core.detach_idle(), 0);
    rig.clock.advance(Duration::from_millis(1));
    assert_eq!(rig.core.detach_idle(), 1);
    assert!(rig.core.implicit().is_empty());
    assert_eq!(rig.node.pinned_bytes(), 0);
    // The kernel holds the root; the tree leaves all the same, and the forget finds nothing.
    assert_eq!(rig.core.trees_in_memory(), 0);
    rig.core.forget(ROOT, 1);
    assert_eq!(rig.core.trees_in_memory(), 0);
    assert_eq!(rig.core.detach_idle(), 0);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    assert_eq!(rig.core.implicit(), vec![1]);
}

/// Asserts that a tree a lookup attaches while it is still in memory (its run detached, the kernel
/// holds an inode of it, and it is not idle yet) is not read again: its manifests are gone from
/// the cache and the upstream answers 404 for each, and the lookup still answers it.
#[test]
fn a_tree_in_memory_is_attached_again_without_a_read() {
    let rig = Rig::new("tfs-imp-again", sample());
    let root = root_of(&rig);
    let _ = rig.core.attach(&root, "run-1").unwrap();
    let _ = child(&rig.core, ROOT, "bin");
    assert!(rig.core.detach("run-1").is_some());
    assert_eq!(rig.core.trees_in_memory(), 1);
    let manifests: Vec<String> = root_manifests(&rig);
    for sha in manifests {
        std::fs::remove_file(manifest_path(&rig.cache, &sha)).unwrap();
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

/// Asserts the pins of a tree a lookup attached: an open pins its blob for the tree; when the
/// implicit attachment ends the tree is unpinned, and an open of another file of it, through an
/// inode the kernel still holds, fills the blob and pins nothing (no attachment would take the pin
/// away).
#[test]
fn a_tree_is_pinned_only_while_attached() {
    let rig = Rig::new("tfs-imp-pins", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    let big = child(&rig.core, ROOT, "big.bin");
    let bin = child(&rig.core, ROOT, "bin");
    let cc = child(&rig.core, bin, "cc");
    let _ = open_cached(&rig.core, big, false).unwrap();
    assert_eq!(rig.node.pinned_bytes(), BIG);
    rig.clock.advance(TREE_IDLE);
    assert_eq!(rig.core.detach_idle(), 1);
    assert_eq!(rig.node.pinned_bytes(), 0);
    let blob_fills = rig.upstream.asked("fill").len();
    let _ = open_cached(&rig.core, cc, false).unwrap();
    assert_eq!(rig.upstream.asked("fill").len(), blob_fills + 1);
    assert_eq!(rig.node.pinned_bytes(), 0);
}

/// Asserts that a run's attachment and an implicit one of the same tree end apart: the idle end
/// of the implicit one leaves the tree attached and pinned for the run, a lookup while a run has
/// the tree makes no implicit attachment, and the detach of the run then unpins it.
#[test]
fn a_tree_a_run_also_has_stays_attached_when_its_implicit_attachment_ends() {
    let rig = Rig::new("tfs-imp-run", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    let _ = rig.core.attach(&root, "run-1").unwrap();
    opened(&rig, child(&rig.core, ROOT, "big.bin"));
    assert_eq!(rig.node.pinned_bytes(), BIG);
    rig.clock.advance(TREE_IDLE);
    assert_eq!(rig.core.detach_idle(), 0);
    assert!(rig.core.implicit().is_empty());
    assert_eq!(rig.node.pinned_bytes(), BIG);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    assert!(rig.core.implicit().is_empty());
    assert!(rig.core.detach("run-1").is_some());
    assert_eq!(rig.node.pinned_bytes(), 0);
}

/// Asserts that a run's detach leaves a tree a lookup attached: it stays attached, and is not
/// unpinned, until its own idle end.
#[test]
fn a_runs_detach_leaves_an_implicit_attachment() {
    let rig = Rig::new("tfs-imp-detach", sample());
    let root = root_of(&rig);
    let _ = rig.core.attach(&root, "run-1").unwrap();
    let other = rig
        .upstream
        .built
        .lock()
        .unwrap()
        .add_tree(vec![("x", file(b"x"))]);
    assert_eq!(resolved(&rig.core, &other), 2 << 24);
    let _ = rig.core.attach(&other, "run-1").unwrap();
    opened(&rig, child(&rig.core, ROOT, "big.bin"));
    opened(&rig, child(&rig.core, 2 << 24, "x"));
    assert_eq!(rig.node.pinned_bytes(), BIG + 1);
    assert!(rig.core.detach("run-1").is_some());
    // The tree only the run had is unpinned; the one a lookup attached too keeps its pin.
    assert_eq!(rig.node.pinned_bytes(), 1);
    assert_eq!(rig.node.unpin(MOUNT, &root).unwrap(), 0);
    assert_eq!(rig.node.unpin(MOUNT, &other).unwrap(), 1);
    assert_eq!(rig.core.implicit(), vec![2]);
    assert_eq!(resolved(&rig.core, &other), 2 << 24);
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
    let _ = rig.core.attach(&other, "run-1").unwrap();
    assert!(rig.core.detach("run-1").is_some());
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
    assert_eq!(rig.core.lookup(ino::TREES, &third), Err(Errno::Io));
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

/// Asserts that from the start of a hand-over's settle no idle tree is detached, its blob staying
/// pinned, and that once the process serves on (the errors written again) the idle tree is
/// detached and unpinned. It would catch a sweep that begins unpinning thousands of trees while a
/// hand-over waits for the unpins under way.
#[test]
fn from_a_hand_overs_settle_no_idle_tree_is_detached_until_it_serves_on() {
    let rig = Rig::new("tfs-imp-settle", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    let big = child(&rig.core, ROOT, "big.bin");
    let _ = open_cached(&rig.core, big, false).unwrap();
    rig.clock.advance(TREE_IDLE);
    let _ = rig.core.settle_begins();
    assert_eq!(rig.core.detach_idle(), 0);
    assert_eq!(rig.core.implicit(), vec![1]);
    assert_eq!(rig.node.pinned_bytes(), BIG);
    rig.core.leave_errors(false);
    assert_eq!(rig.core.detach_idle(), 1);
    assert_eq!(rig.node.pinned_bytes(), 0);
}

/// Asserts that a detach decided after a hand-over's settle began makes no unpin, the tree's blob
/// staying pinned, and that the announcement is not sent again during the settle; that once the
/// process serves on the announcement is owed, and the one then sent ends the pin; and that with
/// no settle a detach unpins at once.
#[test]
fn the_unpins_a_hand_over_cuts_short_are_ended_by_the_next_announcement() {
    let rig = Rig::new("tfs-imp-owed", sample());
    let root = root_of(&rig);
    let _ = rig.core.attach(&root, "run-1").unwrap();
    assert_eq!(resolved(&rig.core, &root), ROOT);
    let big = child(&rig.core, ROOT, "big.bin");
    let _ = open_cached(&rig.core, big, false).unwrap();
    assert_eq!(rig.node.pinned_bytes(), BIG);
    let _ = rig.core.settle_begins();
    assert!(rig.core.detach("run-1").is_some());
    assert_eq!(rig.node.pinned_bytes(), BIG);
    // During the settle the announcement is not sent again: a request that changes what the node
    // holds finds it told, and the pins stay for the successor's to end.
    assert!(rig.core.settled().is_ok());
    assert_eq!(rig.node.pinned_bytes(), BIG);
    rig.core.leave_errors(false);
    assert!(rig.core.settled().is_ok());
    assert_eq!(rig.node.pinned_bytes(), 0);

    let _ = rig.core.attach(&root, "run-2").unwrap();
    let _ = open_cached(&rig.core, big, false).unwrap();
    assert_eq!(rig.node.pinned_bytes(), BIG);
    assert!(rig.core.detach("run-2").is_some());
    assert_eq!(rig.node.pinned_bytes(), 0);
}

/// Asserts that the thread started by `sweep_idle` detaches a tree once the clock is past its idle
/// time, without a call from the test.
#[test]
fn the_idle_thread_detaches_an_idle_tree() {
    let rig = Rig::new("tfs-imp-thread", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    opened(&rig, child(&rig.core, ROOT, "big.bin"));
    assert_eq!(rig.node.pinned_bytes(), BIG);
    rig.core.sweep_idle(Duration::from_millis(1)).unwrap();
    rig.clock.advance(TREE_IDLE);
    until(|| rig.core.implicit().is_empty() && rig.node.pinned_bytes() == 0);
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

/// The digest of the blob of `content`.
fn blob_digest(content: &[u8]) -> String {
    sha(content)
}

/// Makes the fill of the blob of `content` fail with `words`.
fn fail_blob(rig: &Rig, content: &[u8], words: &str) {
    let _ = rig
        .upstream
        .failing
        .lock()
        .unwrap()
        .insert(blob_digest(content), words.to_owned());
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

/// Asserts that a file of a tree only a lookup attached whose open fails is recorded on that
/// implicit attachment, and that when the attachment ends one line is said at warn for the tree,
/// whole: its digest and number, how it was attached, the count, and the path, blob and reason of
/// the failed open. The failure was dropped before.
#[test]
fn a_failed_open_in_an_implicitly_attached_tree_is_said_when_the_attachment_ends() {
    let rig = Rig::new("tfs-imp-said", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    let cc = {
        let bin = child(&rig.core, ROOT, "bin");
        child(&rig.core, bin, "cc")
    };
    let blob = {
        let built = rig.upstream.built.lock().unwrap();
        built
            .blobs
            .iter()
            .find(|(_, bytes)| bytes.len() == 3000)
            .map(|(sha, _)| sha.clone())
            .unwrap()
    };
    let _ = rig
        .upstream
        .failing
        .lock()
        .unwrap()
        .insert(blob.clone(), "mismatch".to_owned());
    assert_eq!(open_cached(&rig.core, cc, false), Err(Errno::Io));
    assert_eq!(
        said_at_idle_end(&rig),
        format!(
            "tierstore fs: the attachment of the tree {root} (number 1) by a lookup ended with 1 \
             failed open: /bin/cc ({blob}: mismatch)\n"
        )
    );
    assert!(rig.core.implicit().is_empty());
}

/// Asserts that an implicit attachment that ended with no failed open says nothing.
#[test]
fn an_implicit_attachment_that_ends_with_no_failure_says_nothing() {
    let rig = Rig::new("tfs-imp-quiet", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    let big = child(&rig.core, ROOT, "big.bin");
    assert!(open_cached(&rig.core, big, false).is_ok());
    assert_eq!(said_at_idle_end(&rig), "");
    assert!(rig.core.implicit().is_empty());
}

/// Asserts that a path that failed twice is one failed open in the line of the end of the
/// implicit attachment.
#[test]
fn a_path_that_fails_twice_is_one_failed_open_in_the_line() {
    let rig = Rig::new("tfs-imp-twice", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    let bin = child(&rig.core, ROOT, "bin");
    let tool = child(&rig.core, bin, "tool");
    let blob = {
        let built = rig.upstream.built.lock().unwrap();
        built
            .blobs
            .iter()
            .find(|(_, bytes)| bytes.len() == 10)
            .map(|(sha, _)| sha.clone())
            .unwrap()
    };
    let _ = rig
        .upstream
        .failing
        .lock()
        .unwrap()
        .insert(blob.clone(), "mismatch".to_owned());
    assert_eq!(open_cached(&rig.core, tool, false), Err(Errno::Io));
    assert_eq!(open_cached(&rig.core, tool, false), Err(Errno::Io));
    assert_eq!(
        said_at_idle_end(&rig),
        format!(
            "tierstore fs: the attachment of the tree {root} (number 1) by a lookup ended with 1 \
             failed open: /bin/tool ({blob}: mismatch)\n\
             tierstore fs: 1 more failed open of the tree {root} (number 1) since the last line, \
             not said\n"
        )
    );
}

/// Asserts that a tree with more failed opens than the line names says the first eight by path
/// order, with the count of all, and then how many more there are.
#[test]
fn a_line_names_eight_failed_opens_and_counts_the_rest() {
    let names: Vec<String> = (1..=11).map(|i| format!("f{i:02}")).collect();
    let contents: Vec<Vec<u8>> = (1..=11u8).map(|i| vec![i; 20 + usize::from(i)]).collect();
    let built = Built::of(
        names
            .iter()
            .zip(&contents)
            .map(|(name, content)| (name.as_str(), file(content)))
            .collect(),
    );
    let rig = Rig::new("tfs-imp-many", built);
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    for (name, content) in names.iter().zip(&contents) {
        fail_blob(&rig, content, "mismatch");
        let at = child(&rig.core, ROOT, name);
        assert_eq!(open_cached(&rig.core, at, false), Err(Errno::Io));
    }
    let named: Vec<String> = names
        .iter()
        .zip(&contents)
        .take(8)
        .map(|(name, content)| format!("/{name} ({}: mismatch)", blob_digest(content)))
        .collect();
    assert_eq!(
        said_at_idle_end(&rig),
        format!(
            "tierstore fs: the attachment of the tree {root} (number 1) by a lookup ended with 11 \
             failed opens: {}; and 3 more\n\
             tierstore fs: 10 more failed opens of the tree {root} (number 1) since the last \
             line, not said\n",
            named.join("; ")
        )
    );
}

/// Asserts that a tree with exactly eight failed opens names all eight and no "more".
#[test]
fn a_line_with_eight_failed_opens_names_them_all() {
    let names: Vec<String> = (1..=8).map(|i| format!("f{i}")).collect();
    let contents: Vec<Vec<u8>> = (1..=8u8).map(|i| vec![i; 20 + usize::from(i)]).collect();
    let built = Built::of(
        names
            .iter()
            .zip(&contents)
            .map(|(name, content)| (name.as_str(), file(content)))
            .collect(),
    );
    let rig = Rig::new("tfs-imp-eight", built);
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    for (name, content) in names.iter().zip(&contents) {
        fail_blob(&rig, content, "mismatch");
        let at = child(&rig.core, ROOT, name);
        assert_eq!(open_cached(&rig.core, at, false), Err(Errno::Io));
    }
    let named: Vec<String> = names
        .iter()
        .zip(&contents)
        .map(|(name, content)| format!("/{name} ({}: mismatch)", blob_digest(content)))
        .collect();
    assert_eq!(
        said_at_idle_end(&rig),
        format!(
            "tierstore fs: the attachment of the tree {root} (number 1) by a lookup ended with 8 \
             failed opens: {}\n\
             tierstore fs: 7 more failed opens of the tree {root} (number 1) since the last \
             line, not said\n",
            named.join("; ")
        )
    );
}

/// Asserts that when a run and a lookup both have a tree, a failed open is answered by the run's
/// detach, which leaves the failure of the lookup's attachment in place: it is said when the
/// implicit attachment ends, and the run's detach said nothing.
#[test]
fn a_runs_detach_answers_a_failure_that_the_implicit_attachment_also_says() {
    let rig = Rig::new("tfs-imp-both", sample());
    let root = root_of(&rig);
    assert_eq!(resolved(&rig.core, &root), ROOT);
    let _ = rig.core.attach(&root, "run-1").unwrap();
    let bin = child(&rig.core, ROOT, "bin");
    let cc = child(&rig.core, bin, "cc");
    let blob = {
        let built = rig.upstream.built.lock().unwrap();
        built
            .blobs
            .iter()
            .find(|(_, bytes)| bytes.len() == 3000)
            .map(|(sha, _)| sha.clone())
            .unwrap()
    };
    let _ = rig
        .upstream
        .failing
        .lock()
        .unwrap()
        .insert(blob.clone(), "mismatch".to_owned());
    assert_eq!(open_cached(&rig.core, cc, false), Err(Errno::Io));
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    let failures = rig.core.detach("run-1").unwrap().failures;
    drop(guard);
    assert_eq!(failures.len(), 1);
    assert_eq!(
        (failures[0].path.as_str(), failures[0].digest.as_str()),
        ("/bin/cc", blob.as_str())
    );
    assert_eq!(failures[0].reason, "mismatch");
    assert_eq!(log.text(), "");
    assert_eq!(rig.core.implicit(), vec![1]);
    assert_eq!(
        said_at_idle_end(&rig),
        format!(
            "tierstore fs: the attachment of the tree {root} (number 1) by a lookup ended with 1 \
             failed open: /bin/cc ({blob}: mismatch)\n"
        )
    );
}
