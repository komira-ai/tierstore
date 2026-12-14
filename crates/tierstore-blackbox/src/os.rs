//! What the rig asks of the operating system: a program it starts and stops ([`Process`]), the
//! resident memory of that process (`/proc/<pid>/status`), the size of a file system, and a file
//! system filled to its last byte ([`fill`]), and the limit of open files the programs it starts
//! inherit ([`open_files`]).
//!
//! A started program's standard output is copied to `<logs>/<name>.out` as it comes and its
//! standard error goes to `<logs>/<name>.err`, so a failed run leaves both for a person to read.
//! It counts as started once it has printed its start line, the first line of its standard
//! output with a word `listen=<address>`: tierstore's `tierstore <version> listen=<address> ...`
//! and `fake-s3 listen=<address> ...`. A program that ends first is an error naming its exit.
//! Its end is its exit, which the kernel reports on a pidfd of the program, not the end of its
//! standard output: a process the program left behind may hold that open long after. What the
//! program wrote before it ended is in the pipe when its pidfd reports the end, so the rig reads
//! that much more and then knows whether it printed its start line. A program that closes its
//! standard output and runs on has not ended: it is killed when its time is up. A program that
//! prints no start line (SeaweedFS's `weed`) is started at the address its starter chose for it
//! ([`Process::start_at`]), its standard output going to its log as it comes.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::{ioctl_fionread, read, retry_on_intr};
use rustix::process::{
    Pid, PidfdFlags, Resource, Rlimit, Signal, getrlimit, kill_process, pidfd_open, setrlimit,
};

use crate::clock::Stopwatch;
use crate::start_line::listen_of;

/// The bytes a [`fill`] writes at a time.
const FILL_CHUNK: usize = 1 << 20;

/// How often a stop looks whether the program has ended.
const STOP_LOOK: Duration = Duration::from_millis(20);

/// The bytes of a program's standard output read at a time.
const READ_CHUNK: usize = 1 << 16;

/// Why a step of the operating system failed.
#[derive(Debug, thiserror::Error)]
pub enum OsError {
    /// The program could not be started.
    #[error("{name} could not be started: {source}")]
    Spawn {
        /// The name the rig gave it.
        name: String,
        /// Why.
        source: io::Error,
    },
    /// The program ended before it printed its start line.
    #[error("{name} ended before it printed its start line ({status}); see {name}.err{said}")]
    Ended {
        /// The name the rig gave it.
        name: String,
        /// How it ended.
        status: String,
        /// The first line it wrote to its standard error in this start, after `": "`; empty when
        /// it wrote none. A run on the build farm leaves no log a person can read.
        said: String,
    },
    /// The program printed no start line within the time it was given, and was killed.
    #[error("{name} printed no start line within {waited:?}, and was killed; see {name}.err")]
    NoStartLine {
        /// The name the rig gave it.
        name: String,
        /// The time it was given.
        waited: Duration,
    },
    /// A file, a signal or a wait failed.
    #[error("{what}: {source}")]
    Io {
        /// What was done.
        what: String,
        /// Why it failed.
        source: io::Error,
    },
    /// `/proc/<pid>/status` names no resident memory.
    #[error("/proc/{pid}/status has no VmRSS line")]
    NoResident {
        /// The process.
        pid: u32,
    },
}

/// A program the rig started, stopped when it is dropped (module docs).
#[derive(Debug)]
pub struct Process {
    name: String,
    child: Child,
    line: String,
    listen: String,
}

/// The log file `<logs>/<name>.<end>` of a started program, opened to append.
fn log_file(logs: &Path, name: &str, end: &str) -> Result<File, OsError> {
    let path = logs.join(format!("{name}.{end}"));
    File::options()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|source| OsError::Io {
            what: path.display().to_string(),
            source,
        })
}

/// The first line that is not blank in the file at `path` from the byte `from` on, after `": "`;
/// empty when there is none.
fn first_line(path: &Path, from: u64) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    let tail = bytes
        .get(usize::try_from(from).unwrap_or(usize::MAX)..)
        .unwrap_or_default();
    String::from_utf8_lossy(tail)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(String::new, |line| format!(": {line}"))
}

impl Process {
    /// Starts `command` as `name`, its output in `logs`, and waits at most `wait` for its start
    /// line.
    ///
    /// # Errors
    /// [`OsError`]: a log file that cannot be opened, a program that cannot be started, one that
    /// ends before its start line, or one that has not printed it within `wait` (it is killed).
    pub fn start(
        command: Command,
        name: &str,
        logs: &Path,
        wait: Duration,
    ) -> Result<Self, OsError> {
        Self::start_with_stdin(command, name, logs, wait, Stdio::null())
    }

    /// As [`Process::start`], with `stdin` as the program's standard input (the null device for
    /// [`Process::start`]).
    ///
    /// # Errors
    /// As [`Process::start`].
    pub fn start_with_stdin(
        mut command: Command,
        name: &str,
        logs: &Path,
        wait: Duration,
        stdin: Stdio,
    ) -> Result<Self, OsError> {
        let (out, err) = (log_file(logs, name, "out")?, log_file(logs, name, "err")?);
        let err_from = err.metadata().map_or(0, |meta| meta.len());
        let spawned = command
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(err)
            .spawn();
        let mut child = spawned.map_err(|source| OsError::Spawn {
            name: name.to_owned(),
            source,
        })?;
        // The pidfd is opened before the child is waited for, so it is the child's even when it
        // has ended already.
        let ended = match pidfd_open(Pid::from_child(&child), PidfdFlags::empty()) {
            Ok(ended) => ended,
            Err(why) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(OsError::Io {
                    what: format!("a pidfd of {name}"),
                    source: why.into(),
                });
            }
        };
        let (sent, heard) = mpsc::channel();
        let stdout = child.stdout.take();
        let lines = Lines {
            log: out,
            pending: Vec::new(),
            sent: Some(sent),
        };
        std::thread::spawn(move || watch(stdout, &ended, lines));
        let (line, listen) = match heard.recv_timeout(wait) {
            Ok(Heard::Start(line, listen)) => (line, listen),
            Ok(Heard::Ended) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                // It ended: the kill changes nothing of how. Only a watch that failed tells this
                // of one that runs on, and the kill bounds the wait for that one too.
                let _ = child.kill();
                let status = child
                    .wait()
                    .map_or_else(|why| why.to_string(), |s| s.to_string());
                return Err(OsError::Ended {
                    name: name.to_owned(),
                    status,
                    said: first_line(&logs.join(format!("{name}.err")), err_from),
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(OsError::NoStartLine {
                    name: name.to_owned(),
                    waited: wait,
                });
            }
        };
        Ok(Self {
            name: name.to_owned(),
            child,
            line,
            listen,
        })
    }

    /// Starts `command` as `name`, its output in `logs`, for a program that prints no start line
    /// (SeaweedFS's `weed`): it serves at `listen`, the address its starter chose for it, and its
    /// starter asks the program itself when it serves. Its start line is empty.
    ///
    /// # Errors
    /// [`OsError`]: a log file that cannot be opened, or a program that cannot be started.
    pub fn start_at(
        mut command: Command,
        name: &str,
        logs: &Path,
        listen: &str,
    ) -> Result<Self, OsError> {
        let (out, err) = (log_file(logs, name, "out")?, log_file(logs, name, "err")?);
        let spawned = command.stdin(Stdio::null()).stdout(out).stderr(err).spawn();
        let child = spawned.map_err(|source| OsError::Spawn {
            name: name.to_owned(),
            source,
        })?;
        Ok(Self {
            name: name.to_owned(),
            child,
            line: String::new(),
            listen: listen.to_owned(),
        })
    }

    /// Its start line.
    #[must_use]
    pub fn line(&self) -> &str {
        &self.line
    }

    /// The address its start line names.
    #[must_use]
    pub fn listen(&self) -> &str {
        &self.listen
    }

    /// Its process id.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Whether it is still running.
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// How it ended, once it has ended by itself; none while it runs. It is not signalled, and a
    /// look the system refuses is taken as one that found it running.
    pub fn ended(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// Its resident memory, in bytes.
    ///
    /// # Errors
    /// [`OsError`]: its `/proc/<pid>/status` cannot be read (it ended), or has no `VmRSS`.
    pub fn resident_bytes(&self) -> Result<u64, OsError> {
        let pid = self.pid();
        let path = format!("/proc/{pid}/status");
        let text =
            std::fs::read_to_string(&path).map_err(|source| OsError::Io { what: path, source })?;
        vm_rss(&text).ok_or(OsError::NoResident { pid })
    }

    /// Asks it to stop (SIGTERM) and waits for it at most `grace`, then kills it (SIGKILL): how
    /// it ended (by SIGKILL when it did not stop in time).
    ///
    /// # Errors
    /// [`OsError`]: a signal or the wait failed.
    pub fn terminate(mut self, grace: Duration) -> Result<ExitStatus, OsError> {
        let what = format!("SIGTERM to {}", self.name);
        let failed = |source| OsError::Io {
            what: what.clone(),
            source,
        };
        kill_process(Pid::from_child(&self.child), Signal::TERM).map_err(|e| failed(e.into()))?;
        let since = Stopwatch::start();
        loop {
            if let Some(status) = self.child.try_wait().map_err(&failed)? {
                return Ok(status);
            }
            if since.elapsed() >= grace {
                return (self.child.kill())
                    .and_then(|()| self.child.wait())
                    .map_err(&failed);
            }
            std::thread::sleep(STOP_LOOK);
        }
    }

    /// Kills it (SIGKILL), as a crash or an out-of-memory kill would end it, and waits for it.
    ///
    /// # Errors
    /// [`OsError`]: the kill or the wait failed.
    pub fn kill(mut self) -> Result<ExitStatus, OsError> {
        let what = format!("SIGKILL to {}", self.name);
        self.child
            .kill()
            .and_then(|()| self.child.wait())
            .map_err(|source| OsError::Io { what, source })
    }
}

impl Drop for Process {
    /// A program the rig did not stop is killed: no node outlives its run.
    fn drop(&mut self) {
        if self.alive() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// What the watch of a started program tells its starter, once: the first of the two.
#[derive(Debug, PartialEq, Eq)]
enum Heard {
    /// Its start line, and the address it names.
    Start(String, String),
    /// It ended before it printed one.
    Ended,
}

/// The lines of a program's standard output as they come: each copied to its log, and the first
/// with a `listen=` word told as its start line.
struct Lines {
    log: File,
    /// The bytes of a line whose end has not come yet.
    pending: Vec<u8>,
    /// Where the start line or the end is told; taken when it is.
    sent: Option<mpsc::Sender<Heard>>,
}

impl Lines {
    /// Takes `bytes`, and every line they end.
    fn feed(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        while let Some(at) = self.pending.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=at).collect();
            self.line(&line[..at]);
        }
    }

    /// The end of the output: a last line with no newline is a line too.
    fn flush(&mut self) {
        if !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            self.line(&line);
        }
    }

    /// The program ended: its last line is taken, and the end told unless its start line was.
    fn ended(&mut self) {
        self.flush();
        if let Some(sent) = self.sent.take() {
            let _ = sent.send(Heard::Ended);
        }
    }

    fn line(&mut self, bytes: &[u8]) {
        let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        let line = String::from_utf8_lossy(bytes);
        let _ = writeln!(self.log, "{line}");
        let listen = listen_of(&line).map(str::to_owned);
        if let Some(listen) = listen
            && let Some(sent) = self.sent.take()
        {
            let _ = sent.send(Heard::Start(line.into_owned(), listen));
        }
    }
}

/// Reads up to `most` bytes of `stdout` into `lines`: how many; none at its end, or at a read
/// that failed.
fn take(stdout: &ChildStdout, chunk: &mut [u8], most: usize, lines: &mut Lines) -> Option<usize> {
    let most = most.min(chunk.len());
    match retry_on_intr(|| read(stdout, &mut chunk[..most])) {
        Ok(0) | Err(_) => {
            lines.flush();
            None
        }
        Ok(n) => {
            lines.feed(&chunk[..n]);
            Some(n)
        }
    }
}

/// Copies the program's standard output to its log line by line until the output ends, and tells
/// the starter its start line or its end, whichever comes first: its end is `ended`, its pidfd,
/// turning readable (module docs).
fn watch(stdout: Option<ChildStdout>, ended: &OwnedFd, mut lines: Lines) {
    let mut chunk = vec![0u8; READ_CHUNK];
    let mut open = stdout.is_some();
    let mut running = true;
    loop {
        let waiting = running && lines.sent.is_some();
        let out = stdout.as_ref().filter(|_| open);
        if out.is_none() && !waiting {
            break;
        }
        let mut fds = Vec::with_capacity(2);
        fds.extend(out.map(|out| PollFd::new(out, PollFlags::IN)));
        if waiting {
            fds.push(PollFd::new(ended, PollFlags::IN));
        }
        if retry_on_intr(|| poll(&mut fds, None)).is_err() {
            break;
        }
        let ready = |at: usize| fds.get(at).is_some_and(|fd| !fd.revents().is_empty());
        let end_ready = waiting && ready(usize::from(out.is_some()));
        let out_ready = out.is_some() && ready(0);
        if end_ready {
            // All it wrote before it ended is in the pipe now: that much more is read, no more,
            // as a process it left may write on.
            if let Some(out) = out {
                let mut left = ioctl_fionread(out).unwrap_or(0);
                while open && left > 0 {
                    let most = usize::try_from(left).unwrap_or(usize::MAX);
                    match take(out, &mut chunk, most, &mut lines) {
                        Some(n) => left = left.saturating_sub(n as u64),
                        None => open = false,
                    }
                }
            }
            running = false;
            lines.ended();
        } else if let Some(out) = out.filter(|_| out_ready) {
            open = take(out, &mut chunk, usize::MAX, &mut lines).is_some();
        }
    }
    lines.ended();
}

/// The resident memory a `/proc/<pid>/status` text names, in bytes.
fn vm_rss(text: &str) -> Option<u64> {
    let line = text.lines().find_map(|line| line.strip_prefix("VmRSS:"))?;
    let mut words = line.split_whitespace();
    let kib: u64 = words.next()?.parse().ok()?;
    (words.next() == Some("kB")).then_some(kib * 1024)
}

/// The size in bytes of the file system that holds `path`.
///
/// # Errors
/// [`OsError`]: `statvfs` failed.
pub fn disk_bytes(path: &Path) -> Result<u64, OsError> {
    rustix::fs::statvfs(path)
        .map(|fs| fs.f_blocks.saturating_mul(fs.f_frsize))
        .map_err(|source| OsError::Io {
            what: format!("statvfs of {}", path.display()),
            source: source.into(),
        })
}

/// Sets this process's soft limit of open files, which the programs it starts inherit, to `soft`,
/// or to its hard limit when `soft` is `None`, as the node's unit sets `LimitNOFILE`: a node that
/// holds many trees keeps descriptors for each, and a runner's soft limit (1024 in a container)
/// would refuse the packs of the trees past a few hundred. The soft limit set.
///
/// # Errors
/// [`OsError`]: `setrlimit` refused, as for a soft limit above the hard one.
pub fn open_files(soft: Option<u64>) -> Result<Option<u64>, OsError> {
    let hard = getrlimit(Resource::Nofile).maximum;
    let soft = soft.or(hard);
    setrlimit(
        Resource::Nofile,
        Rlimit {
            current: soft,
            maximum: hard,
        },
    )
    .map(|()| soft)
    .map_err(|source| OsError::Io {
        what: format!("the soft limit of open files to {soft:?} of {hard:?}"),
        source: source.into(),
    })
}

/// Fills the file system that holds `path` by writing a new file there until no byte more fits:
/// the bytes written.
///
/// # Errors
/// [`OsError`]: the file cannot be made, or a write fails other than for a full disk.
pub fn fill(path: &Path) -> Result<u64, OsError> {
    File::create_new(path)
        .and_then(fill_with)
        .map_err(|source| OsError::Io {
            what: format!("filling {}", path.display()),
            source,
        })
}

/// Writes zeros to `to` until it is full (`ENOSPC`, or a write of no byte): the bytes written.
fn fill_with(mut to: impl Write) -> io::Result<u64> {
    let chunk = vec![0u8; FILL_CHUNK];
    let mut total = 0u64;
    loop {
        match to.write(&chunk) {
            Ok(0) => return Ok(total),
            Ok(n) => total += n as u64,
            Err(why) if why.kind() == io::ErrorKind::StorageFull => return Ok(total),
            Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
            Err(why) => return Err(why),
        }
    }
}

#[cfg(test)]
#[path = "os_tests.rs"]
mod tests;
