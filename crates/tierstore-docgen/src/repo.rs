//! The repository the pages are made from: its files, by their path from its root.

use std::path::{Path, PathBuf};

use crate::Error;

/// A checkout of the repository (or, in a farm action, the files of it the test declares).
#[derive(Clone, Debug)]
pub struct Repo {
    root: PathBuf,
}

impl Repo {
    /// The repository whose root is `root`.
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }

    /// The path of `rel` (a path from the root, with `/`) on this system.
    pub(crate) fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// The text of the file `rel`.
    pub(crate) fn read(&self, rel: &str) -> Result<String, Error> {
        std::fs::read_to_string(self.path(rel)).map_err(|source| Error::Read {
            path: rel.to_owned(),
            source,
        })
    }

    /// Whether the file `rel` exists.
    pub(crate) fn has(&self, rel: &str) -> bool {
        self.path(rel).is_file()
    }

    /// The directories of `crates/` that hold a `Cargo.toml`: the members, by directory name, in
    /// order.
    pub(crate) fn members(&self) -> Result<Vec<String>, Error> {
        let read = |source| Error::Read {
            path: "crates".to_owned(),
            source,
        };
        let mut members = Vec::new();
        for entry in std::fs::read_dir(self.path("crates")).map_err(read)? {
            let name = entry.map_err(read)?.file_name();
            let name = name.to_string_lossy().into_owned();
            if self.has(&format!("crates/{name}/Cargo.toml")) {
                members.push(name);
            }
        }
        members.sort();
        Ok(members)
    }
}
