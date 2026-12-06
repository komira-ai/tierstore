//! The whole scan of a put root: the put directories it finds under the prefixes, at every depth,
//! with their changed times, the committed and declared names of each, and what it leaves out
//! (`.part` names, names that are not components, links, directories under no prefix, a
//! directory that cannot be read).

use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::UNIX_EPOCH;

use tierstore_testkit::dir::TestDir;

use super::names::Layout;
use super::scan::{Found, scan};
use super::testing::{cas_b, put_dir, sha};
use crate::server::treefs::PutDir;

/// The scratch directory of a test, with the prefix's directory `cas/b` made in it.
fn root(name: &str) -> TestDir {
    let dir = TestDir::under(std::env::temp_dir(), name);
    std::fs::create_dir_all(dir.path().join("cas/b")).unwrap();
    dir
}

/// The layout of the prefix `cas/b/`.
fn layout() -> Layout {
    Layout::new(&cas_b())
}

/// The changed time of `path` as the file system gives it, in milliseconds since the epoch.
fn mtime(path: &Path) -> u64 {
    let since = std::fs::symlink_metadata(path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap();
    u64::try_from(since.as_millis()).unwrap()
}

/// The paths of the put directories `found` holds, in order.
fn paths(found: &Found) -> Vec<&str> {
    found.dirs.keys().map(PutDir::as_str).collect()
}

/// Asserts that a root that is not there, a root with no `cas/b` directory, and one whose `cas/b`
/// is empty scan to nothing but, in the last, `cas/b` itself, with nothing in it.
#[test]
fn a_root_without_put_directories_scans_to_nothing() {
    let dir = TestDir::under(std::env::temp_dir(), "scan-no-dirs");
    assert_eq!(
        scan(&dir.path().join("missing"), &layout()),
        Found::default()
    );
    assert_eq!(scan(dir.path(), &layout()), Found::default());
    std::fs::create_dir_all(dir.path().join("cas/b")).unwrap();
    let found = scan(dir.path(), &layout());
    assert_eq!(paths(&found), ["cas/b"]);
    let listed = &found.dirs[&put_dir("cas/b")];
    assert!(listed.committed.is_empty() && listed.declared.is_empty());
}

/// Asserts that every put directory is found at every depth (the prefix's own directory, a build's,
/// a job's and one below a job's), each with the changed time of the directory itself, sorted by
/// its path, and that a directory on the way to the prefix (`cas`) is not one.
#[test]
fn put_directories_are_found_at_every_depth_with_their_changed_times() {
    let dir = root("scan-depths");
    let base = dir.path().join("cas/b");
    std::fs::create_dir_all(base.join("b2/n1")).unwrap();
    std::fs::create_dir_all(base.join("b1/n2")).unwrap();
    std::fs::create_dir_all(base.join("b1/n1/sub/more")).unwrap();
    std::fs::create_dir_all(base.join("empty")).unwrap();
    let found = scan(dir.path(), &layout());
    assert_eq!(
        paths(&found),
        [
            "cas/b",
            "cas/b/b1",
            "cas/b/b1/n1",
            "cas/b/b1/n1/sub",
            "cas/b/b1/n1/sub/more",
            "cas/b/b1/n2",
            "cas/b/b2",
            "cas/b/b2/n1",
            "cas/b/empty",
        ]
    );
    for (put, listed) in &found.dirs {
        assert_eq!(listed.changed, mtime(&dir.path().join(put.as_str())));
    }
}

/// Asserts that, under the prefix `data/in/`, the directories of that prefix are found at any
/// depth, and that `cas/b`, under no prefix of the layout, is not walked though it holds files.
#[test]
fn only_the_directories_under_the_configured_prefixes_are_walked() {
    let dir = root("scan-prefixes");
    std::fs::create_dir_all(dir.path().join("cas/b/b1/n1")).unwrap();
    std::fs::write(dir.path().join("cas/b/b1/n1/pack"), b"x").unwrap();
    std::fs::create_dir_all(dir.path().join("data/in/x/y/z")).unwrap();
    std::fs::write(dir.path().join("data/in/x/y/z/pack"), b"x").unwrap();
    std::fs::create_dir_all(dir.path().join("data/inx/y")).unwrap();
    let found = scan(dir.path(), &Layout::new(&["data/in/".to_owned()]));
    assert_eq!(
        paths(&found),
        ["data/in", "data/in/x", "data/in/x/y", "data/in/x/y/z"]
    );
    let deepest = PutDir::new("data/in/x/y/z", &["data/in/".to_owned()]).unwrap();
    assert_eq!(found.dirs[&deepest].committed, ["pack"]);
}

/// Asserts that a put directory's committed names and declared digests are listed sorted, that a
/// plain `.part` name is left out, and that a declaration is listed with the name it is for.
#[test]
fn committed_and_declared_names_are_sorted_and_part_names_are_ignored() {
    let dir = root("scan-names");
    let job = dir.path().join("cas/b/b1/n1");
    std::fs::create_dir_all(&job).unwrap();
    let (a, b) = (sha(b"a"), sha(b"b"));
    for name in [
        "zeta".to_owned(),
        "alpha".to_owned(),
        "pack.part".to_owned(),
        format!("zed.sha256-{b}.part"),
        format!("ace.sha256-{a}.part"),
    ] {
        std::fs::write(job.join(name), b"x").unwrap();
    }
    let found = scan(dir.path(), &layout());
    let listed = &found.dirs[&put_dir("cas/b/b1/n1")];
    assert_eq!(listed.committed, ["alpha", "zeta"]);
    assert_eq!(
        listed.declared,
        [("ace".to_owned(), a), ("zed".to_owned(), b)]
    );
}

/// Asserts that a file whose name is not a component (it has white space) and a file whose name
/// is not UTF-8 are not listed, and that a directory of such a name is not walked.
#[test]
fn names_that_are_not_components_are_ignored() {
    let dir = root("scan-bad-names");
    let base = dir.path().join("cas/b");
    let job = base.join("b1/n1");
    std::fs::create_dir_all(&job).unwrap();
    std::fs::create_dir_all(base.join("b 2/n1")).unwrap();
    std::fs::create_dir_all(base.join("b1/n 2")).unwrap();
    std::fs::write(job.join("has space"), b"x").unwrap();
    std::fs::write(job.join("fine"), b"x").unwrap();
    // APFS refuses a name that is not UTF-8 (EILSEQ), so on macOS there is none to pass over.
    let raw = std::ffi::OsStr::from_bytes(b"bad-\xff-name");
    if std::fs::write(job.join(raw), b"x").is_ok() {
        std::fs::create_dir_all(base.join(raw)).unwrap();
    }
    let found = scan(dir.path(), &layout());
    assert_eq!(paths(&found), ["cas/b", "cas/b/b1", "cas/b/b1/n1"]);
    assert_eq!(found.dirs[&put_dir("cas/b/b1/n1")].committed, ["fine"]);
}

/// Asserts that a symbolic link to a directory is not walked, at any depth, and that a link to a
/// file is not listed as committed.
#[test]
fn links_are_not_walked_or_listed() {
    let dir = root("scan-links");
    let base = dir.path().join("cas/b");
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir_all(elsewhere.join("n9")).unwrap();
    let job = base.join("b1/n1");
    std::fs::create_dir_all(&job).unwrap();
    std::os::unix::fs::symlink(&elsewhere, base.join("linked")).unwrap();
    std::os::unix::fs::symlink(elsewhere.join("n9"), base.join("b1/linked")).unwrap();
    std::fs::write(elsewhere.join("target"), b"x").unwrap();
    std::os::unix::fs::symlink(elsewhere.join("target"), job.join("link")).unwrap();
    std::fs::write(job.join("real"), b"x").unwrap();
    let found = scan(dir.path(), &layout());
    assert_eq!(paths(&found), ["cas/b", "cas/b/b1", "cas/b/b1/n1"]);
    assert_eq!(found.dirs[&put_dir("cas/b/b1/n1")].committed, ["real"]);
}

/// Asserts that a put directory that cannot be read is left out (and the rest is found), and that
/// an unreadable `cas` finds nothing. Skipped, with its reason printed, where the directory can be
/// read anyway (a process that is root).
#[test]
#[expect(
    clippy::disallowed_macros,
    reason = "a skipped test says why on standard error (AGENTS.md T12)"
)]
fn an_unreadable_directory_is_left_out() {
    let dir = root("scan-unreadable");
    let base = dir.path().join("cas/b");
    std::fs::create_dir_all(base.join("b1/open")).unwrap();
    let shut = base.join("b1/shut");
    std::fs::create_dir_all(shut.join("inner")).unwrap();
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o0)).unwrap();
    if std::fs::read_dir(&shut).is_ok() {
        eprintln!("skipped: a directory of mode 000 can be read by this process");
    } else {
        let found = scan(dir.path(), &layout());
        assert_eq!(paths(&found), ["cas/b", "cas/b/b1", "cas/b/b1/open"]);
    }
    std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cas = dir.path().join("cas");
    std::fs::set_permissions(&cas, std::fs::Permissions::from_mode(0o0)).unwrap();
    if std::fs::read_dir(&cas).is_ok() {
        eprintln!("skipped: a directory of mode 000 can be read by this process");
    } else {
        assert_eq!(scan(dir.path(), &layout()), Found::default());
    }
    std::fs::set_permissions(&cas, std::fs::Permissions::from_mode(0o755)).unwrap();
}
