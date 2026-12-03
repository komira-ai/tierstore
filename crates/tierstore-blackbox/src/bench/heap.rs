//! The heap pass: reads replayed over a warm cache through the node's S3 front for a long time,
//! while the node's memory is sampled from `/proc/<pid>/status`. It shows whether the node's
//! `RssAnon` ratchets up from wave to wave (what the allocator keeps of its freed read buffers)
//! or stays level (README.md, "The heap bench"). It judges no number.
//!
//! The pass seeds its objects into the upstream, reads each through the node until a whole read
//! of them is all hits (the cache holds them), prints a baseline sample, and then, until the
//! clock passes the minutes asked for, makes a wave (readers at once, each reading whole objects
//! through the node, every answer checked) and rests. The waves take their reader counts from a
//! cycle, so the node's blocking pool grows and shrinks; the rest is longer than the pool's
//! idle time, so its threads end and the next wave makes new ones. A sample is printed every
//! sample interval while a wave runs and while the pass rests, and one when a wave ends.

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use objstore_s3::s3::S3Store;

use super::client;
use super::counters::{self, Series};
use super::passes::{Seeded, Targets, emit, joined};
use super::plan::Plan;
use super::procfs::{self, Status};
use super::sample::Probes;
use crate::clock::Stopwatch;

/// The most reads of every object the wait for a warm cache makes.
const WARM_TRIES: u32 = 10;

/// The rest between two of those reads: the node may finish a fill after its answer.
const WARM_PAUSE: Duration = Duration::from_secs(2);

/// The node's counter of the reads its cache answered itself.
const HITS: &str = "tierstore_cache_hits_total";

/// The node's counter of the reads its cache sent to the upstream.
const MISSES: &str = "tierstore_cache_misses_total";

/// What the pass waits and measures time by. The pass reads no other clock.
pub(super) trait Clock {
    /// The time since the clock began.
    fn elapsed(&self) -> Duration;

    /// Waits `span` between two samples while work runs: the work goes on during it, so a clock of
    /// a test, which has no work to wait for, may move its time by none.
    async fn tick(&self, span: Duration);

    /// Waits `span` with no work: the pass rests, and the time of the clock moves by `span`.
    async fn pause(&self, span: Duration);
}

/// The machine's clock.
pub(super) struct Machine(Stopwatch);

impl Machine {
    /// A clock that began now.
    pub(super) fn start() -> Self {
        Self(Stopwatch::start())
    }
}

impl Clock for Machine {
    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }

    async fn tick(&self, span: Duration) {
        tokio::time::sleep(span).await;
    }

    async fn pause(&self, span: Duration) {
        tokio::time::sleep(span).await;
    }
}

/// The tunables of the pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Heap {
    /// The minutes the waves go on for: a wave starts only before they are over.
    pub minutes: u32,
    /// The rest after each wave.
    pub idle: Duration,
    /// The time between two samples.
    pub sample: Duration,
    /// The readers of the waves, in turn, the first wave taking the first.
    pub readers: Vec<u32>,
}

impl Heap {
    /// The readers of the `wave`th wave (the first is 1): the cycle's, again from its start after
    /// its end.
    fn lanes(&self, wave: u32) -> usize {
        let index = wave.saturating_sub(1) as usize;
        self.readers
            .iter()
            .cycle()
            .nth(index)
            .map_or(1, |n| *n as usize)
    }

    /// The `PLAN` line of the pass: what it reads and for how long.
    pub(super) fn plan_line(&self, plan: &Plan) -> String {
        let readers: Vec<String> = self.readers.iter().map(ToString::to_string).collect();
        format!(
            "PLAN pass=heap objects={} object_mib={} heap_minutes={} heap_idle_secs={} sample_secs={} heap_readers={}",
            plan.objects,
            plan.object_bytes >> 20,
            self.minutes,
            self.idle.as_secs(),
            self.sample.as_secs(),
            readers.join(",")
        )
    }
}

/// The part of the pass a sample was taken in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Before the first wave: the baseline.
    Warm,
    /// While a wave runs, and when it ends.
    Wave,
    /// While the pass rests after a wave.
    Idle,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Warm => "warm",
            Self::Wave => "wave",
            Self::Idle => "idle",
        }
    }
}

/// One sample of the node's memory: when in the pass, and what `/proc` said (nothing when the
/// process was not there or its file could not be read).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reading {
    wave: u32,
    phase: Phase,
    status: Option<Status>,
}

impl Reading {
    /// The `RssAnon` of the reading, in KiB.
    fn rss_anon_kib(&self) -> Option<u64> {
        self.status.map(|status| status.rss_anon_kib)
    }
}

/// A number of KiB as the lines say it: the number, or `n/a`.
fn kib(value: Option<u64>) -> String {
    value.map_or_else(|| "n/a".to_owned(), |value| value.to_string())
}

/// The `HEAP` line of a sample taken `since` the baseline.
fn heap_line(since: Duration, reading: &Reading) -> String {
    let words = reading.status.map_or_else(
        || "rss_anon_kib=n/a vm_rss_kib=n/a vm_hwm_kib=n/a threads=n/a".to_owned(),
        |status| {
            format!(
                "rss_anon_kib={} vm_rss_kib={} vm_hwm_kib={} threads={}",
                status.rss_anon_kib, status.vm_rss_kib, status.vm_hwm_kib, status.threads
            )
        },
    );
    format!(
        "HEAP t_s={:.1} wave={} phase={} {words}",
        since.as_secs_f64(),
        reading.wave,
        reading.phase.name()
    )
}

/// The `HEAPSUM` line of the readings of a run of `waves` waves: the `RssAnon` when the first wave
/// ended, in the last rest, at most, and the least of any rest (every rest follows a wave); `n/a`
/// where no reading is there (no wave, no rest, a file that could not be read).
fn summary_line(readings: &[Reading], waves: u32) -> String {
    let first_wave_end = readings
        .iter()
        .rfind(|reading| reading.phase == Phase::Wave && reading.wave == 1)
        .and_then(Reading::rss_anon_kib);
    let last_idle = readings
        .iter()
        .rfind(|reading| reading.phase == Phase::Idle)
        .and_then(Reading::rss_anon_kib);
    let max = readings.iter().filter_map(Reading::rss_anon_kib).max();
    let min_idle = readings
        .iter()
        .filter(|reading| reading.phase == Phase::Idle)
        .filter_map(Reading::rss_anon_kib)
        .min();
    format!(
        "HEAPSUM first_wave_end_kib={} last_idle_kib={} max_kib={} min_idle_kib_after_first={} waves={waves}",
        kib(first_wave_end),
        kib(last_idle),
        kib(max),
        kib(min_idle)
    )
}

/// The samples of a run: takes them, prints them, and keeps them for the summary.
struct Sampler<'a, C: Clock, W: Write> {
    clock: &'a C,
    /// The node's process, when it runs.
    pid: Option<u32>,
    /// The time between two samples.
    sample: Duration,
    /// The time of the clock at the baseline.
    origin: Duration,
    /// The wave the pass is in (0 before the first).
    wave: u32,
    readings: Vec<Reading>,
    out: &'a mut W,
}

impl<C: Clock, W: Write> Sampler<'_, C, W> {
    /// The time since the baseline.
    fn since(&self) -> Duration {
        self.clock.elapsed().saturating_sub(self.origin)
    }

    /// Writes `line` to the report, and flushes it, so that a long run is read as it goes.
    fn say(&mut self, line: String) -> Result<(), String> {
        emit(self.out, &[line])
    }

    /// Reads the node's memory and prints and keeps the sample.
    fn take(&mut self, phase: Phase) -> Result<(), String> {
        let status = self.pid.and_then(|pid| procfs::read_status(pid).ok());
        let reading = Reading {
            wave: self.wave,
            phase,
            status,
        };
        self.readings.push(reading);
        self.say(heap_line(self.since(), &reading))
    }

    /// Runs the wave `work`, taking a sample each time the sample interval passes meanwhile.
    async fn during(
        &mut self,
        work: impl Future<Output = Result<u64, String>>,
    ) -> Result<u64, String> {
        let (clock, interval) = (self.clock, self.sample);
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                () = clock.tick(interval) => {
                    self.take(Phase::Wave)?;
                }
                done = &mut work => return done,
            }
        }
    }

    /// Rests for `span`, taking a sample each time the sample interval passes and at its end.
    async fn idle(&mut self, span: Duration) -> Result<(), String> {
        let until = self.clock.elapsed() + span;
        loop {
            let left = until.saturating_sub(self.clock.elapsed());
            if left.is_zero() {
                return Ok(());
            }
            self.clock.pause(left.min(self.sample)).await;
            self.take(Phase::Idle)?;
        }
    }
}

/// The sum of the series of the family `family`, whatever their labels.
fn family_total(series: &Series, family: &str) -> f64 {
    series
        .iter()
        .filter(|(name, _)| name.split('{').next() == Some(family))
        .map(|(_, value)| *value)
        .sum()
}

/// A wave: `lanes` readers at once. With `n` objects each reads `ceil(n / lanes)` of them whole,
/// one after the other: the `l`th reader the objects from `l * ceil(n / lanes)` on (the first again
/// after the last), so that the readers' windows follow one another and every object is read
/// (when there are more readers than objects, some objects are read by more than one reader and
/// each reader reads one). The reads made.
async fn wave(
    store: &Arc<S3Store>,
    objects: &Arc<Vec<Seeded>>,
    lanes: usize,
    len: u64,
) -> Result<u64, String> {
    let per_lane = objects.len().div_ceil(lanes.max(1));
    let mut tasks = Vec::new();
    for lane in 0..lanes {
        let (store, objects) = (Arc::clone(store), Arc::clone(objects));
        tasks.push(tokio::spawn(async move {
            let mut reads = 0u64;
            for (key, seed) in objects.iter().cycle().skip(lane * per_lane).take(per_lane) {
                client::get(&store, key, *seed, len).await?;
                reads += 1;
            }
            Ok::<_, String>(reads)
        }));
    }
    let (mut reads, mut failed) = (0u64, None);
    for task in tasks {
        match joined(task, "a reader").await {
            Ok(lane) => reads += lane,
            Err(why) => failed = failed.or(Some(why)),
        }
    }
    failed.map_or(Ok(reads), Err)
}

/// Reads every object through the node until one whole read of them all is hits and no miss, by
/// the node's counters, which says the cache holds them.
///
/// # Errors
/// A read was wrong, the counters could not be read, or the cache still missed after
/// [`WARM_TRIES`] reads of every object.
async fn warm(
    t: &Targets,
    objects: &Arc<Vec<Seeded>>,
    clock: &impl Clock,
    metrics: &str,
) -> Result<(), String> {
    let wanted = objects.len() as f64;
    let mut before = counters::fetch(metrics).await?;
    let mut last = (0.0, 0.0);
    for _ in 0..WARM_TRIES {
        wave(&t.node, objects, 1, t.plan.object_bytes).await?;
        let after = counters::fetch(metrics).await?;
        let hits = family_total(&after, HITS) - family_total(&before, HITS);
        let misses = family_total(&after, MISSES) - family_total(&before, MISSES);
        if misses <= 0.0 && hits >= wanted {
            return Ok(());
        }
        last = (hits, misses);
        before = after;
        clock.pause(WARM_PAUSE).await;
    }
    Err(format!(
        "the cache did not hold the {} objects after {WARM_TRIES} reads of each: the last read of them all had {} hits and {} misses",
        objects.len(),
        last.0,
        last.1
    ))
}

/// The pass: seeds the objects, warms the cache, and replays the waves.
///
/// # Errors
/// The first wrong answer or failure, naming the request, or a report that cannot be written.
pub(super) async fn run_heap(
    t: &Targets,
    probes: &Probes,
    heap: &Heap,
    clock: &impl Clock,
    out: &mut impl Write,
) -> Result<(), String> {
    let seeded = t.seed("heap", t.plan.objects).await;
    let objects = Arc::new(seeded.map_err(|why| format!("heap: {why}"))?);
    warm(t, &objects, clock, &probes.metrics)
        .await
        .map_err(|why| format!("heap: warm-up: {why}"))?;
    replay(t, &objects, probes.node_pid, heap, clock, out).await
}

/// The waves over a warm cache, with the samples and the summary.
///
/// # Errors
/// A wave failed, or a report line cannot be written.
async fn replay(
    t: &Targets,
    objects: &Arc<Vec<Seeded>>,
    node_pid: Option<u32>,
    heap: &Heap,
    clock: &impl Clock,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut sampler = Sampler {
        clock,
        pid: node_pid,
        sample: heap.sample,
        origin: clock.elapsed(),
        wave: 0,
        readings: Vec::new(),
        out,
    };
    sampler.take(Phase::Warm)?;
    let total = Duration::from_secs(u64::from(heap.minutes) * 60);
    let mut waves = 0;
    while sampler.since() < total {
        waves += 1;
        sampler.wave = waves;
        let lanes = heap.lanes(waves);
        let work = wave(&t.node, objects, lanes, t.plan.object_bytes);
        let reads = sampler
            .during(work)
            .await
            .map_err(|why| format!("heap wave {waves}: {why}"))?;
        sampler.take(Phase::Wave)?;
        sampler.say(format!("WAVE n={waves} lanes={lanes} reads={reads}"))?;
        sampler.idle(heap.idle).await?;
    }
    sampler.say(summary_line(&sampler.readings, waves))?;
    sampler.say("DONE every request was answered right".to_owned())
}

#[cfg(test)]
#[path = "heap_tests.rs"]
mod tests;
