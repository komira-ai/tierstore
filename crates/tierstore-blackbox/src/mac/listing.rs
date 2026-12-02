//! What the listing of the mounts (`/sbin/mount`, no arguments) says is mounted at the mount
//! point: the lines with ` on <mount point> (`, the point as written or as it resolves (`mount`
//! prints the resolved path), read as tierstore's own watch reads its line
//! (`treefs/nfs/mount.rs`, `listed_at_point`): tierstore's mount is the export of its loopback
//! NFS front, `127.0.0.1:/ on <mount point> (nfs, ...)`.
//!
//! The watch reads the first such line; a check that put another file system over tierstore's
//! mount would see the two, and tierstore would see only its own below it, so two lines are
//! named as such and are no state the check waits for.

use std::path::Path;

/// What is mounted at the mount point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum At {
    /// Nothing.
    Nothing,
    /// tierstore's mount, alone.
    Ours,
    /// Another file system, alone: its line.
    Other(String),
    /// More than one file system, one over the other: their lines.
    Stacked(Vec<String>),
}

impl std::fmt::Display for At {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Nothing => f.write_str("nothing is mounted there"),
            Self::Ours => f.write_str("tierstore's mount"),
            Self::Other(line) => write!(f, "another file system: {line}"),
            Self::Stacked(lines) => write!(f, "{} file systems: {}", lines.len(), lines.join("; ")),
        }
    }
}

/// What `listing` says is mounted at `point`, which resolves to `resolved`.
pub(crate) fn at(listing: &str, point: &Path, resolved: &Path) -> At {
    let marks = [
        format!(" on {} (", point.display()),
        format!(" on {} (", resolved.display()),
    ];
    let lines: Vec<String> = listing
        .lines()
        .filter(|line| marks.iter().any(|mark| line.contains(mark.as_str())))
        .map(str::to_owned)
        .collect();
    match lines.as_slice() {
        [] => At::Nothing,
        [line] if line.starts_with("127.0.0.1:/ on ") && line.contains(" (nfs") => At::Ours,
        [line] => At::Other(line.clone()),
        _ => At::Stacked(lines),
    }
}

#[cfg(test)]
#[path = "listing_tests.rs"]
mod tests;
