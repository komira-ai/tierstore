//! What the bench reads of the machine from `/proc`: the CPU time of each thread of a process,
//! the bytes a process read from and wrote to its disk, the counters of the block device that
//! holds the scratch directory, and the machine's memory and kernel.

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

/// The CPU ticks (user and system) of each thread of a process, by thread id, with its name.
pub(super) type Threads = BTreeMap<u32, (String, u64)>;

/// The name and the CPU ticks (user and system) in the text of `/proc/<pid>/task/<tid>/stat`. The
/// name is between the first `(` and the last `)`, and may hold spaces and parentheses.
pub(super) fn parse_stat(text: &str) -> Option<(String, u64)> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let name = text.get(open + 1..close)?;
    // After the name: state, then the fields from the 4th; utime and stime are the 14th and 15th.
    let fields: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some((name.to_owned(), utime + stime))
}

/// The bytes read and written, `read_bytes` and `write_bytes`, in the text of `/proc/<pid>/io`.
pub(super) fn parse_io(text: &str) -> Option<(u64, u64)> {
    let field = |name: &str| {
        let line = text.lines().find_map(|line| line.strip_prefix(name))?;
        line.trim().parse().ok()
    };
    Some((field("read_bytes:")?, field("write_bytes:")?))
}

/// What `/proc/diskstats` counts of one block device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Disk {
    pub sectors_read: u64,
    pub sectors_written: u64,
    /// The milliseconds the device had a request in flight.
    pub io_ms: u64,
}

/// The counters of the device `major:minor` in the text of `/proc/diskstats`.
pub(super) fn parse_diskstats(text: &str, major: u32, minor: u32) -> Option<Disk> {
    let line = text.lines().find_map(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let ids = (
            words.first()?.parse::<u32>().ok()?,
            words.get(1)?.parse::<u32>().ok()?,
        );
        (ids == (major, minor)).then_some(words)
    })?;
    // After the device's name: reads completed, merged, sectors, ms; writes the same; in flight;
    // the milliseconds with a request in flight.
    let at = |index: usize| line.get(index)?.parse::<u64>().ok();
    Some(Disk {
        sectors_read: at(5)?,
        sectors_written: at(9)?,
        io_ms: at(12)?,
    })
}

/// `MemTotal` of the text of `/proc/meminfo`, in KiB.
pub(super) fn parse_mem_total(text: &str) -> Option<u64> {
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))?;
    line.split_whitespace().next()?.parse().ok()
}

/// The CPU a process used: its ticks altogether (those of threads that ended too) and each live
/// thread's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Cpu {
    pub total: u64,
    pub threads: Threads,
}

/// The CPU of the process `pid`.
///
/// # Errors
/// The process has no `/proc/<pid>/stat` or `/proc/<pid>/task`.
pub(super) fn read_cpu(pid: u32) -> Result<Cpu, String> {
    read_cpu_in(Path::new("/proc"), pid)
}

/// [`read_cpu`] of the process files under `proc`, which is `/proc` on a machine.
fn read_cpu_in(proc: &Path, pid: u32) -> Result<Cpu, String> {
    let path = proc.join(pid.to_string()).join("stat");
    let shown = path.display();
    let text = std::fs::read_to_string(&path).map_err(|why| format!("{shown}: {why}"))?;
    let (_, total) = parse_stat(&text).ok_or_else(|| format!("{shown} has no CPU times"))?;
    Ok(Cpu {
        total,
        threads: read_threads(proc, pid)?,
    })
}

/// The CPU ticks of each thread of the process `pid`. A thread that ends while they are read is
/// left out.
///
/// # Errors
/// The process has no `/proc/<pid>/task`.
fn read_threads(proc: &Path, pid: u32) -> Result<Threads, String> {
    let dir = proc.join(pid.to_string()).join("task");
    let entries = std::fs::read_dir(&dir).map_err(|why| format!("{}: {why}", dir.display()))?;
    let mut threads = Threads::new();
    for entry in entries.filter_map(Result::ok) {
        let Some(tid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let stat = std::fs::read_to_string(entry.path().join("stat"));
        if let Some(parsed) = stat.ok().and_then(|text| parse_stat(&text)) {
            threads.insert(tid, parsed);
        }
    }
    Ok(threads)
}

/// The bytes the process `pid` read from and wrote to its disk.
///
/// # Errors
/// `/proc/<pid>/io` cannot be read or has no such counters.
pub(super) fn read_io(pid: u32) -> Result<(u64, u64), String> {
    read_io_in(Path::new("/proc"), pid)
}

/// [`read_io`] of the process files under `proc`, which is `/proc` on a machine.
fn read_io_in(proc: &Path, pid: u32) -> Result<(u64, u64), String> {
    let path = proc.join(pid.to_string()).join("io");
    let shown = path.display();
    let text = std::fs::read_to_string(&path).map_err(|why| format!("{shown}: {why}"))?;
    parse_io(&text).ok_or_else(|| format!("{shown} has no read_bytes and write_bytes"))
}

/// The counters of the block device `major:minor`.
///
/// # Errors
/// `/proc/diskstats` cannot be read or has no such device.
pub(super) fn read_disk(major: u32, minor: u32) -> Result<Disk, String> {
    read_disk_in(Path::new("/proc/diskstats"), major, minor)
}

/// [`read_disk`] of the counters in the file `stats`, which is `/proc/diskstats` on a machine.
fn read_disk_in(stats: &Path, major: u32, minor: u32) -> Result<Disk, String> {
    let shown = stats.display();
    let text = std::fs::read_to_string(stats).map_err(|why| format!("{shown}: {why}"))?;
    parse_diskstats(&text, major, minor)
        .ok_or_else(|| format!("{shown} has no device {major}:{minor}"))
}

/// The major and minor number of the device that holds `path`.
///
/// # Errors
/// `path` cannot be looked at.
pub(super) fn device_of(path: &Path) -> Result<(u32, u32), String> {
    let dev = std::fs::metadata(path)
        .map_err(|why| format!("{}: {why}", path.display()))?
        .dev();
    Ok((rustix::fs::major(dev), rustix::fs::minor(dev)))
}

/// The bytes free to an ordinary user on the file system that holds `path`.
///
/// # Errors
/// `statvfs` failed.
pub(super) fn free_bytes(path: &Path) -> Result<u64, String> {
    rustix::fs::statvfs(path)
        .map(|fs| fs.f_bavail.saturating_mul(fs.f_frsize))
        .map_err(|why| format!("statvfs of {}: {why}", path.display()))
}

/// The machine's facts a report starts with: processors, kernel, memory.
pub(super) fn machine() -> String {
    machine_in(Path::new("/proc"))
}

/// [`machine`] of the files under `proc`, which is `/proc` on a machine.
fn machine_in(proc: &Path) -> String {
    let cpus = std::thread::available_parallelism().map_or(0, std::num::NonZero::get);
    let kernel = std::fs::read_to_string(proc.join("sys/kernel/osrelease"))
        .map_or_else(|_| "unknown".to_owned(), |text| text.trim().to_owned());
    let memory = std::fs::read_to_string(proc.join("meminfo"))
        .ok()
        .and_then(|text| parse_mem_total(&text))
        .map_or_else(|| "unknown".to_owned(), |kib| kib.to_string());
    format!("available_parallelism={cpus} kernel={kernel} mem_total_kib={memory}")
}

#[cfg(test)]
#[path = "procfs_tests.rs"]
mod tests;
