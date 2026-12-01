//! What the `hot-put` verb says of the directory before it puts anything: the file system it is
//! on ([`facts`]) and the cost of the raw system calls a directory hot tier is made of
//! ([`measure`]): a new file written and synced, a hard link and the sync of its directory, a
//! rename over a name and the sync of its directory, and the sync of a directory with nothing
//! dirty. The calls are timed with the harness's [`Clock`], so a test moves the clock by hand.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::Error;
use crate::clock::Clock;

/// Where the mounts of this process are listed.
pub const MOUNTINFO: &str = "/proc/self/mountinfo";

/// The file systems that are not a disk: their syncs cost nothing like a disk's.
const NOT_A_DISK: [&str; 3] = ["tmpfs", "overlay", "ramfs"];

/// The mount a directory is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// The file system's type (`xfs`, `ext4`, `tmpfs`, `overlay`, ...).
    pub fstype: String,
    /// Where it is mounted.
    pub point: PathBuf,
    /// Its source (a device, or the name a pseudo file system was mounted under).
    pub source: String,
}

/// The mount of `dir` among the mounts of `mountinfo` (the text of [`MOUNTINFO`]): the one whose
/// mount point is the longest prefix of `dir`. `None` when no line says (or the text is empty).
#[must_use]
pub fn parse_mountinfo(mountinfo: &str, dir: &Path) -> Option<Mount> {
    let mut best: Option<Mount> = None;
    for line in mountinfo.lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        let mut left = before.split(' ');
        let Some(point) = left.nth(4) else { continue };
        let mut right = after.split(' ');
        let (Some(fstype), Some(source)) = (right.next(), right.next()) else {
            continue;
        };
        let point = PathBuf::from(unescape(point));
        let longer = best
            .as_ref()
            .is_none_or(|b| point.components().count() > b.point.components().count());
        if dir.starts_with(&point) && longer {
            best = Some(Mount {
                fstype: fstype.to_owned(),
                point,
                source: source.to_owned(),
            });
        }
    }
    best
}

/// `text` with the octal escapes of the mount table (`\040` for a space) undone.
fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let digits = rest.get(at + 1..at + 4).unwrap_or("");
        if let Ok(code) = u8::from_str_radix(digits, 8) {
            out.push(char::from(code));
            rest = &rest[at + 4..];
        } else {
            out.push('\\');
            rest = &rest[at + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// The one line that says what file system `mount` is, and when it is not a disk, says so.
#[must_use]
pub fn describe(mount: Option<&Mount>) -> String {
    let Some(mount) = mount else {
        return "file system: unknown (no mount of the directory found in the mount table)"
            .to_owned();
    };
    let mut line = format!(
        "file system: {} on {}, mounted at {}",
        mount.fstype,
        mount.source,
        mount.point.display()
    );
    if NOT_A_DISK.contains(&mount.fstype.as_str()) {
        line.push_str(&format!(
            "; this is {}, so fsync numbers are not a disk's",
            mount.fstype
        ));
    }
    line
}

/// The line that says what file system `dir` is on, from the mount table of this process.
#[must_use]
pub fn facts(dir: &Path) -> String {
    let table = fs::read_to_string(MOUNTINFO).unwrap_or_default();
    let real = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    describe(parse_mountinfo(&table, &real).as_ref())
}

/// What a primitive's samples are called, and the samples.
pub type Samples = Vec<(&'static str, Vec<u64>)>;

fn io<T>(what: &'static str, path: &Path, result: std::io::Result<T>) -> Result<T, Error> {
    result.map_err(|e| Error::io(what, path, e))
}

fn write_synced(path: &Path, body: &[u8]) -> Result<(), Error> {
    let mut file = io("create", path, File::create(path))?;
    io("write", path, file.write_all(body))?;
    io("sync", path, file.sync_all())
}

fn sync_dir(dir: &Path) -> Result<(), Error> {
    io("sync", dir, io("open", dir, File::open(dir))?.sync_all())
}

/// The microseconds `work` took by `clock`.
fn timed(clock: &dyn Clock, work: impl FnOnce() -> Result<(), Error>) -> Result<u64, Error> {
    let start = clock.now_us();
    work()?;
    Ok(clock.now_us().saturating_sub(start))
}

/// Times the four primitives `runs` times each in the existing directory `dir`, on files of
/// `size` bytes, and leaves their files there.
///
/// # Errors
/// [`Error::Io`] for the call that failed.
pub fn measure(dir: &Path, size: usize, runs: u64, clock: &dyn Clock) -> Result<Samples, Error> {
    let body = vec![0xAB; size];
    let source = dir.join("link-source");
    write_synced(&source, &body)?;
    let target = dir.join("rename-target");
    write_synced(&target, &body)?;
    sync_dir(dir)?;
    let (mut created, mut linked, mut renamed, mut synced) = (vec![], vec![], vec![], vec![]);
    for i in 0..runs {
        let path = dir.join(format!("create-{i}"));
        created.push(timed(clock, || write_synced(&path, &body))?);
    }
    for i in 0..runs {
        let path = dir.join(format!("link-{i}"));
        linked.push(timed(clock, || {
            io("link", &path, fs::hard_link(&source, &path))?;
            sync_dir(dir)
        })?);
    }
    for i in 0..runs {
        let fresh = dir.join(format!("rename-{i}"));
        write_synced(&fresh, &body)?;
        renamed.push(timed(clock, || {
            io("rename", &fresh, fs::rename(&fresh, &target))?;
            sync_dir(dir)
        })?);
    }
    sync_dir(dir)?;
    for _ in 0..runs {
        synced.push(timed(clock, || sync_dir(dir))?);
    }
    Ok(vec![
        ("create+write+fsync file", created),
        ("hard_link+fsync dir", linked),
        ("rename over+fsync dir", renamed),
        ("fsync dir, nothing dirty", synced),
    ])
}

#[cfg(test)]
#[path = "hotput_floor_tests.rs"]
mod tests;
