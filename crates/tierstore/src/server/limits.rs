//! The budgets of the process's resources, read once at start from the real limits of the machine
//! (the design of the one resource manager is in the crate `tierstore-limits`).
//!
//! - **Descriptors.** First the soft `RLIMIT_NOFILE` is raised to the most the machine allows: the
//!   hard limit, lowered on macOS to `kern.maxfilesperproc` and on Linux to the lower of
//!   `fs.file-max` and `fs.nr_open` (a soft limit already there or above is kept, never lowered).
//!   The budget's log line says the soft limit before and after and what stopped it there
//!   (`soft_was`, `soft`, `soft_stop`); a raise that is refused keeps the soft limit it had, and
//!   the budget's source then says `rlimit (not raised: <why>)`. The total is that soft limit,
//!   lowered on macOS to `kern.maxfilesperproc` and on Linux to the lower of `fs.file-max` and
//!   `fs.nr_open` when one is below it, and to tierstore's part of the machine's table of open
//!   files (`kern.maxfiles` on macOS, `fs.file-max` on Linux), which every process shares: half of
//!   it, so that the jobs and the system keep the other half (source `table-share`; the line logs
//!   `file_table` and `share`). That part is the machine's: while the two processes of a hand-over
//!   run at once, each budgets from half of it (`handoff/limits.rs`), and both together stay within
//!   it; the rest of the total (the soft limit and the per-process caps) is each process's own and
//!   is not split. Out of it come the carve-outs, the users whose descriptors are
//!   bounded by a constant and never let go: two per S3 connection slot (one in flight, one idle in
//!   the pool), the S3 front's connections and the OCI front's, the hand-off's sessions and the put
//!   directory's staged files. Then a headroom of 1% (256 at least) for what no account models (a
//!   journal or a snapshot opened for one operation, a socket). What is left, 64 at least, is the
//!   budget of the elastic pool: the pack entries and the mounts. A warning says so when the
//!   carve-outs take more than half of the total.
//! - **Memory.** Half of the lower of the machine's RAM and the memory limit of the process's
//!   cgroup (Linux; v2 `memory.max` or v1 `memory.limit_in_bytes`, the lowest on the way to the
//!   root); the other half is left to the page cache and to what is not charged.
//! - **Tree lists.** The bytes of the tree lists the mount provider's preparations hold while they
//!   read them and make their trees: an eighth of the memory budget, and never less than the
//!   largest list a preparation reads ([`crate::MAX_TREE_LIST_BYTES`]), so that any list it may
//!   read can be admitted (source `memory`, or `the largest tree list`); `trees.tree_lists_bytes`
//!   replaces it at the provider's start when the file sets it. A preparation is admitted
//!   whole by its list's size, waits in the manager's bounded queue, or is refused with the
//!   numbers (`provider/lists.rs`).
//!
//! - **S3 and front connections.** Their budgets are the bounds the settings give, the same
//!   numbers their carve-outs are made of: the S3 connection slots of every pool (half the `s3`
//!   carve-out), and the S3 front's and the OCI front's most connections (`front` and
//!   `oci_front`). Their holders count themselves (a semaphore per endpoint, a count of open
//!   connections) and are read when `/metricz` is rendered; a take or an accept makes no call to
//!   the manager.
//! - **The detached calls.** The budget is [`MAX_DETACHED`] for the S3 front and as many again
//!   for an OCI front; each front's slots are read when `/metricz` is rendered.
//! - **What the fs core holds open.** The files of the cache the fs core holds open are one more
//!   carve-out of the descriptors (user `fs_core`), set to what it holds at each of its looks
//!   around (`treefs/core/limits.rs`): no constant bounds them, so no number is carved out at start.
//!
//! - **The tables of entries.** The put directory's directories and committed names, the
//!   attachments of runs and the spans of a tree: each may fill a sixteenth of the memory budget,
//!   and its bound is that part divided by the measured bytes of one entry, at most the
//!   descriptors' budget for the directories, whose entries the kernel holds too (source `memory`
//!   or `descriptors`; `limits_tables.rs`). Each is the budget of its resource in this manager,
//!   which the table's holder takes when it is made.
//!
//! The other bounded tables and memory users report to the same manager where they are made,
//! each with its own bound as the budget: the spans, pins, known directories, reads and idle tree
//! bytes of the fs core (`treefs/core/limits.rs`), the record of the put directory's directories
//! let go of (`treefs/put/let_go.rs`), the bytes of the S3 front's reads (`bounds.rs`), the trees
//! of records (`local_cache/trees/budget.rs`) and the fetch engine's buffers
//! (`local_cache/large/fetch_limits.rs`).
//!
//! A value that cannot be read is not guessed at silently: the budget falls back to a small
//! constant (1,024 descriptors, 1 GiB of RAM) and its source says `fallback (unread: <why>)`. Each
//! budget is logged once at start with its unit and its source (`rlimit`, `rlimit (not raised:
//! <why>)`, `maxfilesperproc`, `file-max`, `table-share`, `cgroup`, `ram` or the fallback), each
//! carve-out with its user, and `/metricz` shows the budgets, the source of each budget read or
//! derived at start and the carve-outs ([`render`]).
//! The accounts of the resources charged or reported other than the descriptors and the memory are
//! shown whole; on a node with a read path so are those two and the cache's bytes, which its pack
//! entries are charged and whose budget its evictor's passes set
//! (`server/local_cache/large/limits.rs`), and the bytes whole trees read in process reserve,
//! which its admission charges and bounds at 900 thousandths of the budget of `packs-v2/`
//! (`tierstore-evict`). The charges of the pack entries bound their opens by the budgets of the
//! descriptors and the memory (an open that does not fit makes room or is refused); the cache's
//! bytes bound only the holds of the mounted trees (an account of holds, under the low mark less
//! what cannot go), and the evictor makes the room of the cells.
//!
//! What the real descriptors obey is the soft limit: the count of open descriptors
//! (`process_open_fds`) stays under it. What an account holds may be above or below that
//! count, since a reservation is held before its descriptors are open.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use tierstore_limits::{Manager, Resource, Row, Snapshot};

use crate::server::config::Settings;
use crate::server::detached::MAX_DETACHED;

use tables::{Bound, Table};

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
/// The family of the budgets on `/metricz`: `tierstore_limits::BUDGET`, spelled out so that the
/// pages that name it are held to this source.
pub(in crate::server) const BUDGET: &str = "tierstore_resource_budget";
/// The family of the carve-outs on `/metricz`: `tierstore_limits::CARVED`, spelled out likewise.
pub(in crate::server) const CARVED: &str = "tierstore_resource_carved";
/// The family of the sources of the budgets a start reads or derives, on `/metricz`.
pub(in crate::server) const BUDGET_SOURCE: &str = "tierstore_resource_budget_source";

/// The part of the memory budget that the tree lists of the mount provider's preparations may
/// hold: an eighth.
const TREE_LISTS_PART: u64 = 8;
/// The part of the machine's table of open files tierstore's processes take together: half. The
/// other half is left to the jobs and the system.
pub(in crate::server) const TABLE_PART: u64 = 2;
/// A cgroup v1 limit at or above this is no limit (v1 writes "unlimited" as a value near 2^63).
const CGROUP_V1_UNLIMITED: u64 = 1 << 62;

/// What the limits are read from, and the soft limit of descriptors raised through: the
/// operating system, or a test's fake.
pub(in crate::server) trait Os {
    /// The soft `RLIMIT_NOFILE` (`u64::MAX` when it is infinite).
    fn nofile_soft(&self) -> io::Result<u64>;
    /// The hard `RLIMIT_NOFILE` (`u64::MAX` when it is infinite).
    fn nofile_hard(&self) -> io::Result<u64>;
    /// Sets the soft `RLIMIT_NOFILE` to `soft` (`u64::MAX` for infinite), the hard one kept.
    fn set_nofile_soft(&self, soft: u64) -> io::Result<()>;
    /// `kern.maxfilesperproc` (macOS); `None` elsewhere or when it cannot be read.
    fn max_files_per_proc(&self) -> Option<u64>;
    /// The lower of `fs.file-max` and `fs.nr_open` (Linux); `None` elsewhere or when neither can
    /// be read.
    fn system_file_cap(&self) -> Option<u64>;
    /// The machine's whole table of open files, which every process shares: `kern.maxfiles`
    /// (macOS) or `fs.file-max` (Linux); `None` elsewhere or when it cannot be read.
    fn file_table(&self) -> Option<u64>;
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
        RealOs::at(PathBuf::from("/"))
    }

    /// The operating system with its files under `root`.
    pub(in crate::server) fn at(root: PathBuf) -> RealOs {
        RealOs { root }
    }

    /// The text of the file at `path` under the root, if it can be read.
    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.root.join(path)).ok()
    }
}

impl Os for RealOs {
    fn nofile_soft(&self) -> io::Result<u64> {
        let limit = rustix::process::getrlimit(rustix::process::Resource::Nofile);
        Ok(limit.current.unwrap_or(u64::MAX))
    }

    fn nofile_hard(&self) -> io::Result<u64> {
        let limit = rustix::process::getrlimit(rustix::process::Resource::Nofile);
        Ok(limit.maximum.unwrap_or(u64::MAX))
    }

    fn set_nofile_soft(&self, soft: u64) -> io::Result<()> {
        use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
        let maximum = getrlimit(Resource::Nofile).maximum;
        let current = Some(soft).filter(|&soft| soft != u64::MAX);
        setrlimit(Resource::Nofile, Rlimit { current, maximum }).map_err(io::Error::from)
    }

    #[cfg(target_os = "macos")]
    fn max_files_per_proc(&self) -> Option<u64> {
        kernel_number("kern.maxfilesperproc").ok()
    }

    #[cfg(not(target_os = "macos"))]
    fn max_files_per_proc(&self) -> Option<u64> {
        None
    }

    fn system_file_cap(&self) -> Option<u64> {
        file_cap(&|path| self.read(path))
    }

    #[cfg(target_os = "macos")]
    fn file_table(&self) -> Option<u64> {
        kernel_number("kern.maxfiles").ok()
    }

    #[cfg(not(target_os = "macos"))]
    fn file_table(&self) -> Option<u64> {
        self.read("proc/sys/fs/file-max")
            .as_deref()
            .and_then(number)
    }

    #[cfg(target_os = "linux")]
    fn ram_bytes(&self) -> io::Result<u64> {
        let info = rustix::system::sysinfo();
        ram_of(info.totalram, info.mem_unit)
    }

    #[cfg(target_os = "macos")]
    fn ram_bytes(&self) -> io::Result<u64> {
        kernel_number("hw.memsize").map_err(io::Error::other)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn ram_bytes(&self) -> io::Result<u64> {
        Err(io::Error::other("the RAM is read on Linux and macOS alone"))
    }

    fn memory_cgroup_limit(&self) -> Option<u64> {
        cgroup_limit(&|path| self.read(path))
    }
}

/// The kernel's number `name`, read in this process.
#[cfg(target_os = "macos")]
fn kernel_number(name: &str) -> Result<u64, String> {
    use sysctl::Sysctl as _;
    let text = sysctl::Ctl::new(name)
        .and_then(|ctl| ctl.value_string())
        .map_err(|why| format!("sysctl {name}: {why}"))?;
    number(&text).ok_or_else(|| format!("sysctl {name}: {text:?} is not a number"))
}

/// The number a file or a value of the kernel holds, spaces and the newline left out.
pub(in crate::server) fn number(text: &str) -> Option<u64> {
    text.trim().parse().ok()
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
    total
        .checked_mul(u64::from(unit.max(1)))
        .ok_or_else(|| io::Error::other(format!("sysinfo: {total} units of {unit} bytes overflow")))
}

/// The lower of `fs.file-max` and `fs.nr_open` that `read` can read.
pub(in crate::server) fn file_cap(read: &dyn Fn(&str) -> Option<String>) -> Option<u64> {
    ["proc/sys/fs/file-max", "proc/sys/fs/nr_open"]
        .into_iter()
        .filter_map(|path| read(path).as_deref().and_then(number))
        .min()
}

/// The memory limit of the process's cgroup that `read` finds: the lowest `memory.max` (v2) or
/// `memory.limit_in_bytes` (v1) of the process's cgroup and of each cgroup above it, or `None`
/// when no limit is set (`max`, or a v1 value that stands for none).
pub(in crate::server) fn cgroup_limit(read: &dyn Fn(&str) -> Option<String>) -> Option<u64> {
    let table = read("proc/self/cgroup")?;
    // `id:controllers:path`; a v1 memory hierarchy is the one that bounds memory on a hybrid host.
    let entries: Vec<(&str, &str)> = table
        .lines()
        .filter_map(|line| line.split_once(':')?.1.split_once(':'))
        .collect();
    let v1 = entries
        .iter()
        .find(|(controllers, _)| controllers.split(',').any(|c| c == "memory"))
        .map(|&(_, path)| ("sys/fs/cgroup/memory", path, "memory.limit_in_bytes"));
    let v2 = || {
        entries
            .iter()
            .find(|(controllers, _)| controllers.is_empty())
            .map(|&(_, path)| ("sys/fs/cgroup", path, "memory.max"))
    };
    let (base, path, file) = v1.or_else(v2)?;
    let mut dirs = vec![base.to_owned()];
    let mut dir = base.to_owned();
    for part in path.split('/').filter(|part| !part.is_empty()) {
        dir = format!("{dir}/{part}");
        dirs.push(dir.clone());
    }
    dirs.iter()
        .filter_map(|dir| read(&format!("{dir}/{file}")).as_deref().and_then(number))
        .filter(|&limit| limit < CGROUP_V1_UNLIMITED)
        .min()
}

/// Where a budget was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) enum Source {
    /// The soft `RLIMIT_NOFILE`, raised as far as the machine allows.
    Rlimit,
    /// The soft `RLIMIT_NOFILE` as the process was started with, because it could not be raised,
    /// and why.
    Unraised(String),
    /// `kern.maxfilesperproc`.
    MaxFilesPerProc,
    /// `fs.file-max` or `fs.nr_open`.
    FileMax,
    /// Tierstore's part (half) of the machine's table of open files ([`share`]).
    TableShare,
    /// The cgroup's memory limit.
    Cgroup,
    /// The machine's RAM.
    Ram,
    /// A constant, because the value could not be read, and why.
    Fallback(String),
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Rlimit => f.write_str("rlimit"),
            Source::Unraised(why) => write!(f, "rlimit (not raised: {why})"),
            Source::MaxFilesPerProc => f.write_str("maxfilesperproc"),
            Source::FileMax => f.write_str("file-max"),
            Source::TableShare => f.write_str("table-share"),
            Source::Cgroup => f.write_str("cgroup"),
            Source::Ram => f.write_str("ram"),
            Source::Fallback(why) => write!(f, "fallback (unread: {why})"),
        }
    }
}

/// What stopped the raise of the soft limit of descriptors where it stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) enum Stop {
    /// The hard `RLIMIT_NOFILE`.
    Hard,
    /// `kern.maxfilesperproc`, below the hard limit.
    MaxFilesPerProc,
    /// `fs.file-max` or `fs.nr_open`, below the hard limit.
    FileMax,
    /// The raise failed (the hard limit could not be read, or `setrlimit` refused), and why.
    Failed(String),
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stop::Hard => f.write_str("hard"),
            Stop::MaxFilesPerProc => f.write_str("maxfilesperproc"),
            Stop::FileMax => f.write_str("file-max"),
            Stop::Failed(why) => write!(f, "not raised ({why})"),
        }
    }
}

/// The raise of the soft limit of descriptors at start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) struct Raise {
    /// The soft limit the process was started with.
    pub(in crate::server) was: u64,
    /// The soft limit after the raise: the ceiling, or `was` when it was already there or above,
    /// or when the raise failed.
    pub(in crate::server) now: u64,
    /// What stopped it there.
    pub(in crate::server) stop: Stop,
}

/// Raises the soft limit of descriptors of `os` to the most it allows: the hard limit, lowered to
/// `kern.maxfilesperproc` and to the system's cap of files when they are below it (macOS refuses
/// a soft limit above `kern.maxfilesperproc`, Linux one above `fs.nr_open`). A soft limit at the
/// ceiling or above is kept. An error is the soft limit's own, which could not be read.
pub(in crate::server) fn raise(os: &dyn Os) -> io::Result<Raise> {
    let was = os.nofile_soft()?;
    let hard = match os.nofile_hard() {
        Ok(hard) => hard,
        Err(why) => {
            let stop = Stop::Failed(format!("getrlimit of the hard limit: {why}"));
            return Ok(Raise {
                was,
                now: was,
                stop,
            });
        }
    };
    let ceiling = lower(
        (hard, Stop::Hard),
        os.max_files_per_proc(),
        Stop::MaxFilesPerProc,
    );
    let (ceiling, stop) = lower(ceiling, os.system_file_cap(), Stop::FileMax);
    if was >= ceiling {
        return Ok(Raise {
            was,
            now: was,
            stop,
        });
    }
    match os.set_nofile_soft(ceiling) {
        Ok(()) => Ok(Raise {
            was,
            now: ceiling,
            stop,
        }),
        Err(why) => Ok(Raise {
            was,
            now: was,
            stop: Stop::Failed(format!("setrlimit to {ceiling}: {why}")),
        }),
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
    if !spec.starts_with("s3:") {
        return 0;
    }
    let endpoints = (usize::from(endpoint.is_some()) + more.len()).max(1);
    let slots = endpoints.saturating_mul(per_endpoint.max(1));
    u64::try_from(slots).unwrap_or(u64::MAX)
}

/// The OCI front's bound: `most` (64 when the file leaves it out) if the front listens at all.
fn oci_bound(listen: &[std::net::SocketAddr], most: Option<u32>) -> u64 {
    if listen.is_empty() {
        0
    } else {
        u64::from(most.unwrap_or(crate::server::cli_oci::DEFAULT_OCI_CONNECTIONS))
    }
}

/// `n` as a count of descriptors.
fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

impl Fixed {
    /// The users of descriptors bounded by a constant of the role `settings` start.
    pub(in crate::server) fn of(settings: &Settings) -> Fixed {
        match settings {
            Settings::Storage(cli) => Fixed::node(cli),
            Settings::Combined(combined) => Fixed::node(&combined.node),
            Settings::Cache(cache) => {
                let up = &cache.upstream;
                let per = cache.s3_client.tuning.connections_per_endpoint;
                Fixed {
                    s3_slots: slots(&up.spec, up.endpoint.as_ref(), &up.more_endpoints, per),
                    front: count(cache.front.io.max_connections),
                    oci_front: oci_bound(&cache.oci.listen, cache.oci.max_connections),
                    handoff: cache.handoff.is_some(),
                    staged: cache.fs.as_ref().is_some_and(|fs| fs.put.is_some()),
                }
            }
            Settings::Cold(cold) => {
                let up = &cold.cold;
                let per = cold.s3_client.tuning.connections_per_endpoint;
                Fixed {
                    s3_slots: slots(&up.spec, up.endpoint.as_ref(), &up.more_endpoints, per),
                    front: count(cold.front.io.max_connections),
                    oci_front: oci_bound(&cold.oci.listen, cold.oci.max_connections),
                    handoff: cold.handoff.is_some(),
                    staged: false,
                }
            }
        }
    }

    /// A storage node's: its hot, marks and cold tiers each a pool of their own.
    fn node(cli: &crate::server::cli::Cli) -> Fixed {
        let per = cli.s3_client.tuning.connections_per_endpoint;
        let hot = (cli.hot_endpoint.as_ref(), cli.hot_more_endpoints.as_slice());
        let cold = (
            cli.cold_endpoint.as_ref(),
            cli.cold_more_endpoints.as_slice(),
        );
        let s3_slots = [(&cli.hot, hot), (&cli.hot_marks, hot), (&cli.cold, cold)]
            .into_iter()
            .map(|(spec, (endpoint, more))| slots(spec, endpoint, more, per))
            .fold(0u64, u64::saturating_add);
        Fixed {
            s3_slots,
            front: count(cli.io_tuning.max_connections),
            oci_front: oci_bound(&cli.oci_listen, cli.oci_max_connections),
            handoff: cli.handoff.is_some(),
            staged: false,
        }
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
    /// The total of the descriptors before tierstore's part of the machine's table of open files
    /// lowers it: the soft limit and the per-process caps, the process's own (a hand-over does
    /// not split it).
    pub(in crate::server) own: u64,
    /// The carve-outs from the descriptors, by user, in the order they are logged.
    pub(in crate::server) carves: Vec<(&'static str, u64)>,
    /// The descriptors left out for what is not modelled.
    pub(in crate::server) headroom: u64,
    /// The memory: the lower of RAM and the cgroup's limit, its half, source.
    pub(in crate::server) memory: Read,
    /// The raise of the soft limit of descriptors; `None` when the soft limit could not be read.
    pub(in crate::server) raise: Option<Raise>,
    /// The machine's table of open files; `None` when it cannot be read.
    pub(in crate::server) file_table: Option<u64>,
}

/// The sum of the carve-outs `carves`.
fn sum(carves: &[(&'static str, u64)]) -> u64 {
    carves.iter().fold(0, |sum, (_, n)| sum.saturating_add(*n))
}

/// The lower of `(total, source)` and `cap` (with its source); a tie keeps `total`'s source.
fn lower<S>(total: (u64, S), cap: Option<u64>, source: S) -> (u64, S) {
    match cap {
        Some(cap) if cap < total.0 => (cap, source),
        _ => total,
    }
}

/// The budgets `os` gives a process whose fixed users are `fixed`, once its soft limit of
/// descriptors is raised ([`raise`]).
pub(in crate::server) fn read(os: &dyn Os, fixed: &Fixed) -> Machine {
    let (soft, raise) = match raise(os) {
        Ok(raise) => {
            let source = match &raise.stop {
                Stop::Failed(why) => Source::Unraised(why.clone()),
                _ => Source::Rlimit,
            };
            ((raise.now, source), Some(raise))
        }
        Err(why) => (
            (
                FALLBACK_DESCRIPTORS,
                Source::Fallback(format!("getrlimit: {why}")),
            ),
            None,
        ),
    };
    let total = lower(soft, os.max_files_per_proc(), Source::MaxFilesPerProc);
    let total = lower(total, os.system_file_cap(), Source::FileMax);
    let own = total.0;
    let file_table = os.file_table();
    let (total, source) = lower(total, file_table.map(share), Source::TableShare);
    let sessions = count(crate::server::handoff::MOST_SESSIONS);
    let carves: Vec<(&'static str, u64)> = [
        ("s3", fixed.s3_slots.saturating_mul(2)),
        ("front", fixed.front),
        ("oci_front", fixed.oci_front),
        ("handoff", u64::from(fixed.handoff) * sessions),
        (
            "staged_files",
            u64::from(fixed.staged) * MOST_STAGED.min(total / 8),
        ),
    ]
    .into_iter()
    .filter(|&(_, n)| n > 0)
    .collect();
    let carved = sum(&carves);
    let headroom = HEADROOM_FLOOR.max(total / 100);
    let budget = total
        .saturating_sub(carved)
        .saturating_sub(headroom)
        .max(DESCRIPTORS_FLOOR);
    let ram = match os.ram_bytes() {
        Ok(ram) => (ram, Source::Ram),
        Err(why) => (FALLBACK_RAM, Source::Fallback(format!("RAM: {why}"))),
    };
    let (memory, memory_source) = lower(ram, os.memory_cgroup_limit(), Source::Cgroup);
    // The budget is 500 thousandths of the memory: half.
    let half = memory / 2;
    Machine {
        descriptors: Read {
            total,
            budget,
            source,
        },
        own,
        carves,
        headroom,
        memory: Read {
            total: memory,
            budget: half,
            source: memory_source,
        },
        raise,
        file_table,
    }
}

/// The part of a machine's table of open files of `table` that tierstore budgets from: half, so
/// that the other half is left to the jobs and the system. The two processes of a hand-over split
/// it while both run (the manager's `begin_overlap`).
pub(in crate::server) fn share(table: u64) -> u64 {
    table / TABLE_PART
}

impl Machine {
    /// The sum of the carve-outs.
    pub(in crate::server) fn carved(&self) -> u64 {
        sum(&self.carves)
    }

    /// The carve-out of `user`; 0 for a user the process does not have.
    fn carved_for(&self, user: &str) -> u64 {
        let of_user = self.carves.iter().filter(|(u, _)| *u == user);
        of_user.fold(0, |total, (_, n)| total.saturating_add(*n))
    }

    /// Logs one line for each budget read at start (the descriptors, the memory and the tree lists),
    /// one for each bound of a table derived from them, with the bytes of an entry, the table's
    /// part of the memory and, for the put directory's directories, the descriptors' budget, and
    /// one for each carve-out, and a warning when the carve-outs take
    /// more than half of the descriptors. The line of the descriptors also says the raise of the
    /// soft limit (before, after, and what stopped it there) and the machine's table of open files
    /// with tierstore's part of it.
    pub(in crate::server) fn log(&self) {
        let d = &self.descriptors;
        let raise = self.raise.as_ref();
        tracing::info!(
            resource = Resource::Descriptors.label(),
            budget = d.budget,
            unit = Resource::Descriptors.unit(),
            source = %d.source,
            total = d.total,
            headroom = self.headroom,
            soft_was = raise.map(|raise| raise.was),
            soft = raise.map(|raise| raise.now),
            soft_stop = raise.map(|raise| tracing::field::display(&raise.stop)),
            file_table = self.file_table,
            share = self.file_table.map(share),
            "tierstore: the budget of a resource"
        );
        let m = &self.memory;
        tracing::info!(
            resource = Resource::Memory.label(),
            budget = m.budget,
            unit = Resource::Memory.unit(),
            source = %m.source,
            total = m.total,
            "tierstore: the budget of a resource"
        );
        let (lists, source) = self.tree_lists();
        tracing::info!(
            resource = Resource::TreeLists.label(),
            budget = lists,
            unit = Resource::TreeLists.unit(),
            source = %source,
            "tierstore: the budget of a resource"
        );
        for bound in self.bounds() {
            let resource = bound.table.resource();
            tracing::info!(
                resource = resource.label(),
                budget = bound.most,
                unit = resource.unit(),
                source = %bound.by,
                entry_bytes = bound.table.entry_bytes(),
                share = bound.share,
                descriptors = bound.descriptors,
                "tierstore: the budget of a resource"
            );
        }
        for (user, n) in &self.carves {
            tracing::info!(
                resource = Resource::Descriptors.label(),
                user = *user,
                carved = *n,
                "tierstore: a carve-out of a budget"
            );
        }
        if self.carved() > d.total / 2 {
            tracing::warn!(
                carved = self.carved(),
                total = d.total,
                "tierstore: the carve-outs take more than half of the descriptors"
            );
        }
    }

    /// The budget of the tree lists the mount provider's preparations hold, and its source: an
    /// eighth of the memory budget, or the largest list a preparation reads if that is more.
    fn tree_lists(&self) -> (u64, &'static str) {
        let share = self.memory.budget / TREE_LISTS_PART;
        let largest = crate::MAX_TREE_LIST_BYTES as u64;
        if share >= largest {
            (share, "memory")
        } else {
            (largest, "the largest tree list")
        }
    }

    /// The bounds of the tables derived from the memory budget and the descriptors' budget
    /// (`limits_tables.rs`), in the order of [`Table::ALL`].
    pub(in crate::server) fn bounds(&self) -> [Bound; 4] {
        Table::ALL.map(|table| tables::derive(table, self.memory.budget, self.descriptors.budget))
    }

    /// The budget of the elastic pool of a total of `total` descriptors as the manager is given
    /// it: less the headroom, the floor kept, with the carve-outs, which the manager takes out of
    /// the budget it is given itself.
    fn given(&self, total: u64) -> u64 {
        let floor = self.carved().saturating_add(DESCRIPTORS_FLOOR);
        total.saturating_sub(self.headroom).max(floor)
    }

    /// The manager of these budgets, with the carve-outs taken and the bounds of the tables
    /// ([`Machine::bounds`]) as the budgets of their resources. The descriptors' budget is
    /// tierstore's part of the machine's table of open files, which a hand-over splits, and their
    /// process's own limit is the rest of the total, which it does not: alone, the budget used is
    /// that of the elastic pool ([`Read::budget`]).
    pub(in crate::server) fn manager(&self) -> Manager {
        let d = &self.descriptors;
        let table = self
            .file_table
            .map_or(u64::MAX, |table| self.given(share(table)));
        let manager = Manager::builder()
            .budget(Resource::Descriptors, table, d.source.to_string())
            .process_limit(Resource::Descriptors, self.given(self.own))
            .budget(
                Resource::Memory,
                self.memory.budget,
                self.memory.source.to_string(),
            )
            .budget(
                Resource::TreeLists,
                self.tree_lists().0,
                self.tree_lists().1,
            )
            // The connections' budgets are the bounds their carve-outs are made of (two
            // descriptors for each S3 slot, one for each front connection), so the two never
            // disagree.
            .budget(
                Resource::S3Connections,
                self.carved_for("s3") / 2,
                "settings",
            )
            .budget(
                Resource::FrontConnections,
                self.carved_for("front")
                    .saturating_add(self.carved_for("oci_front")),
                "settings",
            )
            // The detached calls: the S3 front's slots and, with an OCI front, its own as many.
            .budget(
                Resource::DetachedSlots,
                count(MAX_DETACHED) * (1 + u64::from(self.carved_for("oci_front") > 0)),
                "constant",
            )
            // A mount that waits for room makes it on the blocking pool, never on the runtime.
            .blocking(Arc::new(crate::blocking::WorkLane));
        // The bounds of the tables, which their holders take from here when they are made.
        let manager = self
            .bounds()
            .iter()
            .fold(manager, |builder, bound| {
                builder.budget(bound.table.resource(), bound.most, bound.by.to_string())
            })
            .build();
        for (user, n) in &self.carves {
            manager.carve(Resource::Descriptors, user, *n);
        }
        manager
    }
}

/// Raises the process's soft limit of descriptors, reads the budgets of the role `settings`
/// start, logs them, and makes the process's manager of them, once, before any role starts; a
/// second call gives the manager of the first.
pub(in crate::server) fn install(settings: &Settings) -> &'static Manager {
    MANAGER.get_or_init(|| {
        let machine = read(&RealOs::host(), &Fixed::of(settings));
        machine.log();
        machine.manager()
    })
}

/// The process's manager: the one [`install`] made, or one that bounds nothing.
pub(in crate::server) fn manager() -> &'static Manager {
    MANAGER.get_or_init(Manager::unlimited)
}

static MANAGER: OnceLock<Manager> = OnceLock::new();

/// The families of `manager` that `/metricz` shows now: the budgets of the descriptors, the
/// memory, the tables whose bounds the start derives ([`Table`]) and every resource an adopter
/// charges or a holder reports at each export (the connections) (`tierstore_resource_budget`),
/// in the order of the resources, the source of each of the budgets read or derived at start
/// (`tierstore_resource_budget_source`, one sample of 1 labelled with it), the carve-outs
/// (`tierstore_resource_carved`), and the rest of the account of each resource an adopter charges:
/// what is held (`tierstore_resource_held`), in use (`tierstore_resource_in_use`) and unused
/// (`tierstore_resource_unused`), the peak of in use (`tierstore_resource_in_use_peak`), the waits
/// (`tierstore_resource_waits_total`), the refusals (`tierstore_resource_refusals_total`) and
/// whether its sweep backs off (`tierstore_resource_sweep_stuck`). The descriptors and the memory
/// are shown whole only once an adopter charges them (the read path's pack entries): a carve-out
/// alone marks their accounts, and they hold nothing then.
pub(in crate::server) fn render(manager: &Manager) -> String {
    let snapshot = manager.snapshot();
    let mut text = format!(
        "# HELP {BUDGET} The budget of each resource: the limit read at start, less the \
         carve-outs and the headroom, the bound of a table derived from the memory, or the bound \
         the settings give.\n# TYPE {BUDGET} gauge\n"
    );
    let charged: Vec<Row> = snapshot
        .rows
        .into_iter()
        .filter(|row| !SHOWN.contains(&row.resource) || manager.is_adopted(row.resource))
        .collect();
    for resource in Resource::ALL {
        let budget = match charged.iter().find(|row| row.resource == resource) {
            Some(row) => row.budget,
            None if read_at_start(resource) => manager.row(resource).budget,
            None => continue,
        };
        text.push_str(&format!("{BUDGET}{{resource=\"{resource}\"}} {budget}\n"));
    }
    text.push_str(&format!(
        "# HELP {BUDGET_SOURCE} Where the budget of each resource read or derived at start came \
         from, as the start logs it.\n# TYPE {BUDGET_SOURCE} gauge\n"
    ));
    for resource in Resource::ALL.into_iter().filter(|&r| read_at_start(r)) {
        let source = label(&manager.row(resource).source);
        text.push_str(&format!(
            "{BUDGET_SOURCE}{{resource=\"{resource}\",source=\"{source}\"}} 1\n"
        ));
    }
    let carves = snapshot.carves;
    if !carves.is_empty() {
        text.push_str(&format!(
            "# HELP {CARVED} What is taken out of each budget for a user bounded by a constant.\n\
             # TYPE {CARVED} gauge\n"
        ));
    }
    for (resource, user, n) in carves {
        text.push_str(&format!(
            "{CARVED}{{resource=\"{resource}\",user=\"{user}\"}} {n}\n"
        ));
    }
    // The other families of the accounts charged or read from their holders; their budgets
    // are above.
    let accounts = Snapshot {
        rows: charged,
        carves: Vec::new(),
    };
    text.push_str(&accounts.render_usage());
    text
}

/// The resources whose budgets `/metricz` shows whether or not anything is charged against them,
/// beside the tables ([`Table`]), and whose accounts it shows only once an adopter charges them.
const SHOWN: [Resource; 2] = [Resource::Descriptors, Resource::Memory];

/// Whether the budget of `resource` is one a start reads or derives, which `/metricz` shows with
/// its source whether or not anything is charged against it: the descriptors', the memory's and
/// the bounds of the tables.
fn read_at_start(resource: Resource) -> bool {
    SHOWN.contains(&resource) || Table::ALL.iter().any(|table| table.resource() == resource)
}

/// `text` as the value of a label of the text format: its backslashes, quotes and newlines
/// escaped.
fn label(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// The bounds of the tables, derived from the budgets.
#[path = "limits_tables.rs"]
pub(in crate::server) mod tables;

#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;
