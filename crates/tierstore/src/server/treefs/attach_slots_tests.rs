//! The account of the attachments of runs: an attach past the budget is refused with the
//! account's numbers, one the run has already never is, every attachment of a run is in use and
//! an implicit one is not charged, and a start gives the attachments the process's manager.

use tierstore_limits::{Manager, Refusal, Resource, Row, Why};
use tierstore_testkit::dir::TestDir;

use super::{Attachments, Full};
use crate::tree_manifest::TreeDigest;

fn tree(seed: &[u8]) -> TreeDigest {
    TreeDigest::of(seed)
}

/// The numbers of the attachments' account of `attachments`.
fn account(attachments: &Attachments) -> Row {
    attachments.limits().row(Resource::Attachments)
}

/// Asserts that a run's new attachment when every slot is held is refused with the attachments'
/// budget, what they hold and what it needed, by exact equality of the refusal and its text,
/// counted by the account and by the attachments, and that an attach of a tree the run has is
/// answered at the bound and charged nothing. Catches a refusal that names only the bound, and an
/// attach again that is refused or charged twice.
#[test]
fn attachment_refusal_names_the_budget_and_an_existing_attachment_is_never_refused() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-slots-refused");
    let mut attachments = Attachments::new(dir.path());
    attachments.set_most(2);
    assert_eq!(attachments.add("one", 1, tree(b"a")), Ok(true));
    assert_eq!(attachments.add("two", 2, tree(b"b")), Ok(true));
    assert_eq!(attachments.add("one", 1, tree(b"a")), Ok(false));
    assert_eq!(account(&attachments).held, 2);
    let refused = attachments.add("three", 3, tree(b"c")).unwrap_err();
    let refusal = Refusal {
        resource: Resource::Attachments,
        budget: 2,
        held: 2,
        needed: 1,
        in_use: 2,
        why: Why::Full,
    };
    assert_eq!(refused, Full(refusal));
    assert_eq!(
        refusal.to_string(),
        "attachments: budget 2, held 2 (2 in use), needed 1: every item that holds it is in use"
    );
    let row = account(&attachments);
    assert_eq!((row.held, row.refusals), (2, 1));
    assert_eq!(attachments.refused(), 1);
    assert_eq!(attachments.most(), 2);
    assert_eq!(attachments.add("two", 2, tree(b"b")), Ok(false));
    assert_eq!(account(&attachments).refusals, 1);
    let file = dir.path().join("attachments");
    assert_eq!(
        format!("{attachments:?}"),
        format!("Attachments {{ file: {file:?}, runs: 2, refused: 1, .. }}")
    );
}

/// Asserts that every attachment of a run held is in use and counted once, an implicit attachment
/// (a lookup's) is not charged, and a detach of a run and of one of its trees give their slots
/// back. Catches an attachment counted held but not in use, or a slot kept past the detach.
#[test]
fn in_use_equals_held_for_attachments() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-slots-in-use");
    let mut attachments = Attachments::new(dir.path());
    let _ = attachments.add("one", 1, tree(b"a"));
    let _ = attachments.add("one", 2, tree(b"b"));
    let _ = attachments.add("two", 1, tree(b"a"));
    attachments.add_implicit(9, tree(b"i"));
    let row = account(&attachments);
    assert_eq!((row.held, row.in_use, row.unused), (3, 3, 0));
    assert_eq!(row.held, attachments.count() as u64);
    assert!(attachments.remove("one").is_some());
    attachments.remove_one("two", 1);
    let row = account(&attachments);
    assert_eq!((row.held, row.in_use, row.in_use_peak), (0, 0, 3));
}

/// Asserts that the attachments given a manager keep the bound of attachments the process derived
/// at start (a stand-in of 5, from the memory) as their budget, with its source, export the
/// account before any attachment, and charge it from then on up to that bound, the attach past it
/// refused, and that the manager the attachments had before keeps nothing of them. Catches a start
/// whose attachments are charged to a manager `/metricz` does not show, and a bound of the release
/// put in place of the process's.
#[test]
fn the_attachments_are_charged_to_the_manager_they_are_given() {
    let dir = TestDir::under(std::env::temp_dir(), "tfs-attach-slots-limits");
    let mut attachments = Attachments::new(dir.path());
    let before = attachments.limits().clone();
    let process = Manager::builder()
        .budget(Resource::Attachments, 5, "memory")
        .build();
    attachments.set_limits(process.clone());
    let row = process.row(Resource::Attachments);
    assert_eq!(
        (row.budget, row.held, row.source.as_str()),
        (5, 0, "memory")
    );
    assert!(
        process
            .snapshot()
            .rows
            .iter()
            .any(|row| row.resource == Resource::Attachments)
    );
    assert!(attachments.add_replayed("run", 1, tree(b"a")));
    assert!(!attachments.add_replayed("run", 1, tree(b"a")));
    assert_eq!(process.row(Resource::Attachments).held, 1);
    assert_eq!(before.row(Resource::Attachments).held, 0);
    for run in ["two", "three", "four", "five"] {
        assert_eq!(attachments.add(run, 1, tree(b"a")), Ok(true), "{run}");
    }
    assert!(matches!(
        attachments.add("six", 1, tree(b"a")),
        Err(Full(_))
    ));
    assert_eq!(process.row(Resource::Attachments).held, 5);
}
