//! Files held open: read again as their own bytes, or said not to be.

use tierstore_testkit::dir::TestDir;

use super::*;

/// Asserts that a held file reads as its own bytes through its descriptor, again and again; that
/// one whose bytes changed under it, or that is a directory, is named with what is wrong; and that
/// a file that is not there is not held.
#[test]
fn a_held_file_is_read_again_through_its_descriptor() {
    let scratch = TestDir::under(std::env::temp_dir(), "blackbox-held");
    let tree = Tree::new("held", 2, 16).unwrap();
    let at = scratch.path().join("t");
    tree.lay_out(&at);
    let held = vec![open(&at, &tree).unwrap(), open(&at, &tree).unwrap()];
    assert_eq!(reread(&held), Vec::<String>::new());
    assert_eq!(reread(&held), Vec::<String>::new());
    let (first, _) = tree.first_file();
    let path = at.join(first);
    std::fs::write(&path, b"other").unwrap();
    assert_eq!(
        reread(&held[..1]),
        [format!(
            "the held {}: 5 bytes that are not its own",
            path.display()
        )]
    );
    let gone = scratch.path().join("gone");
    let said = open(&gone, &tree).unwrap_err();
    assert!(
        said.starts_with(&format!("{}: ", gone.join(first).display())),
        "{said}"
    );
    let dir = Held {
        path: at.clone(),
        file: std::fs::File::open(&at).unwrap(),
        sha256: TreeDigest::of(b""),
    };
    let said = reread(&[dir]);
    assert_eq!(
        said,
        [format!(
            "the held {}: Is a directory (os error 21)",
            at.display()
        )]
    );
}

/// Asserts that the limit of open files is raised to its hard limit.
#[test]
fn the_limit_of_open_files_is_raised_to_its_hard_limit() {
    open_files_to_hard_limit().unwrap();
    let now = getrlimit(Resource::Nofile);
    assert_eq!(now.current, now.maximum);
}
