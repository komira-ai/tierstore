//! What a lookup that attaches a tree tells the cache (its metrics) and says on stderr, on the
//! rig's clock, which only the test moves: an attach that read its tree, a digest the upstream has
//! no tree of, and a tree with a manifest that is not one.

use super::super::{Errno, Looked};
use crate::server::treefs::testing::{Logged, Rig, logged, sample, sha};

/// The inode number of the root of the tree numbered 1.
const ROOT: u64 = 1 << 24;

/// The value of the counter `name` (with its labels) in the metrics of the node's cache, as
/// rendered: what the core reported reaches them at once, on the thread that reports it.
fn counted(rig: &Rig, name: &str) -> u64 {
    let text = rig.node.metrics();
    let prefix = format!("{name} ");
    let found = text.lines().find_map(|line| line.strip_prefix(&prefix));
    found
        .unwrap_or_else(|| panic!("no series {name} in {text}"))
        .parse()
        .unwrap()
}

/// What the node counted of the reports of the attaches of trees, in all: those that ended `ok`,
/// `absent` and `failed`.
fn reported(rig: &Rig) -> [u64; 3] {
    ["ok", "absent", "failed"].map(|outcome| {
        let name = format!("tierstore_fs_tree_attach_seconds_count{{outcome=\"{outcome}\"}}");
        counted(rig, &name)
    })
}

/// The lines a lookup said of its attaches.
fn said(log: &Logged) -> Vec<String> {
    let text = log.text();
    let ours = |line: &&str| line.starts_with("tierstore fs: lookup of ");
    text.lines().filter(ours).map(str::to_owned).collect()
}

/// Asserts that a lookup that attaches a tree is reported `ok` and said on stderr with its
/// outcome and its time on the rig's clock, which did not move; that a digest the upstream has no
/// tree of is `ENOENT` and reported `absent`; and that a tree with a directory whose manifest is
/// not a manifest is `EIO` and reported `failed`, each said once.
#[test]
fn a_lookup_reports_and_says_the_outcome_of_its_attach() {
    let rig = Rig::new("tfs-imp-reported", sample());
    let log = Logged::default();
    let _logging = logged(&log, tracing::Level::INFO);
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let Ok(Looked::Found(entry)) = rig.core.lookup_digest(&root) else {
        panic!("the tree is not found");
    };
    assert_eq!(entry.attr.ino, ROOT);
    assert_eq!(reported(&rig), [1, 0, 0]);

    let absent = sha(b"a tree nobody wrote");
    assert_eq!(rig.core.lookup_digest(&absent), Err(Errno::NoEnt));
    assert_eq!(reported(&rig), [1, 1, 0]);

    let not_a_manifest = b"not a manifest".to_vec();
    let below = sha(&not_a_manifest);
    let text = format!(
        r#"{{"v":1,"children":[{{"name":"d","kind":"dir","sha256":"{below}","size":14}}]}}"#
    );
    let malformed = sha(text.as_bytes());
    {
        let mut built = rig.upstream.built.lock().unwrap();
        built.manifests.insert(below, not_a_manifest);
        built.manifests.insert(malformed.clone(), text.into_bytes());
    }
    assert_eq!(rig.core.lookup_digest(&malformed), Err(Errno::Io));
    assert_eq!(reported(&rig), [1, 1, 1]);
    assert_eq!(rig.core.implicit(), vec![1]);
    assert_eq!(
        said(&log),
        [
            format!("tierstore fs: lookup of {root}: ok in 0 ms"),
            format!("tierstore fs: lookup of {absent}: absent in 0 ms"),
            format!("tierstore fs: lookup of {malformed}: failed in 0 ms"),
        ]
    );
}
