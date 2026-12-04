//! The generated reference is a build output, never source: the pages are made from this
//! repository, and none of them is checked in at `crates/tierstore/docs/reference`, the directory
//! the program writes to when no `--out` is given.

use std::path::{Path, PathBuf};

use tierstore_docgen::{OUT_DIR, Repo, pages};
use tierstore_testkit::dir::TestDir;

/// The directory under `root` that the pages are written to by default, if it is there.
fn checked_in(root: &Path) -> Option<PathBuf> {
    let dir = root.join(OUT_DIR);
    dir.exists().then_some(dir)
}

/// Asserts that the pages are made from this repository and that the directory they would be
/// written to in the source tree does not exist. Catches a run of `--write` without `--out` whose
/// pages were committed (under Cargo, which sees the whole checkout).
#[test]
fn the_pages_are_made_and_none_is_checked_in() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let made = pages(&Repo::new(&root)).expect("the pages of this repository");
    assert!(!made.is_empty(), "no page is made");
    assert_eq!(
        checked_in(&root),
        None,
        "the generated reference is a build output, not source"
    );
}

/// Asserts that the check finds the directory of the pages when a tree has it, and nothing in a
/// tree without it.
#[test]
fn a_checked_in_reference_directory_is_found() {
    let dir = TestDir::under(std::env::temp_dir(), "docgen-checked-in");
    assert_eq!(checked_in(dir.path()), None);
    let out = dir.path().join(OUT_DIR);
    std::fs::create_dir_all(&out).expect("make the directory");
    std::fs::write(out.join("cli.md"), "# The command line\n").expect("write a page");
    assert_eq!(checked_in(dir.path()), Some(out));
}
