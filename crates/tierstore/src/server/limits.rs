//! The budgets of the process's resources, read once at start from the real limits of the machine
//! (the design of the one resource manager is in the crate `tierstore-limits`).
//!
//! - **Descriptors.** The total is the soft `RLIMIT_NOFILE`, lowered on macOS to
//!   `kern.maxfilesperproc` and on Linux to the lower of `fs.file-max` and `fs.nr_open` when one is
//!   below it. Out of it come the carve-outs, the users whose descriptors are bounded by a
//!   constant and never let go: two per S3 connection slot (one in flight, one idle in the pool),
//!   the S3 front's connections and the OCI front's, the hand-off's sessions and the put
//!   directory's staged files. Then a headroom of 1% (256 at least) for what no account models
//!   (a journal or a snapshot opened for one operation, a socket). What is left, 64 at least, is
//!   the budget of the elastic pool: the pack entries and the mounts. A warning says so when the
//!   carve-outs take more than half of the total.
//! - **Memory.** Half of the lower of the machine's RAM and the memory limit of the process's
//!   cgroup (Linux; v2 `memory.max` or v1 `memory.limit_in_bytes`, the lowest on the way to the
//!   root); the other half is left to the page cache and to what is not charged.
//!
//! A value that cannot be read is not guessed at silently: the budget falls back to a small
//! constant (1,024 descriptors, 1 GiB of RAM) and its source says `fallback (unread: <why>)`.
//! Each budget is logged once at start with its unit and its source (`rlimit`,
//! `maxfilesperproc`, `file-max`, `cgroup`, `ram` or the fallback), each carve-out with its user,
//! and `/metricz` shows the budgets and the carve-outs ([`render`]). Nothing is charged against
//! them yet, so no `held` is shown.
//!
//! What the real descriptors obey is the soft limit: the count of open descriptors
//! (`process_open_fds`) stays under it. What an account holds may be above or below that
//! count, since a reservation is held before its descriptors are open.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;

use tierstore_limits::{BUDGET, Manager, Resource, Snapshot};

use crate::server::config::Settings;

/// The descriptors a process is taken to have when its soft limit cannot be read.
pub(in crate::server) const FALLBACK_DESCRIPTORS: u64 = 1024;
/// The RAM a process is taken to have when the machine's cannot be read.
pub(in crate::server) const FALLBACK_RAM: u64 = 1 << 30;
/// The least headroom left out of the descriptors.
pub(in crate::server) const HEADROOM_FLOOR: u64 = 256;
/// The least budget of descriptors, whatever the carve-outs take.
pub(in crate::server) const DESCRIPTORS_FLOOR: u64 = 64;
/// The most staged files of the put directory (`treefs/put/bounds.rs`, `MOST_STAGED`).
pub(in crate::server) const MOST_STAGED: u64 = 131_072;
/// The thousandths of the memory that is the budget.
const MEMORY_PERMILLE: u64 = 500;
/// A cgroup v1 limit at or above this is no limit (v1 writes "unlimited" as a value near 2^63).
const CGROUP_V1_UNLIMITED: u64 = 1 << 62;

/// What the limits are read from: the operating system, or a test's fake.
pub(in crate::server) trait Os {
    /// The soft `RLIMIT_NOFILE` (`u64::MAX` when it is infinite).
    fn nofile_soft(&self) -> io::Result<u64>;
    /// `kern.maxfilesperproc` (macOS); `None` elsewhere or when it cannot be read.
    fn max_files_per_proc(&self) -> Option<u64>;
    /// The lower of `fs.file-max` and `fs.nr_open` (Linux); `None` elsewhere or when neither can
    /// be read.
    fn system_file_cap(&self) -> Option<u64>;
    /// The machine's RAM, in bytes.
    fn ram_bytes(&self) -> io::Result<u64>;
    /// The memory limit of the process's cgroup, in bytes; `None` when there is none.
    fn memory_cgroup_limit(&self) -> Option<u64>;
}

/// The operating system: the calls of `rustix` and `sysctl`, and the files of `/proc` and
/// `/sys/fs/cgroup` under `root` (`/`, or a test's scratch directory).
pub(in crate::server) struct RealOs {
    root: PathBuf,
}

impl RealOs {
    /// The operating system of this process.
    pub(in crate::server) fn host() -> RealOs {
        todo!("tests first: limits.rs is the next commit")
    }

    /// The operating system with its files under `root`.
    pub(in crate::server) fn at(root: PathBuf) -> RealOs {
        todo!("tests first: limits.rs is the next commit")
    }

    /// The text of the file at `path` under the root, if it can be read.
    fn read(&self, path: &str) -> Option<String> {
        todo!("tests first: limits.rs is the next commit")
    }
}

impl Os for RealOs {
    fn nofile_soft(&self) -> io::Result<u64> {
        todo!("tests first: limits.rs is the next commit")
    }

    #[cfg(target_os = "macos")]
    fn max_files_per_proc(&self) -> Option<u64> {
        todo!("tests first: limits.rs is the next commit")
    }

    #[cfg(not(target_os = "macos"))]
    fn max_files_per_proc(&self) -> Option<u64> {
        todo!("tests first: limits.rs is the next commit")
    }

    fn system_file_cap(&self) -> Option<u64> {
        todo!("tests first: limits.rs is the next commit")
    }

    #[cfg(target_os = "linux")]
    fn ram_bytes(&self) -> io::Result<u64> {
        todo!("tests first: limits.rs is the next commit")
    }

    #[cfg(target_os = "macos")]
    fn ram_bytes(&self) -> io::Result<u64> {
        todo!("tests first: limits.rs is the next commit")
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn ram_bytes(&self) -> io::Result<u64> {
        todo!("tests first: limits.rs is the next commit")
    }

    fn memory_cgroup_limit(&self) -> Option<u64> {
        todo!("tests first: limits.rs is the next commit")
    }
}

/// The kernel's number `name`, read in this process.
#[cfg(target_os = "macos")]
fn kernel_number(name: &str) -> Result<u64, String> {
    todo!("tests first: limits.rs is the next commit")
}

/// The number a file or a value of the kernel holds, spaces and the newline left out.
pub(in crate::server) fn number(text: &str) -> Option<u64> {
    todo!("tests first: limits.rs is the next commit")
}

#[cfg_attr(
    not(target_os = "linux"),
    allow(
        dead_code,
        reason = "sysinfo(2) is Linux's; elsewhere only the tests call it"
    )
)]
/// The RAM `sysinfo(2)` says: `total` units of `unit` bytes, or an error when that overflows.
pub(in crate::server) fn ram_of(total: u64, unit: u32) -> io::Result<u64> {
    todo!("tests first: limits.rs is the next commit")
}

/// The lower of `fs.file-max` and `fs.nr_open` that `read` can read.
pub(in crate::server) fn file_cap(read: &dyn Fn(&str) -> Option<String>) -> Option<u64> {
    todo!("tests first: limits.rs is the next commit")
}

/// The memory limit of the process's cgroup that `read` finds: the lowest `memory.max` (v2) or
/// `memory.limit_in_bytes` (v1) of the process's cgroup and of each cgroup above it, or `None`
/// when no limit is set (`max`, or a v1 value that stands for none).
pub(in crate::server) fn cgroup_limit(read: &dyn Fn(&str) -> Option<String>) -> Option<u64> {
    todo!("tests first: limits.rs is the next commit")
}

/// Where a budget was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) enum Source {
    /// The soft `RLIMIT_NOFILE`.
    Rlimit,
    /// `kern.maxfilesperproc`.
    MaxFilesPerProc,
    /// `fs.file-max` or `fs.nr_open`.
    FileMax,
    /// The cgroup's memory limit.
    Cgroup,
    /// The machine's RAM.
    Ram,
    /// A constant, because the value could not be read, and why.
    Fallback(String),
}

impl fmt::Display for Source {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!("tests first: limits.rs is the next commit")
    }
}

/// What a role of the process holds of descriptors that a constant bounds: the inputs of the
/// carve-outs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::server) struct Fixed {
    /// The S3 connection slots of every pool: endpoints times the slots of each.
    pub(in crate::server) s3_slots: u64,
    /// The S3 front's most connections (`server.max_connections`).
    pub(in crate::server) front: u64,
    /// The OCI front's most connections; 0 without an OCI front.
    pub(in crate::server) oci_front: u64,
    /// Whether the process has a hand-off's control socket.
    pub(in crate::server) handoff: bool,
    /// Whether the process serves a put directory, which holds its staged files open.
    pub(in crate::server) staged: bool,
}

/// The connection slots of an S3 tier `spec` reached at `endpoint` and `more`, `per_endpoint`
/// slots each; none for a tier that is not S3.
fn slots(spec: &str, endpoint: Option<&String>, more: &[String], per_endpoint: usize) -> u64 {
    todo!("tests first: limits.rs is the next commit")
}

/// The OCI front's bound: `most` (64 when the file leaves it out) if the front listens at all.
fn oci_bound(listen: &[std::net::SocketAddr], most: Option<u32>) -> u64 {
    todo!("tests first: limits.rs is the next commit")
}

/// `n` as a count of descriptors.
fn count(n: usize) -> u64 {
    todo!("tests first: limits.rs is the next commit")
}

impl Fixed {
    /// The users of descriptors bounded by a constant of the role `settings` start.
    pub(in crate::server) fn of(settings: &Settings) -> Fixed {
        todo!("tests first: limits.rs is the next commit")
    }

    /// A storage node's: its hot, marks and cold tiers each a pool of their own.
    fn node(cli: &crate::server::cli::Cli) -> Fixed {
        todo!("tests first: limits.rs is the next commit")
    }
}

/// A budget read at start and where it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) struct Read {
    /// The limit read (before carve-outs and headroom for descriptors; the whole memory).
    pub(in crate::server) total: u64,
    /// The budget.
    pub(in crate::server) budget: u64,
    /// Where `total` was read.
    pub(in crate::server) source: Source,
}

/// The budgets of the machine as this process starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) struct Machine {
    /// The descriptors: total, budget of the elastic pool, source.
    pub(in crate::server) descriptors: Read,
    /// The carve-outs from the descriptors, by user, in the order they are logged.
    pub(in crate::server) carves: Vec<(&'static str, u64)>,
    /// The descriptors left out for what is not modelled.
    pub(in crate::server) headroom: u64,
    /// The memory: the lower of RAM and the cgroup's limit, its half, source.
    pub(in crate::server) memory: Read,
}

/// The sum of the carve-outs `carves`.
fn sum(carves: &[(&'static str, u64)]) -> u64 {
    todo!("tests first: limits.rs is the next commit")
}

/// The lower of `(total, source)` and `cap` (with its source); a tie keeps `total`'s source.
fn lower(total: (u64, Source), cap: Option<u64>, source: Source) -> (u64, Source) {
    todo!("tests first: limits.rs is the next commit")
}

/// The budgets `os` gives a process whose fixed users are `fixed`.
pub(in crate::server) fn read(os: &dyn Os, fixed: &Fixed) -> Machine {
    todo!("tests first: limits.rs is the next commit")
}

impl Machine {
    /// The sum of the carve-outs.
    pub(in crate::server) fn carved(&self) -> u64 {
        todo!("tests first: limits.rs is the next commit")
    }

    /// Logs one line for each budget and each carve-out, and a warning when the carve-outs take
    /// more than half of the descriptors.
    pub(in crate::server) fn log(&self) {
        todo!("tests first: limits.rs is the next commit")
    }

    /// The manager of these budgets, with the carve-outs taken.
    pub(in crate::server) fn manager(&self) -> Manager {
        todo!("tests first: limits.rs is the next commit")
    }
}

/// Reads the budgets of the role `settings` start, logs them, and makes the process's manager of
/// them, once, before any role starts; a second call gives the manager of the first.
pub(in crate::server) fn install(settings: &Settings) -> &'static Manager {
    todo!("tests first: limits.rs is the next commit")
}

/// The process's manager: the one [`install`] made, or one that bounds nothing.
pub(crate) fn manager() -> &'static Manager {
    todo!("tests first: limits.rs is the next commit")
}

/// The families of `manager` that `/metricz` shows now: the budgets of the descriptors and the
/// memory (`tierstore_resource_budget`) and the carve-outs (`tierstore_resource_carved`). Nothing
/// is charged against them yet, so what is held is not shown.
pub(in crate::server) fn render(manager: &Manager) -> String {
    todo!("tests first: limits.rs is the next commit")
}

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
