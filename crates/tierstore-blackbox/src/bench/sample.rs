//! What a pass is sampled with, before and after: the node's counters, the upstream's request
//! counts, the CPU of the node, of `fake-s3` and of the bench itself, the node's disk bytes and
//! the scratch's device. What cannot be read is reported as unavailable and fails nothing.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use super::counters::{self, Series};
use super::procfs::{self, Cpu, Disk};

/// The methods `UPSTREAM` lines name first, in this order.
const METHODS: [&str; 6] = ["get", "head", "put", "post", "delete", "other"];

/// The most threads of the node a report names.
const TOP_THREADS: usize = 8;

/// The request counts of fake-s3's `stats` answer, by method.
pub(super) type Requests = BTreeMap<String, u64>;

/// Where a sample is read from.
#[derive(Clone, Debug)]
pub(super) struct Probes {
    pub node_pid: Option<u32>,
    pub fake_pid: Option<u32>,
    /// The node's address, for its `/metricz`.
    pub metrics: String,
    /// The upstream's control socket, for its request counts.
    pub control: Option<PathBuf>,
    /// The device of the scratch directory.
    pub device: Option<(u32, u32)>,
    /// The clock ticks a second of the times in `/proc`.
    pub hz: u64,
}

/// One reading of everything a pass reports on.
#[derive(Debug, Default)]
pub(super) struct Sample {
    node: Option<Cpu>,
    fake: Option<Cpu>,
    me: Option<Cpu>,
    io: Option<(u64, u64)>,
    disk: Option<Disk>,
    counters: Option<Series>,
    requests: Option<Requests>,
}

/// The `requests_<method>=<n>` words of fake-s3's `stats` answer, by method.
pub(super) fn parse_requests(answer: &str) -> Option<Requests> {
    let counts: Requests = answer
        .split_whitespace()
        .filter_map(|word| word.strip_prefix("requests_")?.split_once('='))
        .filter_map(|(method, n)| Some((method.to_owned(), n.parse().ok()?)))
        .collect();
    (!counts.is_empty()).then_some(counts)
}

impl Sample {
    /// Reads everything `probes` names.
    pub(super) async fn take(probes: &Probes) -> Self {
        let requests = match &probes.control {
            Some(control) => crate::live::control_line(control, "stats").await.ok(),
            None => None,
        };
        Self {
            node: probes.node_pid.and_then(|pid| procfs::read_cpu(pid).ok()),
            fake: probes.fake_pid.and_then(|pid| procfs::read_cpu(pid).ok()),
            me: procfs::read_cpu(std::process::id()).ok(),
            io: probes.node_pid.and_then(|pid| procfs::read_io(pid).ok()),
            disk: probes
                .device
                .and_then(|(major, minor)| procfs::read_disk(major, minor).ok()),
            counters: counters::fetch(&probes.metrics).await.ok(),
            requests: requests.as_deref().and_then(parse_requests),
        }
    }
}

/// `name=<seconds>` of the ticks of `before` to `after`, the cores they make over `wall`, or `n/a`.
fn cpu_words(
    name: &str,
    before: &Option<Cpu>,
    after: &Option<Cpu>,
    probes: &Probes,
    wall: Duration,
) -> String {
    let (Some(before), Some(after)) = (before, after) else {
        return format!("{name}_cpu_s=n/a {name}_cores=n/a");
    };
    let seconds = after.total.saturating_sub(before.total) as f64 / probes.hz as f64;
    let cores = seconds / wall.as_secs_f64().max(f64::EPSILON);
    format!("{name}_cpu_s={seconds:.2} {name}_cores={cores:.2}")
}

/// The threads of `after` that used the most CPU since `before`, as `name/tid=seconds`, the most
/// first, at most [`TOP_THREADS`]; those that used none are left out.
fn top_threads(before: &Cpu, after: &Cpu, hz: u64) -> Vec<String> {
    let mut used: Vec<(u64, u32, &str)> = after
        .threads
        .iter()
        .map(|(tid, (name, ticks))| {
            let was = before.threads.get(tid).map_or(0, |(_, ticks)| *ticks);
            (ticks.saturating_sub(was), *tid, name.as_str())
        })
        .filter(|(ticks, _, _)| *ticks > 0)
        .collect();
    used.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    used.into_iter()
        .take(TOP_THREADS)
        .map(|(ticks, tid, name)| format!("{name}/{tid}={:.2}s", ticks as f64 / hz as f64))
        .collect()
}

/// The change of each count of the upstream's requests, `method=<n>`, in the order of the names.
fn upstream_words(before: &Requests, after: &Requests) -> String {
    let mut counts: Vec<(&String, &u64)> = after.iter().collect();
    counts.sort_by_key(|(method, _)| {
        let rank = METHODS.iter().position(|first| *first == method.as_str());
        (rank.unwrap_or(METHODS.len()), (*method).clone())
    });
    let words: Vec<String> = counts
        .into_iter()
        .map(|(method, n)| {
            format!(
                "{method}={}",
                n.saturating_sub(before.get(method).copied().unwrap_or(0))
            )
        })
        .collect();
    words.join(" ")
}

/// `name=<change>` of a counter of the node's disk or of the device, or `n/a`.
fn change(name: &str, before: Option<u64>, after: Option<u64>) -> String {
    match (before, after) {
        (Some(before), Some(after)) => format!("{name}={}", after.saturating_sub(before)),
        _ => format!("{name}=n/a"),
    }
}

/// The lines that report a pass from the samples before and after it, `wall` apart: the node's
/// counters, the upstream's requests, the CPU, the busiest threads of the node, and the disk.
pub(super) fn report(
    pass: &str,
    before: &Sample,
    after: &Sample,
    probes: &Probes,
    wall: Duration,
) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(match (&before.counters, &after.counters) {
        (Some(was), Some(now)) => counters::line(pass, &counters::delta(was, now)),
        _ => format!("COUNTERS {pass} unavailable"),
    });
    lines.push(match (&before.requests, &after.requests) {
        (Some(was), Some(now)) => format!("UPSTREAM {pass} {}", upstream_words(was, now)),
        _ => format!("UPSTREAM {pass} unavailable"),
    });
    lines.push(format!(
        "CPU {pass} wall_s={:.3} {} {} {}",
        wall.as_secs_f64(),
        cpu_words("node", &before.node, &after.node, probes, wall),
        cpu_words("fake", &before.fake, &after.fake, probes, wall),
        cpu_words("bench", &before.me, &after.me, probes, wall),
    ));
    lines.push(match (&before.node, &after.node) {
        (Some(was), Some(now)) => {
            let top = top_threads(was, now, probes.hz);
            format!(
                "THREADS {pass} node {}",
                if top.is_empty() {
                    "idle".to_owned()
                } else {
                    top.join(" ")
                }
            )
        }
        _ => format!("THREADS {pass} node unavailable"),
    });
    let read = |sample: &Sample| sample.io.map(|(read, _)| read);
    let written = |sample: &Sample| sample.io.map(|(_, written)| written);
    let (disk_read, disk_written, io_ms) = (
        |sample: &Sample| sample.disk.map(|disk| disk.sectors_read),
        |sample: &Sample| sample.disk.map(|disk| disk.sectors_written),
        |sample: &Sample| sample.disk.map(|disk| disk.io_ms),
    );
    let io = |name, get: &dyn Fn(&Sample) -> Option<u64>| change(name, get(before), get(after));
    lines.push(format!(
        "DISK {pass} {} {} {} {} {}",
        io("node_read_bytes", &read),
        io("node_write_bytes", &written),
        io("dev_sectors_read", &disk_read),
        io("dev_sectors_written", &disk_written),
        io("dev_io_ms", &io_ms),
    ));
    lines
}

#[cfg(test)]
#[path = "sample_tests.rs"]
mod tests;
