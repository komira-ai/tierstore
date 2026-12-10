//! The attachments: what a run holds, what its opens failed on, and the file.

use tierstore_limits::{Refusal, Resource, Why};
use tierstore_testkit::dir::TestDir;

use super::{Attachments, FILE, Failure, Full, MAX_RUN, MOST_FAILURES, is_run};
use crate::tree_manifest::TreeDigest;

fn tree(seed: &[u8]) -> TreeDigest {
    TreeDigest::of(seed)
}

/// What an attach is refused with when the `n` slots of the attachments are all held.
fn full(n: u64) -> Full {
    Full(Refusal {
        resource: Resource::Attachments,
        budget: n,
        held: n,
        needed: 1,
        in_use: n,
        why: Why::Full,
    })
}

fn failure(path: &str) -> Failure {
    Failure {
        path: path.to_owned(),
        digest: "d".repeat(64),
        reason: "upstream 404".to_owned(),
    }
}

/// Asserts that a run name is one word of visible ASCII of at most 128 bytes.
#[test]
fn a_run_is_one_visible_word_of_at_most_128_bytes() {
    assert!(is_run("run-1"));
    assert!(is_run(&"r".repeat(MAX_RUN)));
    assert!(!is_run(""));
    assert!(!is_run(&"r".repeat(MAX_RUN + 1)));
    assert!(!is_run("two words"));
    assert!(!is_run("tab\tbed"));
    assert!(!is_run("caf\u{e9}"));
}

/// Asserts that two attaches of one tree for one run are one attachment, that a tree is attached
/// while any run has it, and that removing a run gives its trees and says so for a run that has
/// none.
#[test]
fn a_tree_is_attached_while_any_run_has_it_and_a_run_attaches_it_once() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach");
    let mut attachments = Attachments::new(dir.path());
    let _ = attachments.add("one", 1, tree(b"a"));
    let _ = attachments.add("one", 1, tree(b"a"));
    let _ = attachments.add("two", 1, tree(b"a"));
    let _ = attachments.add("two", 2, tree(b"b"));
    assert_eq!(attachments.runs(), ["one", "two"]);
    assert_eq!(attachments.listing().len(), 3);
    assert!(attachments.is_attached(1));
    assert!(!attachments.is_attached(3));
    let gone = attachments.remove("one").unwrap();
    assert_eq!(gone.len(), 1);
    assert_eq!((gone[0].0, gone[0].1), (1, tree(b"a")));
    assert!(attachments.is_attached(1));
    assert!(attachments.remove("one").is_none());
    let _ = attachments.remove("two").unwrap();
    assert!(!attachments.is_attached(1));
    assert!(attachments.runs().is_empty());
}

/// Asserts that the trees attached are listed by digest once each, whichever runs have them.
#[test]
fn the_trees_attached_are_listed_once_each() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-trees");
    let mut attachments = Attachments::new(dir.path());
    assert!(attachments.trees().is_empty());
    let _ = attachments.add("one", 1, tree(b"a"));
    let _ = attachments.add("two", 1, tree(b"a"));
    let _ = attachments.add("two", 2, tree(b"b"));
    let mut want = vec![tree(b"a"), tree(b"b")];
    want.sort_by_key(ToString::to_string);
    assert_eq!(attachments.trees(), want);
}

/// Asserts that a failure is recorded on every run that has the tree, once for a path however many
/// times it fails, and is given with the attachment when the run is removed, and not on a run that
/// does not have the tree.
#[test]
fn a_failure_is_recorded_for_every_run_of_the_tree_once_per_path() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-fail");
    let mut attachments = Attachments::new(dir.path());
    let _ = attachments.add("one", 1, tree(b"a"));
    let _ = attachments.add("two", 1, tree(b"a"));
    let _ = attachments.add("three", 2, tree(b"b"));
    attachments.fail(1, &failure("/bin/cc"));
    attachments.fail(1, &failure("/bin/cc"));
    attachments.fail(1, &failure("/bin/ar"));
    let one = attachments.remove("one").unwrap();
    let paths: Vec<&str> = one[0].2.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["/bin/ar", "/bin/cc"]);
    assert_eq!(attachments.remove("two").unwrap()[0].2.len(), 2);
    assert!(attachments.remove("three").unwrap()[0].2.is_empty());
}

/// Asserts that the file holds one line for each attachment, and reads back as the same pairs; a
/// line that is not a digest and a run is passed over; and a directory with no file has none.
#[test]
fn the_file_keeps_the_attachments_and_passes_over_bad_lines() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-file");
    assert!(Attachments::saved(dir.path()).unwrap().is_empty());
    let mut attachments = Attachments::new(dir.path());
    let _ = attachments.add("run-b", 2, tree(b"b"));
    let _ = attachments.add("run-a", 1, tree(b"a"));
    attachments.snapshot().write().unwrap();
    let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
    assert_eq!(text.lines().count(), 2);
    assert!(!dir.path().join("attachments.new").exists());
    let saved = Attachments::saved(dir.path()).unwrap();
    assert_eq!(saved, attachments.listing());
    let junk = format!(
        "{text}nonsense\n{} \n{} two words\nnot-a-digest run\n",
        tree(b"x"),
        tree(b"y")
    );
    std::fs::write(dir.path().join(FILE), junk).unwrap();
    let saved = Attachments::saved(dir.path()).unwrap();
    assert_eq!(saved, attachments.listing());
}

/// Asserts that a file that cannot be read is an error and a file that cannot be written is too.
#[test]
fn a_file_that_cannot_be_read_or_written_is_an_error() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-err");
    std::fs::create_dir(dir.path().join(FILE)).unwrap();
    assert!(Attachments::saved(dir.path()).is_err());
    let missing = dir.path().join("none");
    assert!(Attachments::new(&missing).snapshot().write().is_err());
    std::fs::write(dir.path().join("attachments.new"), "").unwrap();
    std::fs::create_dir(missing.clone()).unwrap();
    std::fs::create_dir(missing.join(FILE)).unwrap();
    // A rename of a file over a directory fails.
    assert!(Attachments::new(&missing).snapshot().write().is_err());
}

/// Asserts that a failure of a tree no run has is recorded on its implicit attachment, which
/// gives it back by path when it ends, once: a second end gives none.
#[test]
fn a_failure_is_recorded_on_the_implicit_attachment_of_a_tree_no_run_has() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-imp-fail");
    let mut attachments = Attachments::new(dir.path());
    attachments.add_implicit(1, tree(b"a"));
    attachments.fail(1, &failure("/bin/cc"));
    attachments.fail(1, &failure("/bin/ar"));
    let got = attachments.remove_implicit(1);
    let paths: Vec<&str> = got.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["/bin/ar", "/bin/cc"]);
    assert_eq!(got[1], failure("/bin/cc"));
    assert!(attachments.remove_implicit(1).is_empty());
    assert!(attachments.implicit().is_empty());
}

/// Asserts that a failure of a tree a run and a lookup both have is recorded on both, and that
/// ending one leaves the other's record.
#[test]
fn a_failure_is_recorded_on_the_run_and_the_implicit_attachment_alike() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-both-fail");
    let mut attachments = Attachments::new(dir.path());
    let _ = attachments.add("one", 1, tree(b"a"));
    attachments.add_implicit(1, tree(b"a"));
    attachments.fail(1, &failure("/bin/cc"));
    let implicit = attachments.remove_implicit(1);
    assert_eq!(implicit, vec![failure("/bin/cc")]);
    let one = attachments.remove("one").unwrap();
    assert_eq!(one[0].2, vec![failure("/bin/cc")]);
}

/// Asserts that a second failure of one path replaces the first on the implicit attachment: one
/// record per path, the later reason.
#[test]
fn a_second_failure_of_a_path_replaces_the_first_on_the_implicit_attachment() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-imp-twice");
    let mut attachments = Attachments::new(dir.path());
    attachments.add_implicit(1, tree(b"a"));
    attachments.fail(1, &failure("/bin/cc"));
    let mut later = failure("/bin/cc");
    later.reason = "mismatch".to_owned();
    attachments.fail(1, &later);
    assert_eq!(attachments.remove_implicit(1), vec![later]);
}

/// Asserts that attaching implicitly a tree that is already attached implicitly keeps its
/// failures, and that a failure of a tree with no attachment records nothing.
#[test]
fn an_implicit_attach_again_keeps_the_failures_and_an_unattached_tree_records_none() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-imp-keep");
    let mut attachments = Attachments::new(dir.path());
    attachments.add_implicit(1, tree(b"a"));
    attachments.fail(1, &failure("/bin/cc"));
    attachments.add_implicit(1, tree(b"a"));
    attachments.fail(2, &failure("/bin/ar"));
    assert_eq!(attachments.implicit().len(), 1);
    assert_eq!(attachments.remove_implicit(1), vec![failure("/bin/cc")]);
    assert!(attachments.remove_implicit(2).is_empty());
    attachments.add_implicit(1, tree(b"a"));
    assert!(attachments.remove_implicit(1).is_empty());
}

/// Asserts that each attachment of a tree (three runs and a lookup) keeps the first `MOST_FAILURES`
/// failures by path and no more, that every failure of a new path past that is counted once for
/// each attachment that did not keep it, that a path kept is still replaced, and that what a
/// run's removal gives is at most `MOST_FAILURES`.
#[test]
fn an_attachment_keeps_the_first_failures_and_counts_the_rest() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-cap");
    let mut attachments = Attachments::new(dir.path());
    for run in ["one", "two", "three"] {
        let _ = attachments.add(run, 1, tree(b"a"));
    }
    attachments.add_implicit(1, tree(b"a"));
    let extra = 5;
    let mut omitted = 0;
    for at in 0..MOST_FAILURES + extra {
        omitted += attachments.fail(1, &failure(&format!("/f/{at:05}")));
        assert_eq!(
            attachments.most_failures_held(),
            (at + 1).min(MOST_FAILURES)
        );
    }
    assert_eq!(omitted, 4 * extra as u64);
    assert_eq!(attachments.omitted(), 4 * extra as u64);
    let mut again = failure("/f/00000");
    again.reason = "later".to_owned();
    assert_eq!(attachments.fail(1, &again), 0);
    assert_eq!(attachments.omitted(), 4 * extra as u64);
    let one = attachments.remove("one").unwrap();
    assert_eq!(one[0].2.len(), MOST_FAILURES);
    assert_eq!(one[0].2[0].reason, "later");
    assert_eq!(
        one[0].2.last().unwrap().path,
        format!("/f/{:05}", MOST_FAILURES - 1)
    );
    assert_eq!(attachments.remove_implicit(1).len(), MOST_FAILURES);
}

/// Asserts that the failures of a tree are kept once however many runs attach it: 51 runs and a
/// lookup hold one map of `MOST_FAILURES` entries, not 52, a run attached after some failures
/// answers only the ones recorded after it, and the map goes with the last attachment.
#[test]
fn the_failures_of_a_tree_are_kept_once_for_all_its_attachments() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-shared");
    let mut attachments = Attachments::new(dir.path());
    let runs: Vec<String> = (0..51).map(|at| format!("run-{at}")).collect();
    for run in &runs {
        let _ = attachments.add(run, 1, tree(b"a")).unwrap();
    }
    attachments.add_implicit(1, tree(b"a"));
    for at in 0..MOST_FAILURES {
        let _ = attachments.fail(1, &failure(&format!("/f/{at:05}")));
    }
    assert_eq!(attachments.failures_kept(), MOST_FAILURES);
    let _ = attachments.add("late", 1, tree(b"a")).unwrap();
    let _ = attachments.fail(1, &failure("/f/00000"));
    assert_eq!(attachments.failures_kept(), MOST_FAILURES);
    let late = attachments.remove("late").unwrap();
    assert_eq!(late[0].2, vec![failure("/f/00000")]);
    for run in &runs {
        let got = attachments.remove(run).unwrap();
        assert_eq!(got[0].2.len(), MOST_FAILURES);
        assert_eq!(got[0].2[1], failure("/f/00001"));
    }
    assert_eq!(attachments.failures_kept(), MOST_FAILURES);
    assert_eq!(attachments.remove_implicit(1).len(), MOST_FAILURES);
    assert_eq!(attachments.failures_kept(), 0);
}

/// Asserts that a full tree drops the failures that no attachment answers before it refuses a new
/// one: a run attached after the map filled keeps the failure it records once the older run is
/// gone, and a failure that an attachment still answers is counted once for each attachment.
#[test]
fn a_full_tree_drops_the_failures_no_attachment_answers_before_it_counts_one_not_kept() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-pruned");
    let mut attachments = Attachments::new(dir.path());
    let _ = attachments.add("old", 1, tree(b"a")).unwrap();
    for at in 0..MOST_FAILURES {
        let _ = attachments.fail(1, &failure(&format!("/f/{at:05}")));
    }
    assert_eq!(attachments.fail(1, &failure("/f/past")), 1);
    let _ = attachments.add("new", 1, tree(b"a")).unwrap();
    // The old run's attachment still answers every failure there is: nothing may be dropped.
    assert_eq!(attachments.fail(1, &failure("/f/past")), 2);
    assert_eq!(attachments.omitted(), 3);
    let old = attachments.remove("old").unwrap();
    assert_eq!(old[0].2.len(), MOST_FAILURES);
    // Now only the new run answers: the failures before it are dropped to make room.
    assert_eq!(attachments.fail(1, &failure("/f/after")), 0);
    assert_eq!(attachments.failures_kept(), 1);
    let new = attachments.remove("new").unwrap();
    assert_eq!(new[0].2, vec![failure("/f/after")]);
}

/// Asserts that a run's new attachment past the most attachments is refused and counted and
/// changes nothing; that an attachment the run has already is answered at the most, as is every
/// attach once room is made; and that the attachments of lookups are not counted.
#[test]
fn an_attachment_past_the_most_is_refused_and_one_the_run_has_is_not() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-most");
    let mut attachments = Attachments::new(dir.path());
    attachments.set_most(3);
    assert_eq!(attachments.add("one", 1, tree(b"a")), Ok(true));
    assert_eq!(attachments.add("one", 2, tree(b"b")), Ok(true));
    assert_eq!(attachments.add("two", 1, tree(b"a")), Ok(true));
    assert_eq!(attachments.count(), 3);
    assert_eq!(attachments.add("one", 1, tree(b"a")), Ok(false));
    assert_eq!(attachments.add("two", 1, tree(b"a")), Ok(false));
    assert_eq!(attachments.refused(), 0);
    assert_eq!(attachments.add("two", 3, tree(b"c")), Err(full(3)));
    assert_eq!(attachments.add("three", 1, tree(b"a")), Err(full(3)));
    assert_eq!(attachments.refused(), 2);
    assert_eq!(attachments.count(), 3);
    assert_eq!(attachments.runs(), ["one", "two"]);
    attachments.add_implicit(9, tree(b"i"));
    assert_eq!(attachments.count(), 3);
    assert!(attachments.remove("two").is_some());
    assert_eq!(attachments.add("three", 1, tree(b"a")), Ok(true));
    assert_eq!(attachments.count(), 3);
    attachments.remove_one("one", 2);
    assert_eq!(attachments.add("two", 3, tree(b"c")), Ok(true));
    assert_eq!(attachments.refused(), 2);
}
