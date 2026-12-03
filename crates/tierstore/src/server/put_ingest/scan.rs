//! A whole look at the put root: every put directory under it ([`Layout`]), with the time each was
//! last changed, the committed files directly in it and the digests its `.part` names declare. Only
//! the directories that lead to a prefix and the put directories are walked, never a link to one,
//! and only the files directly in a put directory are looked at. It reads the disk: it runs on a
//! blocking thread.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::names::{Layout, Name, is_component, name_of};
use crate::TreeDigest;
use crate::server::treefs::PutDir;

/// What a whole scan found: every put directory, and what it holds.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Found {
    pub(super) dirs: BTreeMap<PutDir, Listed>,
}

/// What a put directory holds.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Listed {
    /// When the directory was last changed, in milliseconds since the epoch.
    pub(super) changed: u64,
    /// Its committed files, by name.
    pub(super) committed: Vec<String>,
    /// The digests its `.part` names declare: the committed name each is for, and the digest.
    pub(super) declared: Vec<(String, TreeDigest)>,
}

/// The entries of a directory whose names may be components: its directories and its regular
/// files, each sorted.
#[derive(Default)]
struct Entries {
    dirs: Vec<String>,
    files: Vec<String>,
}

/// The entries of `dir`; none if it cannot be read.
fn entries(dir: &Path) -> Option<Entries> {
    let mut found = Entries::default();
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_component(&name) {
            continue;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => found.dirs.push(name),
            Ok(kind) if kind.is_file() => found.files.push(name),
            _ => {}
        }
    }
    found.dirs.sort();
    found.files.sort();
    Some(found)
}

/// The milliseconds since the epoch of `time`, zero before it.
fn millis(time: std::time::SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

/// When the directory at `dir` was last changed, in milliseconds since the epoch.
fn changed(dir: &Path) -> Option<u64> {
    let meta = fs::symlink_metadata(dir).ok()?;
    Some(millis(meta.modified().ok()?))
}

/// What the files `files` of a put directory changed at `changed` say.
fn listed(changed: u64, files: Vec<String>) -> Listed {
    let mut listed = Listed {
        changed,
        ..Listed::default()
    };
    for name in files {
        match name_of(&name) {
            Name::Part => {}
            Name::Declares { name, sha256 } => listed.declared.push((name, sha256)),
            Name::Committed => listed.committed.push(name),
        }
    }
    listed.declared.sort_by(|a, b| a.0.cmp(&b.0));
    listed
}

/// Walks the directory `rel` under `root` (one that is watched), adding the put directories in and
/// under it to `found`.
fn walk(root: &Path, rel: &Path, layout: &Layout, found: &mut Found) {
    let path = root.join(rel);
    // Taken before the listing: a name made in the directory while it is listed makes it newer.
    // None when the directory went since it was listed.
    let Some(when) = changed(&path) else {
        return;
    };
    let Some(entries) = entries(&path) else {
        return;
    };
    if let Some(dir) = layout.dir(rel) {
        let _ = found.dirs.insert(dir, listed(when, entries.files));
    }
    for name in entries.dirs {
        let child = rel.join(name);
        if layout.watched(&child) {
            walk(root, &child, layout, found);
        }
    }
}

/// Every put directory under `root` that `layout` makes, and what each holds.
pub(super) fn scan(root: &Path, layout: &Layout) -> Found {
    let mut found = Found::default();
    walk(root, Path::new(""), layout, &mut found);
    found
}
