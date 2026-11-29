//! A whole look at the put root: every build's directory `cas/b/<build>` and every job's directory
//! `cas/b/<build>/<nonce>`, with the time each was last changed, and the committed files of a job's
//! directory and the digests its `.part` names declare. Only directories are walked, never a link
//! to one, and only the files directly in a job's directory are looked at. It reads the disk: it
//! runs on a blocking thread.
//!
//! What a scan holds is bounded ([`Bounds`]): at most `dirs` directories, and `names` names in all
//! and `per_job` of one job's directory. Past a bound it stops adding and says so in
//! [`Found::truncated`]; what it did not read is read by the scans after it (a directory is read
//! in the order the file system gives it, so a name left out is left out again until the names
//! before it are gone), and the watcher's events name paths without a scan.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::bounds::Bounds;
use super::names::{JobDir, Name, PREFIX, is_component, name_of};
use crate::TreeDigest;

/// What a whole scan found.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Found {
    /// Every job's directory, and what it holds.
    pub(super) jobs: BTreeMap<JobDir, Job>,
    /// Every build's directory, relative to the root, and when it was last changed.
    pub(super) builds: Vec<(PathBuf, u64)>,
    /// Whether the scan stopped at a bound: what it found is not all there is, so it must not
    /// be taken for the whole root.
    pub(super) truncated: bool,
}

/// What a job's directory holds.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Job {
    /// When the directory was last changed, in milliseconds since the epoch.
    pub(super) changed: u64,
    /// Its committed files, by name.
    pub(super) committed: Vec<String>,
    /// The digests its `.part` names declare: the committed name each is for, and the digest.
    pub(super) declared: Vec<(String, TreeDigest)>,
}

/// The names of the directories in `dir` that may be components, sorted, at most `most` of them
/// (`truncated` is set when there were more); none if it cannot be read.
fn dirs_in(dir: &Path, most: usize, truncated: &mut bool) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_component(name))
        .take(most.saturating_add(1))
        .collect();
    if names.len() > most {
        names.truncate(most);
        *truncated = true;
    }
    names.sort();
    names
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

/// What the job's directory at `dir` holds, at most `most` committed and declared names (`truncated`
/// is set when there were more); none if it cannot be read.
fn job_at(dir: &Path, most: usize, truncated: &mut bool) -> Option<Job> {
    let mut job = Job {
        changed: changed(dir)?,
        ..Job::default()
    };
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_component(&name) || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let kind = name_of(&name);
        if kind == Name::Part {
            continue;
        }
        if job.committed.len() + job.declared.len() >= most {
            *truncated = true;
            break;
        }
        match kind {
            Name::Part => {}
            Name::Declares { name, sha256 } => job.declared.push((name, sha256)),
            Name::Committed => job.committed.push(name),
        }
    }
    job.committed.sort();
    job.declared.sort_by(|a, b| a.0.cmp(&b.0));
    Some(job)
}

/// Every build's and job's directory under `root`, and what each job's holds, within the default
/// bounds.
#[cfg(test)]
pub(super) fn scan(root: &Path) -> Found {
    scan_within(root, &Bounds::default())
}

/// Every build's and job's directory under `root`, and what each job's holds, within `bounds`.
pub(super) fn scan_within(root: &Path, bounds: &Bounds) -> Found {
    let [cas, b] = PREFIX;
    let rel = Path::new(cas).join(b);
    let mut found = Found::default();
    // The directories and the names the scan may still take.
    let (mut dirs, mut names) = (bounds.dirs, bounds.names);
    for build in dirs_in(&root.join(&rel), dirs, &mut found.truncated) {
        if dirs == 0 {
            found.truncated = true;
            break;
        }
        dirs -= 1;
        let build_rel = rel.join(&build);
        let job_names = dirs_in(&root.join(&build_rel), dirs, &mut found.truncated);
        for dir in job_names
            .iter()
            .filter_map(|job_name| JobDir::new(&build, job_name))
        {
            if dirs == 0 {
                found.truncated = true;
                break;
            }
            dirs -= 1;
            let most = bounds.per_job.min(names);
            if let Some(job) = job_at(&root.join(dir.rel()), most, &mut found.truncated) {
                names -= job.committed.len() + job.declared.len();
                let _ = found.jobs.insert(dir, job);
            }
        }
        // None when the directory went since it was listed.
        let when = changed(&root.join(&build_rel));
        found.builds.extend(when.map(|when| (build_rel, when)));
    }
    found
}
