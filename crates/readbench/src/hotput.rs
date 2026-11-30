//! `readbench hot-put`: where the time of one small S3 PUT goes through tierstore's proxy over a
//! directory hot tier.
//!
//! The verb says what file system the directory is on ([`hotput_floor::facts`]), times the raw
//! system calls the directory hot tier is made of ([`hotput_floor::measure`]: the floor no put
//! can be under), and then puts new keys one at a time through a [`Proxy`] over a real
//! [`DirBackend`] and an in-memory cold tier whose HEAD waits `--cold-head-ms`. Both tiers are
//! wrapped in a [`TimingBackend`], so the table says how many calls of each class one put made
//! (the hot HEADs, the entry's creation, the object, the entry's landing, the cold HEAD) and how
//! long each class took. The put is the call the S3 front makes for a plain PUT:
//! [`Backend::put_stream_digested`] with [`PutKind::Replaces`].
//!
//! The proxy is made live from outside the crate as the server does it: the format object
//! (`_tiering/format`, phase `active`) is written to the hot tier before [`Proxy::open`], and
//! [`Proxy::start_heartbeat`] is waited for until [`Proxy::is_live`]. The usage and format
//! refresh intervals are the proxy's defaults; the heartbeat is set to an hour, so that its calls
//! are not among the puts' (the recorder is also off until the warm-up puts are done).
//!
//! Time is read from the harness's [`Clock`], so a test moves it by hand and asserts what was
//! counted and the text that was made; no test asserts what the machine's clock read.

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use clap::Args;
use futures::StreamExt as _;
use tierstore::{
    Backend, BodyDigests, DirBackend, FaultyBackend, MemoryBackend, Op, PartBody, Proxy,
    ProxyConfig, PutClaim, PutKind, SystemClock, TokioSleeper,
};

use crate::Error;
use crate::clock::Clock;
use crate::hotput_floor::{self, Samples};
use crate::hotput_timing::{Class, Recorder, Tier, TimingBackend};

/// The key of the format object (`_tiering/format`) every proxy reads.
const FORMAT_KEY: &str = "_tiering/format";
/// The format that has puts go through entries.
const ACTIVE_FORMAT: &str = r#"{"epoch":2,"phase":"active"}"#;
/// The hot budget the proxy is told: far above what the bench writes.
const BUDGET: u64 = 1 << 40;
/// The puts before the measured ones, which warm the page cache and the proxy's caches.
const WARM_UP: u64 = 10;
/// An hour: the heartbeat's period, and (three times it) the proxy's departure time.
const HOUR: Duration = Duration::from_secs(3600);

/// The arguments of `readbench hot-put`.
#[derive(Args, Debug, Clone)]
pub struct HotPutArgs {
    /// The directory the hot tier and the floor's files are made in (`floor` and `hot` under it,
    /// which must not exist); its file system is what is measured.
    #[arg(long)]
    pub dir: PathBuf,
    /// The measured puts, and the runs of each raw call.
    #[arg(long, default_value_t = 200)]
    pub runs: u64,
    /// The bytes of each object.
    #[arg(long, default_value_t = 4096)]
    pub size: u32,
    /// Milliseconds the cold tier's HEAD waits, as an S3 Standard store's does.
    #[arg(long, default_value_t = 0)]
    pub cold_head_ms: u64,
}

/// The `percent`th percentile of `sorted` by nearest rank: the smallest sample that at least
/// `percent` of the samples are not above. 0 for no samples.
fn nearest_rank(sorted: &[u64], percent: usize) -> u64 {
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted.get(rank - 1).copied().unwrap_or(0)
}

/// The text of a table: one row for each name, with how many samples it has and their 50th, 90th
/// and 99th percentile and largest, in microseconds.
#[must_use]
pub fn table(rows: &[(String, Vec<u64>)]) -> String {
    let mut cells = vec![vec![
        "name".to_owned(),
        "count".to_owned(),
        "p50_us".to_owned(),
        "p90_us".to_owned(),
        "p99_us".to_owned(),
        "max_us".to_owned(),
    ]];
    for (name, samples) in rows {
        let mut sorted = samples.clone();
        sorted.sort_unstable();
        cells.push(vec![
            name.clone(),
            sorted.len().to_string(),
            nearest_rank(&sorted, 50).to_string(),
            nearest_rank(&sorted, 90).to_string(),
            nearest_rank(&sorted, 99).to_string(),
            sorted.last().copied().unwrap_or(0).to_string(),
        ]);
    }
    columns(&cells)
}

/// `cells` as lines: the first column to the left, the others to the right, two spaces between.
fn columns(cells: &[Vec<String>]) -> String {
    let width = |col: usize| cells.iter().map(|row| row[col].len()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..cells[0].len()).map(width).collect();
    let mut text = String::new();
    for row in cells {
        let mut line = format!("{:<w$}", row[0], w = widths[0]);
        for (cell, w) in row.iter().zip(&widths).skip(1) {
            let _ = write!(line, "  {cell:>w$}");
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text
}

/// The table of how many calls of each class one put made: one number when every put made as
/// many, else the least and the most (`0-1`).
fn calls_table(per_put: &[Vec<usize>]) -> String {
    let mut cells = vec![vec!["class".to_owned(), "calls_per_put".to_owned()]];
    for (at, class) in Class::ALL.iter().enumerate() {
        let counts = per_put.iter().map(|put| put[at]);
        let least = counts.clone().min().unwrap_or(0);
        let most = counts.max().unwrap_or(0);
        let calls = if least == most {
            least.to_string()
        } else {
            format!("{least}-{most}")
        };
        cells.push(vec![class.name().to_owned(), calls]);
    }
    columns(&cells)
}

fn tier_error(what: &'static str) -> impl Fn(tierstore::Error) -> Error {
    move |e| Error::ReadPath {
        what,
        why: e.to_string(),
    }
}

fn say(out: &mut dyn Write, text: &str) {
    let _ = out.write_all(text.as_bytes());
}

/// Runs the verb on the machine's directory: makes `floor` and `hot` under `args.dir`, opens a
/// [`DirBackend`] on `hot` and measures. `clock` times everything.
///
/// # Errors
/// [`Error::Usage`] for `--runs 0`; [`Error::Io`] when the directories cannot be made (one that
/// exists included) or a raw call fails; [`Error::ReadPath`] when the hot tier cannot be opened
/// or a put fails.
pub async fn run(
    args: &HotPutArgs,
    clock: Arc<dyn Clock>,
    out: &mut dyn Write,
) -> Result<(), Error> {
    if args.runs == 0 {
        return Err(Error::Usage("--runs must be at least 1".to_owned()));
    }
    let make = |path: &Path| std::fs::create_dir(path).map_err(|e| Error::io("create", path, e));
    std::fs::create_dir_all(&args.dir).map_err(|e| Error::io("create", &args.dir, e))?;
    let floor = args.dir.join("floor");
    let hot_dir = args.dir.join("hot");
    make(&floor)?;
    make(&hot_dir)?;
    let hot = DirBackend::open(&hot_dir).map_err(tier_error("open the hot tier"))?;
    run_over(args, clock, Arc::new(hot), &floor, None, out).await
}

/// Measures `floor` (an existing directory) and puts through a proxy over `hot`. `refresh`
/// replaces the proxy's usage and format refresh intervals when given (a test sets them far
/// beyond its own length, so that no read of them lands among the counted calls); `None` keeps
/// the defaults, which is what [`run`] does.
///
/// # Errors
/// As [`run`], less the directories.
pub async fn run_over(
    args: &HotPutArgs,
    clock: Arc<dyn Clock>,
    hot: Arc<dyn Backend>,
    floor: &Path,
    refresh: Option<Duration>,
    out: &mut dyn Write,
) -> Result<(), Error> {
    let dir = args.dir.display();
    say(
        out,
        &format!(
            "hot-put: {} puts of {} bytes in {dir}, cold HEAD waits {} ms\n{}\n\n",
            args.runs,
            args.size,
            args.cold_head_ms,
            hotput_floor::facts(&args.dir),
        ),
    );
    let size = usize::try_from(args.size).unwrap_or(usize::MAX);
    let floor_runs: Samples = hotput_floor::measure(floor, size, args.runs, clock.as_ref())?;
    let rows: Vec<(String, Vec<u64>)> = floor_runs
        .into_iter()
        .map(|(name, us)| (name.to_owned(), us))
        .collect();
    say(
        out,
        &format!(
            "floor: raw calls in {}, {} runs each, {} bytes\n{}\n",
            floor.display(),
            args.runs,
            args.size,
            table(&rows)
        ),
    );
    let put = puts(args, &clock, hot, refresh).await?;
    say(
        out,
        &format!(
            "proxy put: {} puts of new keys, one at a time, after {WARM_UP} warm-up puts\n{}\n\
             calls of each class in one put\n{}",
            args.runs,
            table(&put.rows),
            calls_table(&put.per_put),
        ),
    );
    Ok(())
}

/// What the puts measured.
struct Measured {
    /// `put` (the whole call) and then each class, in the order of [`Class::ALL`].
    rows: Vec<(String, Vec<u64>)>,
    /// For each put, how many calls of each class it made.
    per_put: Vec<Vec<usize>>,
}

fn body(len: usize) -> Bytes {
    Bytes::from(vec![0x5A; len])
}

/// One put of `key` as the S3 front makes a plain PUT.
async fn put_one(proxy: &Proxy, key: &str, bytes: &Bytes) -> Result<(), Error> {
    let stream: PartBody<'_> = futures::stream::once(std::future::ready(Ok(bytes.clone()))).boxed();
    let claim = PutClaim::default();
    let len = u64::try_from(bytes.len()).ok();
    proxy
        .put_stream_digested(
            key,
            len,
            stream,
            PutKind::Replaces(&claim),
            BodyDigests::default(),
        )
        .await
        .map(|_| ())
        .map_err(tier_error("put"))
}

/// Makes the proxy live and puts: the warm-up, then the measured puts.
async fn puts(
    args: &HotPutArgs,
    clock: &Arc<dyn Clock>,
    hot: Arc<dyn Backend>,
    refresh: Option<Duration>,
) -> Result<Measured, Error> {
    hot.put(FORMAT_KEY, Bytes::from_static(ACTIVE_FORMAT.as_bytes()))
        .await
        .map_err(tier_error("write the format object"))?;
    let recorder = Recorder::new(Arc::clone(clock));
    let hot = Arc::new(TimingBackend::new(hot, Arc::clone(&recorder), Tier::Hot));
    let faulty = Arc::new(FaultyBackend::new(Arc::new(MemoryBackend::new())));
    if args.cold_head_ms > 0 {
        faulty.set_delay(Op::Head, Some(Duration::from_millis(args.cold_head_ms)));
    }
    let cold = Arc::new(TimingBackend::new(
        faulty,
        Arc::clone(&recorder),
        Tier::Cold,
    ));
    let mut config = ProxyConfig::new("hot-put", BUDGET, Arc::new(SystemClock));
    config.heartbeat = HOUR;
    config.departure = HOUR * 3;
    if let Some(refresh) = refresh {
        config.usage_refresh = refresh;
        config.format_refresh = refresh;
    }
    let proxy = Proxy::open(hot, cold, config)
        .await
        .map_err(tier_error("open the proxy"))?;
    proxy.start_heartbeat(Arc::new(TokioSleeper));
    let live = async {
        while !proxy.is_live() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), live)
        .await
        .map_err(|_| Error::ReadPath {
            what: "the proxy",
            why: "no heartbeat was acknowledged in 10 s".to_owned(),
        })?;
    let bytes = body(usize::try_from(args.size).unwrap_or(usize::MAX));
    for i in 0..WARM_UP {
        put_one(&proxy, &format!("warm-{i}"), &bytes).await?;
    }
    recorder.enable();
    let (mut whole, mut per_put) = (Vec::new(), Vec::new());
    for i in 0..args.runs {
        let before = recorder.counts();
        let start = clock.now_us();
        put_one(&proxy, &format!("bench-{i}"), &bytes).await?;
        whole.push(clock.now_us().saturating_sub(start));
        let after = recorder.counts();
        per_put.push(after.iter().zip(&before).map(|(a, b)| a - b).collect());
    }
    let mut rows = vec![("put".to_owned(), whole)];
    rows.extend(
        Class::ALL
            .iter()
            .map(|class| (class.name().to_owned(), recorder.durations(*class))),
    );
    proxy.stop_heartbeat().await;
    Ok(Measured { rows, per_put })
}

#[cfg(test)]
#[path = "hotput_tests.rs"]
mod tests;
