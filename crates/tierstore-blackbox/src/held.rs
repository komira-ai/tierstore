//! Files of the mount held open, as a job's process holds its input: each opened once, and read
//! again through its descriptor while the case does things to the node.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use tierstore::TreeDigest;

use crate::tree::Tree;

/// A file held open, and the SHA-256 its bytes have.
#[derive(Debug)]
pub(crate) struct Held {
    path: PathBuf,
    file: std::fs::File,
    sha256: TreeDigest,
}

/// Opens the first file of `tree` at `at`.
///
/// # Errors
/// The file cannot be opened.
pub(crate) fn open(at: &Path, tree: &Tree) -> Result<Held, String> {
    let (file, sha256) = tree.first_file();
    let path = at.join(file);
    let opened = std::fs::File::open(&path).map_err(|why| format!("{}: {why}", path.display()))?;
    Ok(Held {
        path,
        file: opened,
        sha256,
    })
}

/// Reads each of `held` again from its start: a line for each that is not its own bytes or cannot
/// be read.
pub(crate) fn reread(held: &[Held]) -> Vec<String> {
    held.iter()
        .filter_map(|held| {
            let mut file = &held.file;
            let mut bytes = Vec::new();
            let read = file
                .seek(SeekFrom::Start(0))
                .and_then(|_| file.read_to_end(&mut bytes));
            match read {
                Err(why) => Some(format!("the held {}: {why}", held.path.display())),
                Ok(_) if TreeDigest::of(&bytes) != held.sha256 => Some(format!(
                    "the held {}: {} bytes that are not its own",
                    held.path.display(),
                    bytes.len()
                )),
                Ok(_) => None,
            }
        })
        .collect()
}

/// Raises this process's limit of open files to its hard limit, so that a case may hold as many
/// files as a node has placements.
///
/// # Errors
/// The limit cannot be set.
pub(crate) fn open_files_to_hard_limit() -> Result<(), String> {
    let now = getrlimit(Resource::Nofile);
    setrlimit(
        Resource::Nofile,
        Rlimit {
            current: now.maximum,
            maximum: now.maximum,
        },
    )
    .map_err(|why| format!("the limit of open files: {why}"))
}

#[cfg(test)]
#[path = "held_tests.rs"]
mod tests;
