//! The checked-in pages of `crates/tierstore/docs/reference` are what the code gives
//! (`docs/design/generated-reference.md`): a page edited by hand, a change of the code a page
//! describes without the page written again, a page missing or one no longer made fails here.

use std::path::Path;

use tierstore_docgen::{OUT_DIR, Repo, WRITE_COMMAND, pages, stale};

/// Asserts that every page made from this repository equals the checked-in one, and that the
/// directory holds no other page.
#[test]
fn the_checked_in_pages_are_what_the_code_gives() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let made = pages(&Repo::new(&root)).expect("the pages of this repository");
    let stale = stale(&root.join(OUT_DIR), &made).expect("the checked-in pages");
    assert!(
        stale.is_empty(),
        "these pages of {OUT_DIR} differ from what the code gives: {stale:?}; run `{WRITE_COMMAND}`"
    );
}
