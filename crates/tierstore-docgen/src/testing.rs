//! Scratch repositories for the tests: a directory a test owns, with the files it is given.

use tierstore_testkit::dir::TestDir;

use crate::Repo;

/// A scratch directory named after `name`, holding `files` (path from its root, text), and the
/// repository whose root it is. The directory goes when the first of the two is dropped.
pub(crate) fn repo(name: &str, files: &[(&str, &str)]) -> (TestDir, Repo) {
    let dir = TestDir::under(std::env::temp_dir(), name);
    for (path, text) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().expect("a file has a directory")).expect("mkdir");
        std::fs::write(&path, text).expect("write");
    }
    let repo = Repo::new(dir.path());
    (dir, repo)
}

/// The root of this repository, two directories above this crate's.
pub(crate) fn root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
