//! The stand-in job: what a farm job's process, uid 1000 of its container, does with the tree and
//! the put directory the mount presents to it, and what it sees doing so.
//!
//! The rig runs it as a process of its own, the driver run again with the hidden flag [`FLAG`]
//! and the job's five arguments ([`Job::args`]), as the container's user: on a run of the driver,
//! in a user namespace of its own where it is uid and gid 1000, mapped onto the ids the node's
//! namespace serves the mount to, as a farm host maps a job's uid 1000 onto the subordinate ids
//! `fs.owner` names. It prints what it saw ([`Seen::text`]), and the rig reads it back
//! ([`Seen::parse`]).
//!
//! The job reads its ids; looks at its tree's directory (owner, group, mode, kind); reads one
//! file of the tree and compares its SHA-256 with the tree's; looks at its put directory; and
//! commits a file there as a build does: it creates `<name>.part`, writes it, closes it and
//! renames it to `<name>`, which uploads it to the cold store as the key below `put/` (the
//! module docs of tierstore's put directory).

use std::ffi::OsString;
use std::io::Write as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use tierstore::TreeDigest;

/// The hidden flag that makes the driver the stand-in job.
pub(crate) const FLAG: &str = "--stand-in-job";

/// The uid and gid a farm job's process has in its container, which `fs.owner` of the farm's
/// file maps the mount's owner onto.
pub const CONTAINER_IDS: (u32, u32) = (1000, 1000);

/// The bytes the job commits.
pub const COMMITTED: &[u8] = b"a file a build put\n";

/// What the job is given: its tree's directory and one file of it with its SHA-256, and its put
/// directory and the name it commits there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    /// The tree's directory, as the Mount answered it.
    pub tree: PathBuf,
    /// The path of a file below it.
    pub file: String,
    /// The SHA-256 of that file.
    pub sha256: TreeDigest,
    /// The put directory, `<mountpoint>/put/<prefix>...`.
    pub put: PathBuf,
    /// The name of the file it commits.
    pub name: String,
}

/// What came of looking at a path: its owner, group, mode (the permission bits) and whether it
/// is a directory, or why it could not be looked at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
    pub dir: bool,
}

/// What the job saw (module docs); each step is the error it had, as text, when it failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The job's own uid and gid.
    pub ids: (u32, u32),
    /// Its tree's directory.
    pub tree: Result<Stat, String>,
    /// The read of the file, its bytes compared with its SHA-256.
    pub read: Result<(), String>,
    /// Its put directory.
    pub put: Result<Stat, String>,
    /// The commit of its file.
    pub commit: Result<(), String>,
}

impl Job {
    /// The arguments that run the driver as this job, the flag first.
    #[must_use]
    pub fn args(&self) -> Vec<OsString> {
        vec![
            FLAG.into(),
            self.tree.clone().into(),
            self.file.clone().into(),
            self.sha256.to_string().into(),
            self.put.clone().into(),
            self.name.clone().into(),
        ]
    }

    /// The job of `args` (those after the flag).
    ///
    /// # Errors
    /// Not five arguments, a digest that is not 64 hex digits, or one that is not text.
    pub(crate) fn of(args: &[OsString]) -> Result<Self, String> {
        let [tree, file, sha256, put, name] = args else {
            return Err(format!(
                "{FLAG} takes a tree, a file, its sha256, a put directory and a name; got {} arguments",
                args.len()
            ));
        };
        let text = |arg: &OsString| {
            arg.to_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("{arg:?} is not text"))
        };
        let digest = text(sha256)?;
        Ok(Self {
            tree: PathBuf::from(tree),
            file: text(file)?,
            sha256: TreeDigest::from_hex(&digest)
                .ok_or_else(|| format!("{digest:?} is not a sha256"))?,
            put: PathBuf::from(put),
            name: text(name)?,
        })
    }

    /// Does what the job does (module docs), as the process it runs in.
    #[must_use]
    pub(crate) fn run(&self) -> Seen {
        Seen {
            ids: (
                rustix::process::getuid().as_raw(),
                rustix::process::getgid().as_raw(),
            ),
            tree: stat(&self.tree),
            read: self.read(),
            put: stat(&self.put),
            commit: self.commit(),
        }
    }

    fn read(&self) -> Result<(), String> {
        let path = self.tree.join(&self.file);
        let bytes = std::fs::read(&path).map_err(|why| format!("{}: {why}", path.display()))?;
        if TreeDigest::of(&bytes) == self.sha256 {
            Ok(())
        } else {
            Err(format!(
                "{}: {} bytes that are not the tree's",
                path.display(),
                bytes.len()
            ))
        }
    }

    fn commit(&self) -> Result<(), String> {
        let part = self.put.join(format!("{}.part", self.name));
        let said = |why: std::io::Error| format!("{}: {why}", part.display());
        let mut file = std::fs::File::create_new(&part).map_err(said)?;
        file.write_all(COMMITTED).map_err(said)?;
        drop(file);
        let to = self.put.join(&self.name);
        std::fs::rename(&part, &to).map_err(|why| format!("the rename to {}: {why}", to.display()))
    }
}

/// What `path` is (see [`Stat`]).
fn stat(path: &Path) -> Result<Stat, String> {
    let meta = std::fs::metadata(path).map_err(|why| format!("{}: {why}", path.display()))?;
    Ok(Stat {
        uid: meta.uid(),
        gid: meta.gid(),
        mode: meta.mode() & 0o7777,
        dir: meta.is_dir(),
    })
}

impl Stat {
    fn text(&self) -> String {
        let kind = if self.dir { "dir" } else { "other" };
        format!("{} {} {:o} {kind}", self.uid, self.gid, self.mode)
    }

    fn parse(text: &str) -> Option<Self> {
        let mut words = text.split(' ');
        let stat = Self {
            uid: words.next()?.parse().ok()?,
            gid: words.next()?.parse().ok()?,
            mode: u32::from_str_radix(words.next()?, 8).ok()?,
            dir: match words.next()? {
                "dir" => true,
                "other" => false,
                _ => return None,
            },
        };
        words.next().is_none().then_some(stat)
    }
}

impl std::fmt::Display for Stat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = if self.dir {
            "a directory"
        } else {
            "not a directory"
        };
        write!(
            f,
            "{kind} of {}:{} mode {:04o}",
            self.uid, self.gid, self.mode
        )
    }
}

/// A step's line: `<step> ok <what>` or `<step> error <why>`.
fn step_line<T>(step: &str, result: &Result<T, String>, ok: impl Fn(&T) -> String) -> String {
    match result {
        Ok(value) => format!("{step} ok {}", ok(value)).trim_end().to_owned(),
        Err(why) => format!("{step} error {}", why.replace('\n', " ")),
    }
}

impl Seen {
    /// The lines the job prints: `ids <uid> <gid>`, then one line for each step.
    #[must_use]
    pub fn text(&self) -> String {
        [
            format!("ids {} {}", self.ids.0, self.ids.1),
            step_line("tree", &self.tree, Stat::text),
            step_line("read", &self.read, |()| String::new()),
            step_line("put", &self.put, Stat::text),
            step_line("commit", &self.commit, |()| String::new()),
        ]
        .map(|line| line + "\n")
        .concat()
    }

    /// What a job saw, from the lines it printed.
    ///
    /// # Errors
    /// Lines that are not those of [`Seen::text`], quoted.
    pub fn parse(text: &str) -> Result<Self, String> {
        let wrong = || format!("the stand-in job printed {text:?}");
        let mut lines = text.lines();
        let ids = (lines.next())
            .and_then(|line| line.strip_prefix("ids "))
            .and_then(|ids| ids.split_once(' '))
            .and_then(|(uid, gid)| Some((uid.parse().ok()?, gid.parse().ok()?)))
            .ok_or_else(wrong)?;
        let mut next = |step: &str| -> Result<Result<String, String>, String> {
            let line = lines.next().ok_or_else(wrong)?;
            let rest = line.strip_prefix(step).ok_or_else(wrong)?;
            if rest == " ok" {
                return Ok(Ok(String::new()));
            }
            match (rest.strip_prefix(" ok "), rest.strip_prefix(" error ")) {
                (Some(ok), _) => Ok(Ok(ok.to_owned())),
                (None, Some(why)) => Ok(Err(why.to_owned())),
                (None, None) => Err(wrong()),
            }
        };
        let stat = |seen: Result<String, String>| -> Result<Result<Stat, String>, String> {
            match seen {
                Ok(text) => Stat::parse(&text).map(Ok).ok_or_else(wrong),
                Err(why) => Ok(Err(why)),
            }
        };
        let tree = stat(next("tree")?)?;
        let read = next("read")?.map(drop);
        let put = stat(next("put")?)?;
        let commit = next("commit")?.map(drop);
        if lines.next().is_some() {
            return Err(wrong());
        }
        Ok(Self {
            ids,
            tree,
            read,
            put,
            commit,
        })
    }
}

/// Runs `job` by the command `prefix` (a program and its first arguments, the job's own after
/// them) and waits for it: what it saw.
///
/// # Errors
/// No command, one that cannot be started, one that does not exit 0, or a report that is not one,
/// each with what the job said on its error output.
pub fn run(prefix: &[OsString], job: &Job) -> Result<Seen, String> {
    let (program, first) = prefix
        .split_first()
        .ok_or("this rig has no command to run a stand-in job by")?;
    let ran = std::process::Command::new(program)
        .args(first)
        .args(job.args())
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|why| format!("the stand-in job {program:?}: {why}"))?;
    let said = String::from_utf8_lossy(&ran.stderr);
    if !ran.status.success() {
        return Err(format!(
            "the stand-in job ended {}: {}",
            ran.status,
            said.trim_end()
        ));
    }
    Seen::parse(&String::from_utf8_lossy(&ran.stdout))
}

/// The driver as the stand-in job: runs the job of `args` (those after [`FLAG`]) and prints what
/// it saw on `out`: 0, or 2 with the reason on `err` when the arguments are refused.
pub(crate) fn main(
    args: &[OsString],
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> ExitCode {
    match Job::of(args) {
        Ok(job) => {
            let _ = out.write_all(job.run().text().as_bytes());
            ExitCode::SUCCESS
        }
        Err(why) => {
            let _ = writeln!(err, "tierstore-blackbox: {why}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
#[path = "job_tests.rs"]
mod tests;
