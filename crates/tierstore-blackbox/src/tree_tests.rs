//! A tree as the rig writes it, and the check of a mount of it.

use tierstore::{TreeListV2, tree_list_digest};
use tierstore_testkit::dir::TestDir;

use super::*;

/// Asserts that a tree is held by its pack under [`PACK_PREFIX`], its version 2 list under the
/// key the list's bytes name, and the L2 sidecar of that id, in that order; that the list reads
/// as a version 2 list; that every file has bytes of its own; and that two trees of other names
/// have other packs and keys.
#[test]
fn a_tree_is_its_pack_its_list_under_its_key_and_its_sidecar() {
    let tree = Tree::new("one", 300, 16).unwrap();
    let objects = tree.objects();
    assert_eq!(objects.len(), 3);
    let (pack_key, pack) = &objects[0];
    assert_eq!(pack_key, &format!("{PACK_PREFIX}{}", TreeDigest::of(pack)));
    assert_eq!(pack.len(), 300 * 16);
    let (list_key, list) = &objects[1];
    assert_eq!(list_key, tree.key());
    assert_eq!(tree_list_digest(tree.key()), Some(TreeDigest::of(list)));
    assert!(TreeListV2::open(list).is_ok());
    let (side_key, side) = &objects[2];
    assert_eq!(side_key, &sidecar_key(TreeDigest::of(list).as_bytes()));
    assert!(!side.is_empty());
    assert_eq!(tree.files[0].path, "d0000/f0000000");
    assert_eq!(tree.files[299].path, "d0001/f0000299");
    let mut digests: Vec<_> = tree.files.iter().map(|f| f.sha256.to_string()).collect();
    digests.sort();
    digests.dedup();
    assert_eq!(digests.len(), 300);

    let other = Tree::new("two", 300, 16).unwrap();
    assert_ne!(other.key(), tree.key());
    assert_ne!(other.objects()[0].0, tree.objects()[0].0);
}

/// Asserts that a shape out of bounds is refused before anything is written: no file, more
/// than [`MOST_FILES`], and files too short to hold their number.
#[test]
fn a_shape_out_of_bounds_is_refused() {
    for (files, file_bytes) in [(0, 64), (MOST_FILES + 1, 64), (10, LEAST_FILE_BYTES - 1)] {
        let refused = Tree::new("t", files, file_bytes).unwrap_err();
        assert_eq!(
            refused.to_string(),
            format!(
                "a tree of {files} files of {file_bytes} bytes: 1 to {MOST_FILES} files of at least {LEAST_FILE_BYTES} bytes"
            )
        );
    }
    assert!(Tree::new("t", 1, LEAST_FILE_BYTES).is_ok());
}

/// Asserts that a mount that shows the tree as written passes the check.
#[test]
fn a_mount_of_the_tree_passes_the_check() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-tree-good");
    let tree = Tree::new("good", 5, 32).unwrap();
    tree.lay_out(dir.path());
    assert_eq!(tree.check(dir.path()), Ok(()));
}

/// Asserts that the check names what is wrong: a missing file, a file with other bytes of the
/// same length, a file cut short, a link to another target, a missing link, an empty file with
/// bytes, an empty file that is a directory, and a missing empty file.
#[test]
fn the_check_names_what_is_not_the_trees() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-tree-bad");
    let tree = Tree::new("bad", 3, 16).unwrap();
    let fresh = |name: &str| {
        let root = dir.path().join(name);
        tree.lay_out(&root);
        root
    };
    let first = "d0000/f0000000";

    let missing = fresh("missing");
    std::fs::remove_file(missing.join(first)).unwrap();
    let said = tree.check(&missing).unwrap_err();
    assert!(
        matches!(&said, TreeFault::Unreadable { path, .. } if path == first),
        "{said}"
    );

    let other = fresh("other");
    std::fs::write(other.join(first), [7u8; 16]).unwrap();
    let said = tree.check(&other).unwrap_err();
    assert!(matches!(said, TreeFault::Differs { .. }), "{said}");
    assert_eq!(
        said.to_string(),
        format!("{first}: 16 bytes that are not the tree's 16")
    );

    let short = fresh("short");
    std::fs::write(short.join("d0000/f0000002"), [0u8; 3]).unwrap();
    assert_eq!(
        tree.check(&short).unwrap_err().to_string(),
        "d0000/f0000002: 3 bytes that are not the tree's 16"
    );

    let linked = fresh("linked");
    std::fs::remove_file(linked.join(LINK)).unwrap();
    std::os::unix::fs::symlink("elsewhere", linked.join(LINK)).unwrap();
    assert_eq!(
        tree.check(&linked),
        Err(TreeFault::Differs {
            path: LINK.to_owned(),
            what: "a link to elsewhere".to_owned(),
        })
    );

    let unlinked = fresh("unlinked");
    std::fs::remove_file(unlinked.join(LINK)).unwrap();
    let said = tree.check(&unlinked).unwrap_err();
    assert!(
        matches!(&said, TreeFault::Unreadable { path, .. } if path == LINK),
        "{said}"
    );

    let full = fresh("full");
    std::fs::write(full.join(EMPTY), b"xy").unwrap();
    assert_eq!(
        tree.check(&full).unwrap_err().to_string(),
        format!("{EMPTY}: 2 bytes, not an empty file")
    );

    let dir_empty = fresh("dir-empty");
    std::fs::remove_file(dir_empty.join(EMPTY)).unwrap();
    std::fs::create_dir(dir_empty.join(EMPTY)).unwrap();
    let said = tree.check(&dir_empty).unwrap_err();
    assert!(matches!(said, TreeFault::Differs { .. }), "{said}");

    let no_empty = fresh("no-empty");
    std::fs::remove_file(no_empty.join(EMPTY)).unwrap();
    let said = tree.check(&no_empty).unwrap_err();
    assert!(
        matches!(&said, TreeFault::Unreadable { path, .. } if path == EMPTY),
        "{said}"
    );
}

/// Asserts that one file of the tree is read by its number, counted round and round: file 1 is
/// the second file, a number past the last is the first file again, a file that is missing is named,
/// and a file with other bytes is named with what it has, while the other files pass.
#[test]
fn one_file_is_read_by_its_number_round_and_round() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-tree-nth");
    let tree = Tree::new("nth", 3, 16).unwrap();
    tree.lay_out(dir.path());
    assert_eq!(tree.check_nth(dir.path(), 1), Ok(()));
    assert_eq!(tree.check_nth(dir.path(), 4), Ok(()));
    assert_eq!(tree.nth_path(1), "d0000/f0000001");
    assert_eq!(tree.nth_path(3), "d0000/f0000000");
    std::fs::write(dir.path().join("d0000/f0000001"), [7u8; 16]).unwrap();
    assert_eq!(tree.check_nth(dir.path(), 0), Ok(()));
    assert_eq!(
        tree.check_nth(dir.path(), 1).unwrap_err().to_string(),
        "d0000/f0000001: 16 bytes that are not the tree's 16"
    );
    assert_eq!(
        tree.check_nth(dir.path(), 4).unwrap_err().to_string(),
        "d0000/f0000001: 16 bytes that are not the tree's 16"
    );
    std::fs::remove_file(dir.path().join("d0000/f0000002")).unwrap();
    let said = tree.check_nth(dir.path(), 2).unwrap_err();
    assert!(
        matches!(&said, TreeFault::Unreadable { path, .. } if path == "d0000/f0000002"),
        "{said}"
    );
}

/// Asserts that a listing of a mount of the tree finds exactly its paths, and names a path the
/// listing lacks (a missing file, a missing directory, a root that is not there) and one it has
/// that the tree does not.
#[test]
fn the_listing_finds_exactly_the_trees_paths() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-tree-listing");
    let tree = Tree::new("listing", 300, 8).unwrap();
    let fresh = |name: &str| {
        let root = dir.path().join(name);
        tree.lay_out(&root);
        root
    };
    assert_eq!(tree.check_listing(&fresh("good")), Ok(()));

    let missing = fresh("missing");
    std::fs::remove_file(missing.join("d0001/f0000299")).unwrap();
    assert_eq!(
        tree.check_listing(&missing).unwrap_err().to_string(),
        "d0001/f0000299: not in the listing of its directory"
    );

    let no_dir = fresh("no-dir");
    std::fs::remove_dir_all(no_dir.join("d0001")).unwrap();
    assert_eq!(
        tree.check_listing(&no_dir).unwrap_err().to_string(),
        "d0001: not in the listing of its directory"
    );

    let extra = fresh("extra");
    std::fs::write(extra.join("d0000/stray"), b"x").unwrap();
    assert_eq!(
        tree.check_listing(&extra).unwrap_err(),
        TreeFault::Differs {
            path: "d0000/stray".to_owned(),
            what: "listed, and not in the tree".to_owned(),
        }
    );

    let said = tree.check_listing(&dir.path().join("none")).unwrap_err();
    assert!(
        matches!(&said, TreeFault::Unreadable { path, .. } if path == "/"),
        "{said}"
    );
}
