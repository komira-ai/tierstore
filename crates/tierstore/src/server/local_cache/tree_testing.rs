//! Fixtures of the tests of the local cache that look at the cache directory: where an entry is
//! kept, and a listing of the directory beside the read path of a build node.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::layout::data_path;
use super::testing::{Seen, tree};

/// The path of the file of the blob or object named by `sha256` under the cache directory `root`:
/// where the entry of that digest is kept.
pub(in crate::server) fn blob_path(root: &Path, sha256: &str) -> PathBuf {
    data_path(root, sha256)
}

/// [`tree`] without the directory of the read path of a build node, `packs-v2/`, and what is in
/// it: a start over an S3 cold store makes it and probes it (`InProcStore::new` makes a file there
/// and removes it), so it stands apart from the cache's own directories. A test that compares two
/// listings makes the directory before the first.
pub(in crate::server) fn tree_beside_read_path(root: &Path) -> BTreeMap<PathBuf, Seen> {
    let mut listing = tree(root);
    listing.retain(|below, _| !below.starts_with("packs-v2"));
    listing
}
