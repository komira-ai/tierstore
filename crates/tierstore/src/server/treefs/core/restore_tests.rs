//! The restore of the attachments over the node's cache, whose fills of manifests the test paces
//! by its own events at the upstream.

use tierstore_limits::{Refusal, Resource};

use crate::server::treefs::attach::Full;
use crate::server::treefs::testing::{Built, Rig, file, sample};
use crate::tree_manifest::TreeDigest;

fn digest(hex: &str) -> TreeDigest {
    TreeDigest::from_hex(hex).unwrap()
}

/// A rig over the sample tree and `count` more trees of one manifest each; their roots.
fn many(name: &str, count: usize) -> (Rig, Vec<String>) {
    let rig = Rig::new(name, Built::of(Vec::new()));
    let roots = (0..count)
        .map(|index| {
            let content = format!("tree {index}");
            rig.upstream
                .built
                .lock()
                .unwrap()
                .add_tree(vec![("f", file(content.as_bytes()))])
        })
        .collect();
    (rig, roots)
}

fn saved(roots: &[String]) -> Vec<(TreeDigest, String)> {
    roots
        .iter()
        .enumerate()
        .map(|(index, root)| (digest(root), format!("run-{index}")))
        .collect()
}

/// Asserts that a restore reads the manifests of several trees at once, up to
/// `fs.reattach_concurrency` and no more: the fills are held, three are in flight and a fourth is
/// received only when one of them is answered; every tree is attached when the restore returns.
#[test]
fn a_restore_reads_trees_together_up_to_the_limit() {
    let (rig, roots) = many("tfs-restore-limit", 6);
    rig.upstream.gate_manifests();
    std::thread::scope(|scope| {
        let core = &rig.core;
        let restoring = scope.spawn(|| core.restore(saved(&roots), 3));
        rig.upstream.wait_for_manifest_fills(3);
        for received in 4..=6 {
            rig.upstream.permit_manifests(1);
            rig.upstream.wait_for_manifest_fills(received);
        }
        rig.upstream.permit_manifests(6);
        restoring.join().unwrap();
    });
    assert_eq!(rig.upstream.most_manifest_fills(), 3);
    assert_eq!(rig.core.attachments().len(), 6);
}

/// Asserts that a limit of one reads the trees one after the other: a fill is received only when
/// the one before it is answered.
#[test]
fn a_limit_of_one_reads_the_trees_in_turn() {
    let (rig, roots) = many("tfs-restore-serial", 3);
    rig.upstream.gate_manifests();
    std::thread::scope(|scope| {
        let core = &rig.core;
        let restoring = scope.spawn(|| core.restore(saved(&roots), 1));
        for received in 1..=3 {
            rig.upstream.wait_for_manifest_fills(received);
            rig.upstream.permit_manifests(1);
        }
        restoring.join().unwrap();
    });
    assert_eq!(rig.upstream.most_manifest_fills(), 1);
    assert_eq!(rig.core.attachments().len(), 3);
}

/// Asserts that a tree that cannot be read does not lose the others: the trees around it are
/// attached, it is kept in the file after them, and the file lists the others in the order it had, whichever
/// read finished first.
#[test]
fn a_tree_that_fails_does_not_lose_the_others() {
    let (rig, mut roots) = many("tfs-restore-error", 5);
    let gone = "ab".repeat(32);
    roots.insert(2, gone.clone());
    rig.core.restore(saved(&roots), 4);
    assert_eq!(rig.core.attachments().len(), 5);
    let want: String = roots
        .iter()
        .enumerate()
        .filter(|(_, root)| **root != gone)
        .chain(roots.iter().enumerate().filter(|(_, root)| **root == gone))
        .map(|(index, root)| format!("{root} run-{index}\n"))
        .collect();
    let text = std::fs::read_to_string(rig.runtime.join("attachments")).unwrap();
    assert_eq!(text, want);
    assert!(text.contains(&format!("{gone} run-2\n")));
    assert_eq!(
        rig.core.detach("run-2").map(|got| got.failures),
        Some(Vec::new())
    );
    let text = std::fs::read_to_string(rig.runtime.join("attachments")).unwrap();
    assert!(!text.contains(&gone));
}

/// Asserts that a tree several runs attach is read once, and each run is attached to it.
#[test]
fn a_tree_of_several_runs_is_read_once() {
    let rig = Rig::new("tfs-restore-shared", sample());
    let root = rig.upstream.built.lock().unwrap().root.clone();
    let runs = (0..5).map(|index| (digest(&root), format!("run-{index}")));
    rig.core.restore(runs.collect(), 4);
    assert_eq!(rig.upstream.asked("fill").len(), 3);
    assert_eq!(rig.core.attachments().len(), 5);
    assert!(rig.core.detach("run-0").is_some());
}

/// Asserts that a restore of nothing, and a limit of zero, read nothing and do not stop.
#[test]
fn a_restore_of_nothing_reads_nothing() {
    let rig = Rig::new("tfs-restore-none", sample());
    rig.core.restore(Vec::new(), 0);
    assert!(rig.core.attachments().is_empty());
    assert!(rig.upstream.asked("fill").is_empty());
}

/// Lets every held fill of manifests go when dropped, so that a test that fails while the gate is
/// closed ends instead of waiting for it.
struct Opens<'a>(&'a Rig);

impl Drop for Opens<'_> {
    fn drop(&mut self) {
        self.0.upstream.permit_manifests(1_000_000);
    }
}

/// Asserts the restore behind the serving: the call returns while the restore's fill is held at the
/// upstream; meanwhile the core says it restores, and tells the cache the trees of the file as
/// attached (so that the pins of a tree it is still to attach stay); a run's attach of a tree in
/// memory already (read before the fills were held, so that its read needs no fill) waits for the
/// restore: when it returns, the restore has ended. Then every tree of the file is attached, and
/// the attaches too. Catches an attach that a restore behind the serving would undo or interleave
/// with.
#[test]
fn a_restore_behind_the_serving_returns_at_once_and_holds_the_attaches_of_runs() {
    let (rig, roots) = many("tfs-restore-behind", 2);
    let (behind, other) = (roots[0].clone(), roots[1].clone());
    let _ = rig.core.attach(&other, "run-early").unwrap();
    rig.upstream.gate_manifests();
    let opens = Opens(&rig);
    rig.core
        .restore_behind(vec![(digest(&behind), "run-0".to_owned())], 1)
        .unwrap();
    assert!(rig.core.is_restoring());
    rig.upstream.wait_for_manifest_fills(1);
    assert_eq!(rig.core.restoring.trees(), [digest(&behind)]);
    std::thread::scope(|scope| {
        let core = &rig.core;
        let attaching = scope.spawn(move || {
            let path = core.attach(&other, "run-late");
            (path.is_ok(), core.is_restoring())
        });
        rig.upstream.permit_manifests(1_000);
        assert_eq!(
            attaching.join().unwrap(),
            (true, false),
            "the attach returned once the restore had ended"
        );
    });
    drop(opens);
    assert!(!rig.core.is_restoring());
    assert!(rig.core.restoring.trees().is_empty());
    let mut runs: Vec<String> = rig
        .core
        .attachments()
        .into_iter()
        .map(|(_, run)| run)
        .collect();
    runs.sort();
    assert_eq!(runs, ["run-0", "run-early", "run-late"]);
}

/// Asserts that a restore behind the serving that ends after a successor began to take over
/// (`Core::hold`) leaves the attachments file as it was, for the successor to read, and makes
/// the attachments in memory, for a hand-over that does not complete: the file holds a tree no
/// store has before one that can be read (a restore that wrote it would put the kept one last),
/// the hold is made while the restore's fill is held, and after it the file is byte for byte as
/// it was and the readable tree is attached. Catches a restore that writes the file under a
/// successor that has read it, and one that drops the attachments of a hand-over that fails.
#[test]
fn a_restore_that_ends_under_a_hold_leaves_the_file_to_the_successor() {
    let (rig, roots) = many("tfs-restore-held", 1);
    let file = rig.runtime.join("attachments");
    let gone = "ab".repeat(32);
    let text = format!("{gone} run-gone\n{} run-0\n", roots[0]);
    std::fs::write(&file, &text).unwrap();
    rig.upstream.gate_manifests();
    let opens = Opens(&rig);
    let saved = vec![
        (digest(&gone), "run-gone".to_owned()),
        (digest(&roots[0]), "run-0".to_owned()),
    ];
    rig.core.restore_behind(saved, 1).unwrap();
    rig.upstream.wait_for_manifest_fills(1);
    rig.core.hold(true);
    drop(opens);
    crate::server::treefs::testing::until(|| !rig.core.is_restoring());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    let runs: Vec<String> = rig
        .core
        .attachments()
        .into_iter()
        .map(|(_, run)| run)
        .collect();
    assert_eq!(runs, ["run-0"]);
}

/// Asserts that a restore that numbers its trees after a successor began to take over
/// (`Core::hold`) writes nothing to the table of tree numbers, which is the successor's: of two
/// trees of the file, one numbered before the hold (by an attach) and one never numbered, the
/// first is attached in memory under the number it had and the second is given none and is not
/// served; the table and the attachments file are byte for byte as they were at the hold. Catches
/// a restore behind the serving of the old image of a hand-over that appends a number to the table
/// after the image handed over.
#[test]
fn a_restore_that_begins_under_a_hold_numbers_no_tree() {
    let (rig, roots) = many("tfs-restore-held-numbers", 2);
    let (numbered, unnumbered) = (roots[0].clone(), roots[1].clone());
    let _ = rig.core.attach(&numbered, "run-early").unwrap();
    rig.core.hold(true);
    let table = std::fs::read(rig.runtime.join("trees")).unwrap();
    let file = std::fs::read(rig.runtime.join("attachments")).unwrap();
    let saved = vec![
        (digest(&numbered), "run-0".to_owned()),
        (digest(&unnumbered), "run-1".to_owned()),
    ];
    rig.core.restore(saved, 1);
    assert_eq!(std::fs::read(rig.runtime.join("trees")).unwrap(), table);
    assert_eq!(
        std::fs::read(rig.runtime.join("attachments")).unwrap(),
        file
    );
    assert_eq!(rig.core.table.find(&digest(&unnumbered)), None);
    let mut listed: Vec<(String, String)> = rig
        .core
        .attachments()
        .into_iter()
        .map(|(tree, run)| (tree.to_string(), run))
        .collect();
    listed.sort();
    let mut expected = vec![
        (numbered.clone(), "run-0".to_owned()),
        (numbered, "run-early".to_owned()),
    ];
    expected.sort();
    assert_eq!(listed, expected);
}

/// Asserts that a restore with more pairs than the budget of the attachments makes every one of
/// them again and serves it, charging each whatever the budget and counting no refusal, that the
/// file keeps every pair, and that a new attachment is then refused with the account's numbers
/// until runs detach. Catches a start that leaves a run's attachment unserved for the bound.
#[test]
fn restart_replays_attachments_without_refusing() {
    let (rig, roots) = many("tfs-restore-most", 4);
    rig.core.state().attachments.set_most(2);
    rig.core.restore(saved(&roots), 2);
    let listed: Vec<String> = rig
        .core
        .attachments()
        .into_iter()
        .map(|(_, run)| run)
        .collect();
    assert_eq!(listed, ["run-0", "run-1", "run-2", "run-3"]);
    let text = std::fs::read_to_string(rig.runtime.join("attachments")).unwrap();
    assert_eq!(text.lines().count(), 4);
    let mut state = rig.core.state();
    let row = state.attachments.limits().row(Resource::Attachments);
    assert_eq!(
        (row.budget, row.held, row.in_use, row.refusals),
        (2, 4, 4, 0)
    );
    let new = state
        .attachments
        .add("run-new", u64::MAX, TreeDigest::of(b"new"));
    assert!(
        matches!(
            new,
            Err(Full(Refusal {
                held: 4,
                budget: 2,
                ..
            }))
        ),
        "{new:?}"
    );
}
