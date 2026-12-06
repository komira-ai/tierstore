//! The passes of the bench and the rows they print. A pass is a piece of work done by the
//! clients of [`super::client`] against the node's front (the node arm) and `fake-s3` (the direct
//! arm), with the samples of [`super::sample`] taken before and after it. No pass judges a time.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use objstore_s3::ObjectKey;
use objstore_s3::s3::S3Store;

use super::client;
use super::data;
use super::plan::Plan;
use super::sample::{Probes, Sample, report};
use super::stats::{Row, Summary, ms, pair_line};
use crate::clock::Stopwatch;

/// The bytes a read of a cache file asks for at a time: as the node reads its files today.
const DISK_READ: usize = 8 << 20;

/// One of the two ways to the same bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    Node,
    Direct,
}

impl Arm {
    fn name(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Direct => "direct",
        }
    }

    /// The arms of the `i`th iteration of a paired pass, the first one first: the arm that goes
    /// first alternates.
    fn order(i: u32) -> [Self; 2] {
        if i.is_multiple_of(2) {
            [Self::Node, Self::Direct]
        } else {
            [Self::Direct, Self::Node]
        }
    }
}

/// An object of the upstream: its key and the seed of its bytes.
pub(super) type Seeded = (ObjectKey, u64);

/// What the passes run against.
pub(super) struct Targets {
    /// The client of the node's S3 front.
    pub node: Arc<S3Store>,
    /// The client of `fake-s3`, the upstream itself.
    pub direct: Arc<S3Store>,
    pub plan: Plan,
    /// The directory of the node's cache.
    pub cache: PathBuf,
}

impl Targets {
    fn store(&self, arm: Arm) -> &Arc<S3Store> {
        match arm {
            Arm::Node => &self.node,
            Arm::Direct => &self.direct,
        }
    }

    /// Writes the `count` objects `cas/bench/<kind>/<i>` straight into the upstream: they and
    /// their seeds.
    pub(super) async fn seed(&self, kind: &str, count: u32) -> Result<Vec<Seeded>, String> {
        let mut seeded = Vec::new();
        for i in 0..count {
            let name = format!("cas/bench/{kind}/{i}");
            let seed = data::seed_of(&name);
            let bytes = Bytes::from(data::object(seed, self.plan.object_bytes as usize));
            let key = client::key(&name)?;
            client::put(&self.direct, &key, &bytes).await?;
            seeded.push((key, seed));
        }
        Ok(seeded)
    }
}

/// The times of a paired pass, in milliseconds, by arm, in the order of the iterations.
#[derive(Debug, Default)]
struct Pair {
    node: Vec<f64>,
    direct: Vec<f64>,
}

impl Pair {
    fn push(&mut self, arm: Arm, time: Duration) {
        match arm {
            Arm::Node => self.node.push(ms(time)),
            Arm::Direct => self.direct.push(ms(time)),
        }
    }

    /// The two rows and the line of the pairs.
    fn lines(&self, pass: &'static str, bytes: u64) -> Vec<String> {
        let mut lines = Vec::new();
        for (arm, times) in [(Arm::Node, &self.node), (Arm::Direct, &self.direct)] {
            if let Some(summary) = Summary::of(times) {
                let wall_ms = times.iter().sum();
                let bytes = bytes * times.len() as u64;
                lines.push(
                    Row {
                        pass,
                        arm: arm.name(),
                        summary,
                        wall_ms,
                        bytes,
                    }
                    .to_string(),
                );
            }
        }
        lines.extend(pair_line(pass, &self.node, &self.direct));
        lines
    }
}

/// `put-8m`: a PUT of one object for each arm, to fresh keys, the arms alternating.
async fn put_pass(t: &Targets) -> Result<Vec<String>, String> {
    let mut pair = Pair::default();
    for i in 0..t.plan.put_count {
        let name = format!("cas/bench/put/{i}");
        let bytes = Bytes::from(data::object(
            data::seed_of(&name),
            t.plan.object_bytes as usize,
        ));
        for arm in Arm::order(i) {
            let key = client::key(&format!("cas/bench/put/{}/{i}", arm.name()))?;
            pair.push(arm, client::put(t.store(arm), &key, &bytes).await?);
        }
    }
    Ok(pair.lines("put-8m", t.plan.object_bytes))
}

/// Reads back from the upstream each object the node took a PUT of, and checks its bytes.
async fn check_puts(t: &Targets) -> Result<String, String> {
    for i in 0..t.plan.put_count {
        let seed = data::seed_of(&format!("cas/bench/put/{i}"));
        let key = client::key(&format!("cas/bench/put/node/{i}"))?;
        client::get(&t.direct, &key, seed, t.plan.object_bytes).await?;
    }
    Ok(format!(
        "CHECK put-8m {} objects put through the node read back from the upstream with their bytes",
        t.plan.put_count
    ))
}

/// `miss-8m`: a whole GET of each seeded object through the node (a miss) and straight from the
/// upstream, the arms alternating.
async fn miss_pass(t: &Targets, objects: &[Seeded]) -> Result<Vec<String>, String> {
    let mut pair = Pair::default();
    for (i, (key, seed)) in objects.iter().enumerate() {
        for arm in Arm::order(i as u32) {
            pair.push(
                arm,
                client::get(t.store(arm), key, *seed, t.plan.object_bytes).await?,
            );
        }
    }
    Ok(pair.lines("miss-8m", t.plan.object_bytes))
}

/// One round of the 16-reader passes: `lanes` readers at once, the `i`th taking the objects whose
/// index is `i` modulo `lanes`, each read whole in turn. The time of each read and the round's.
async fn round(
    store: &Arc<S3Store>,
    objects: &Arc<Vec<Seeded>>,
    lanes: usize,
    len: u64,
) -> Result<(Vec<f64>, Duration), String> {
    let clock = Stopwatch::start();
    let mut tasks = Vec::new();
    for lane in 0..lanes {
        let (store, objects) = (Arc::clone(store), Arc::clone(objects));
        tasks.push(tokio::spawn(async move {
            let mut times = Vec::new();
            for (key, seed) in objects.iter().skip(lane).step_by(lanes) {
                times.push(ms(client::get(&store, key, *seed, len).await?));
            }
            Ok::<_, String>(times)
        }));
    }
    let mut times = Vec::new();
    let mut failed = None;
    for task in tasks {
        match joined(task, "a reader").await {
            Ok(lane) => times.extend(lane),
            Err(why) => failed = failed.or(Some(why)),
        }
    }
    let wall = clock.elapsed();
    failed.map_or(Ok((times, wall)), Err)
}

/// The outcome of the task or thread `work`, or that it `what` ended without one (it panicked or
/// was cancelled).
pub(super) async fn joined<T>(
    work: tokio::task::JoinHandle<Result<T, String>>,
    what: &str,
) -> Result<T, String> {
    work.await.map_err(|why| format!("{what} ended: {why}"))?
}

/// A 16-reader pass: `rounds` rounds against `arm`, the cache's files evicted from the page cache
/// before each round when `cold`. The row.
async fn lanes_pass(
    t: &Targets,
    pass: &'static str,
    arm: Arm,
    objects: &Arc<Vec<Seeded>>,
    rounds: u32,
    cold: bool,
) -> Result<Vec<String>, String> {
    let lanes = (t.plan.readers as usize).min(objects.len()).max(1);
    let (mut times, mut wall) = (Vec::new(), Duration::ZERO);
    for _ in 0..rounds {
        if cold {
            evict(&t.cache).await?;
        }
        let (round_times, round_wall) =
            round(t.store(arm), objects, lanes, t.plan.object_bytes).await?;
        times.extend(round_times);
        wall += round_wall;
    }
    let row = Summary::of(&times).map(|summary| Row {
        pass,
        arm: arm.name(),
        summary,
        wall_ms: ms(wall),
        bytes: t.plan.object_bytes * times.len() as u64,
    });
    Ok(row.iter().map(ToString::to_string).collect())
}

/// The regular files under `dir`, each with its size.
fn files_under(dir: &Path) -> Result<Vec<(PathBuf, u64)>, String> {
    let mut files = Vec::new();
    let mut todo = vec![dir.to_owned()];
    while let Some(next) = todo.pop() {
        let said = |why: std::io::Error| format!("{}: {why}", next.display());
        for entry in std::fs::read_dir(&next)
            .map_err(said)?
            .filter_map(Result::ok)
        {
            let kind = entry.file_type().map_err(said)?;
            if kind.is_dir() {
                todo.push(entry.path());
            } else if kind.is_file() {
                files.push((entry.path(), entry.metadata().map_err(said)?.len()));
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Takes every regular file under `dir` out of the page cache (written to the disk first, since a
/// page not yet written stays): how many files and bytes.
fn evict_files(dir: &Path) -> Result<(usize, u64), String> {
    let files = files_under(dir)?;
    for (path, _) in &files {
        evict_file(path, drop_pages)?;
    }
    Ok((files.len(), files.iter().map(|(_, len)| len).sum()))
}

/// Tells the kernel it may drop the cached pages of `file`.
fn drop_pages(file: &std::fs::File) -> rustix::io::Result<()> {
    rustix::fs::fadvise(file, 0, None, rustix::fs::Advice::DontNeed)
}

/// Writes the file `path` to the disk and then has `advise` drop its pages from the page cache.
fn evict_file(
    path: &Path,
    advise: fn(&std::fs::File) -> rustix::io::Result<()>,
) -> Result<(), String> {
    let said = |why: &dyn std::fmt::Display| format!("evicting {}: {why}", path.display());
    let file = std::fs::File::open(path).map_err(|why| said(&why))?;
    file.sync_all().map_err(|why| said(&why))?;
    advise(&file).map_err(|why| said(&why))
}

/// [`evict_files`] on a thread of its own.
async fn evict(dir: &Path) -> Result<(usize, u64), String> {
    let dir = dir.to_owned();
    joined(
        tokio::task::spawn_blocking(move || evict_files(&dir)),
        "the eviction",
    )
    .await
}

/// Reads the whole of `path` with reads of [`DISK_READ`] bytes at a given offset: its length.
fn read_file(path: &Path) -> Result<u64, String> {
    use std::os::unix::fs::FileExt as _;
    let said = |why: std::io::Error| format!("{}: {why}", path.display());
    let file = std::fs::File::open(path).map_err(said)?;
    let mut buf = vec![0u8; DISK_READ];
    let mut at = 0u64;
    loop {
        let n = file.read_at(&mut buf, at).map_err(said)?;
        if n == 0 {
            return Ok(at);
        }
        at += n as u64;
    }
}

/// `disk-c16`: after an eviction, `lanes` threads each read their share of the cache's files whole
/// (the `i`th takes the files whose index is `i` modulo `lanes`), with no tierstore involved. The row.
async fn disk_pass(t: &Targets) -> Result<Vec<String>, String> {
    let files = files_under(&t.cache)?;
    if files.is_empty() {
        return Err(format!(
            "the cache directory {} holds no file to read",
            t.cache.display()
        ));
    }
    evict(&t.cache).await?;
    let lanes = (t.plan.readers as usize).min(files.len()).max(1);
    let files = Arc::new(files);
    let clock = Stopwatch::start();
    let mut threads = Vec::new();
    for lane in 0..lanes {
        let files = Arc::clone(&files);
        threads.push(tokio::task::spawn_blocking(move || {
            let mut times = Vec::new();
            let mut bytes = 0;
            for (path, _) in files.iter().skip(lane).step_by(lanes) {
                let clock = Stopwatch::start();
                bytes += read_file(path)?;
                times.push(ms(clock.elapsed()));
            }
            Ok::<_, String>((times, bytes))
        }));
    }
    let (mut times, mut bytes) = (Vec::new(), 0);
    for thread in threads {
        let (lane, read) = joined(thread, "a reader").await?;
        times.extend(lane);
        bytes += read;
    }
    let wall = clock.elapsed();
    let row = Summary::of(&times).map(|summary| Row {
        pass: "disk-c16",
        arm: "disk",
        summary,
        wall_ms: ms(wall),
        bytes,
    });
    Ok(row.iter().map(ToString::to_string).collect())
}

/// Runs `work`, sampled before and after, and writes its lines and the report of its samples to
/// `out`.
async fn sampled(
    pass: &str,
    probes: &Probes,
    out: &mut impl Write,
    work: impl std::future::Future<Output = Result<Vec<String>, String>>,
) -> Result<(), String> {
    let before = Sample::take(probes).await;
    let clock = Stopwatch::start();
    let mut lines = work.await.map_err(|why| format!("{pass}: {why}"))?;
    let wall = clock.elapsed();
    let after = Sample::take(probes).await;
    lines.extend(report(pass, &before, &after, probes, wall));
    emit(out, &lines)
}

/// Writes each of `lines` to `out`.
pub(super) fn emit(out: &mut impl Write, lines: &[String]) -> Result<(), String> {
    for line in lines {
        writeln!(out, "{line}").map_err(|why| format!("the report: {why}"))?;
    }
    out.flush().map_err(|why| format!("the report: {why}"))
}

/// Every pass, in order, with the lines of each written to `out`.
///
/// # Errors
/// The first wrong answer or failure, naming the pass and the request.
pub(super) async fn run_all(
    t: &Targets,
    probes: &Probes,
    out: &mut impl Write,
) -> Result<(), String> {
    let plan = t.plan;
    sampled("put-8m", probes, out, put_pass(t)).await?;
    emit(out, &[check_puts(t).await?])?;
    let missed = t.seed("miss", plan.miss_count).await?;
    sampled("miss-8m", probes, out, miss_pass(t, &missed)).await?;
    let objects = Arc::new(t.seed("c16", plan.objects).await?);
    sampled(
        "c16-miss",
        probes,
        out,
        lanes_pass(t, "c16-miss", Arm::Node, &objects, 1, false),
    )
    .await?;
    sampled(
        "c16-miss-direct",
        probes,
        out,
        lanes_pass(t, "c16-miss", Arm::Direct, &objects, 1, false),
    )
    .await?;
    sampled(
        "c16-hit-warm",
        probes,
        out,
        lanes_pass(
            t,
            "c16-hit-warm",
            Arm::Node,
            &objects,
            plan.hit_rounds,
            false,
        ),
    )
    .await?;
    sampled(
        "c16-hit-cold",
        probes,
        out,
        lanes_pass(
            t,
            "c16-hit-cold",
            Arm::Node,
            &objects,
            plan.hit_rounds,
            true,
        ),
    )
    .await?;
    sampled("disk-c16", probes, out, disk_pass(t)).await?;
    sampled(
        "c16-direct",
        probes,
        out,
        lanes_pass(
            t,
            "c16-direct",
            Arm::Direct,
            &objects,
            plan.hit_rounds,
            false,
        ),
    )
    .await?;
    emit(out, &["DONE every request was answered right".to_owned()])
}

#[cfg(test)]
#[path = "passes_tests.rs"]
mod tests;
