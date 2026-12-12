//! The arm of slice 10 of `docs/design/ack-levels.md` (section 16): how long a put takes to be
//! answered at each level of `x-tierstore-ack` (the rows of section 2.2), and how long an 8 MiB
//! create-only put takes at `disk` and `hot` (`docs/design/write-behind-ownership.md` 2.2).
//!
//! The arm runs an in-process tierstore node, [`tierstore::server::ack_bench::AckBench`], whose
//! S3 front checks the signature of each put and hashes its body, as the server does for a
//! client. The node's outbox has the prefix `wb/` open to write-behind; its cache, its outbox and
//! a directory upstream (or an S3 bucket, with `--s3-endpoint`) are under
//! `<scratch>/ack-run`, which the verb removes when it ends.
//!
//! One put is in flight at a time, and each put has a key of its own. A put is signed and its
//! body made before the clock is read; the time of a put is the time from the send of the signed
//! request to the whole answer. After the cell's puts a flush waits until every record went
//! upstream, so no cell's copies run under the next cell, and the flush's own time is reported.
//! The level each answer names is counted, since a put written through past a bound is answered
//! `hot` and not at the level it asked for.
//!
//! The cells are `page-4k`, `disk-4k` and `hot-4k` (4 KiB, a plain put) and `disk-8m-create` and
//! `hot-8m-create` (8 MiB, create-only). The warm-up puts of a cell are made and counted but not
//! summarised.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tierstore::s3::{Addressing, Capabilities, Credentials, S3Config};
use tierstore::server::ack_bench::AckBench;
use tierstore::server::local_cache::AckLevel;
use tierstore::{Backend, DirBackend, S3Backend, SystemClock};

use crate::Error;
use crate::clock::Clock;
use crate::io::fill;
use crate::report::{Table, num};
use crate::stats::{Summary, summarize};

/// The bytes of a 4 KiB put.
const SMALL: usize = 4096;
/// The bytes of an 8 MiB put.
const LARGE: usize = 8 << 20;

/// The flags of the `ack` verb.
#[derive(Debug, Clone, clap::Args)]
pub struct Args {
    /// The directory the verb writes `ack.jsonl` and `ack.md` to.
    #[arg(long)]
    pub out: PathBuf,
    /// The directory the node's cache, outbox and directory upstream go under (in `ack-run`,
    /// which the verb removes at the end).
    #[arg(long)]
    pub scratch: PathBuf,
    /// Measured puts per 4 KiB cell.
    #[arg(long, default_value_t = 300)]
    pub count: usize,
    /// Warm-up puts per 4 KiB cell.
    #[arg(long, default_value_t = 30)]
    pub warmup: usize,
    /// Measured puts per 8 MiB cell.
    #[arg(long, default_value_t = 30)]
    pub large_count: usize,
    /// Warm-up puts per 8 MiB cell.
    #[arg(long, default_value_t = 3)]
    pub large_warmup: usize,
    /// An S3 endpoint to use as the upstream instead of a directory (with `--s3-bucket` and
    /// `--credentials`).
    #[arg(long)]
    pub s3_endpoint: Option<String>,
    /// The bucket of the S3 upstream.
    #[arg(long)]
    pub s3_bucket: Option<String>,
    /// The region of the S3 upstream.
    #[arg(long, default_value = "us-east-1")]
    pub s3_region: String,
    /// A file with the lines `aws_access_key_id = ...` and `aws_secret_access_key = ...`, as
    /// `~/.aws/credentials` writes them: the keys of the S3 upstream.
    #[arg(long)]
    pub credentials: Option<PathBuf>,
}

impl Args {
    /// The upstream the flags name.
    ///
    /// # Errors
    /// When the S3 flags are given in part, or the credentials file cannot be used.
    pub fn upstream(&self) -> Result<Upstream, Error> {
        let given = [
            ("--s3-endpoint", self.s3_endpoint.is_some()),
            ("--s3-bucket", self.s3_bucket.is_some()),
            ("--credentials", self.credentials.is_some()),
        ];
        let missing: Vec<&str> = given
            .iter()
            .filter(|(_, is_given)| !is_given)
            .map(|(flag, _)| *flag)
            .collect();
        match (&self.s3_endpoint, &self.s3_bucket, &self.credentials) {
            (None, None, None) => Ok(Upstream::Dir),
            (Some(endpoint), Some(bucket), Some(file)) => Ok(Upstream::S3(s3_config(
                endpoint,
                bucket,
                &self.s3_region,
                credentials(file)?,
            ))),
            _ => Err(Error::Invalid(format!(
                "an S3 upstream takes --s3-endpoint, --s3-bucket and --credentials together; missing {}",
                missing.join(", ")
            ))),
        }
    }
}

/// What the node's outbox copies to.
#[derive(Debug, Clone)]
pub enum Upstream {
    /// A directory under the scratch directory.
    Dir,
    /// An S3 bucket.
    S3(S3Config),
}

impl Upstream {
    /// The name the rows give it.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Dir => "dir",
            Self::S3(_) => "s3",
        }
    }

    /// The backend, with a directory upstream made at `dir`.
    fn open(self, dir: &Path) -> Result<Arc<dyn Backend>, Error> {
        match self {
            Self::Dir => {
                let backend = DirBackend::open(dir).map_err(Error::net)?;
                Ok(Arc::new(backend))
            }
            Self::S3(config) => {
                let backend = S3Backend::new(config).map_err(Error::net)?;
                Ok(Arc::new(backend))
            }
        }
    }
}

/// A client of the bucket `bucket` at `endpoint`, path or virtual-host style as the endpoint's
/// host allows.
fn s3_config(endpoint: &str, bucket: &str, region: &str, credentials: Credentials) -> S3Config {
    S3Config {
        endpoint: endpoint.to_string(),
        region: region.to_string(),
        bucket: bucket.to_string(),
        addressing: Addressing::Auto,
        ca_pem: None,
        credentials,
        capabilities: Capabilities::default(),
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(120),
        min_body_rate: None,
    }
}

/// Reads the keys of an S3 upstream from a file with the lines `aws_access_key_id = ...` and
/// `aws_secret_access_key = ...` (spaces around `=` allowed, values quoted or not; other lines,
/// section headers included, are ignored).
///
/// # Errors
/// When the file cannot be read or lacks either line.
pub fn credentials(path: &Path) -> Result<Credentials, Error> {
    let text = std::fs::read_to_string(path).map_err(Error::io("read", path))?;
    let get = |key: &str| {
        text.lines().find_map(|line| {
            let value = line
                .trim()
                .strip_prefix(key)?
                .trim_start()
                .strip_prefix('=')?;
            Some(value.trim().trim_matches(['"', '\'']).to_string())
        })
    };
    match (get("aws_access_key_id"), get("aws_secret_access_key")) {
        (Some(id), Some(secret)) => Ok(Credentials::new(id, secret)),
        _ => Err(Error::Invalid(format!(
            "{} has no aws_access_key_id and aws_secret_access_key",
            path.display()
        ))),
    }
}

/// One cell: the puts of one level and size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    /// The cell's name, which is also the directory of its keys under the open prefix.
    pub name: &'static str,
    /// The level the puts ask for.
    pub level: AckLevel,
    /// The body's size in bytes.
    pub bytes: usize,
    /// Whether the puts are create-only (`if-none-match: *`).
    pub create_only: bool,
    /// Puts made first and not summarised.
    pub warmup: usize,
    /// Puts summarised.
    pub count: usize,
}

/// The cells of the design, in the order they run: `page-4k`, `disk-4k`, `hot-4k`, `disk-8m-create`
/// and `hot-8m-create`, with the counts the flags give.
#[must_use]
pub fn cells(args: &Args) -> Vec<Cell> {
    let small = |name, level| Cell {
        name,
        level,
        bytes: SMALL,
        create_only: false,
        warmup: args.warmup,
        count: args.count,
    };
    let large = |name, level| Cell {
        name,
        level,
        bytes: LARGE,
        create_only: true,
        warmup: args.large_warmup,
        count: args.large_count,
    };
    vec![
        small("page-4k", AckLevel::Page),
        small("disk-4k", AckLevel::Disk),
        small("hot-4k", AckLevel::Hot),
        large("disk-8m-create", AckLevel::Disk),
        large("hot-8m-create", AckLevel::Hot),
    ]
}

/// What a cell measured.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    /// The cell's name.
    pub cell: String,
    /// The level the puts asked for.
    pub asked: String,
    /// The body's size in bytes.
    pub bytes: usize,
    /// Whether the puts were create-only.
    pub create_only: bool,
    /// `dir` or `s3`.
    pub upstream: String,
    /// The file system of the scratch directory.
    pub fs: String,
    /// The levels the answers named (`none` for an answer that names no known level), with how
    /// many puts each answered, warm-up puts included.
    pub answered: BTreeMap<String, usize>,
    /// The latency of the measured puts in milliseconds; none when the cell had none.
    pub lat: Option<Summary>,
    /// The time the flush after the cell took, in milliseconds.
    pub flush_ms: f64,
}

/// The name of the file system whose `statfs` type is `f_type`: `ext4` (which shares its number
/// with ext2 and ext3), `xfs`, `btrfs`, `tmpfs` or `overlay`, else `0x` and the number in hex.
#[must_use]
pub fn fs_name(f_type: impl Into<i64>) -> String {
    match f_type.into() {
        0xEF53 => "ext4".to_string(),
        0x5846_5342 => "xfs".to_string(),
        0x9123_683E => "btrfs".to_string(),
        0x0102_1994 => "tmpfs".to_string(),
        0x794C_7630 => "overlay".to_string(),
        other => format!("{other:#x}"),
    }
}

/// The file system holding `path`, named by [`fs_name`], or `unknown (<why>)` when it cannot be
/// asked.
fn fs_of(path: &Path) -> String {
    rustix::fs::statfs(path).map_or_else(|e| format!("unknown ({e})"), |s| fs_name(s.f_type))
}

/// A duration in milliseconds.
fn millis(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// The runtime the node and the measurement run on.
fn runtime() -> Result<tokio::runtime::Runtime, Error> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(Error::net)
}

/// What a cell's puts run against.
struct Ctx<'a> {
    rt: &'a tokio::runtime::Runtime,
    bench: &'a AckBench,
    clock: &'a dyn Clock,
    upstream: &'static str,
    fs: &'a str,
}

/// Makes the puts of `cell` (the `index`th) one at a time and flushes after them.
fn measure_cell(ctx: &Ctx<'_>, index: usize, cell: &Cell) -> Result<Row, Error> {
    let mut samples = Vec::with_capacity(cell.count);
    let mut answered = BTreeMap::new();
    for i in 0..cell.warmup + cell.count {
        let mut body = vec![0u8; cell.bytes];
        fill(&mut body, ((index as u64) << 32) | i as u64);
        let key = format!("{}/{i}", cell.name);
        let put = ctx
            .bench
            .prepare(&key, cell.level, cell.create_only, &body)
            .map_err(Error::net)?;
        let start = ctx.clock.now();
        let level = ctx.rt.block_on(ctx.bench.send(put)).map_err(Error::net)?;
        let took = ctx.clock.now().saturating_sub(start);
        let name = level.map_or("none", AckLevel::as_str);
        *answered.entry(name.to_string()).or_insert(0) += 1;
        if i >= cell.warmup {
            samples.push(millis(took));
        }
    }
    let start = ctx.clock.now();
    ctx.rt.block_on(ctx.bench.flush()).map_err(Error::net)?;
    let flush_ms = millis(ctx.clock.now().saturating_sub(start));
    Ok(Row {
        cell: cell.name.to_string(),
        asked: cell.level.as_str().to_string(),
        bytes: cell.bytes,
        create_only: cell.create_only,
        upstream: ctx.upstream.to_string(),
        fs: ctx.fs.to_string(),
        answered,
        lat: summarize(&samples),
        flush_ms,
    })
}

/// Opens the node under `work` and measures every cell on it.
fn measure_all(
    cells: &[Cell],
    upstream: Upstream,
    work: &Path,
    clock: &dyn Clock,
) -> Result<Vec<Row>, Error> {
    let rt = runtime()?;
    let _enter = rt.enter();
    let upstream_name = upstream.name();
    let backend = upstream.open(&work.join("upstream"))?;
    let node = work.join("node");
    let bench =
        AckBench::open(&node, backend, Arc::new(SystemClock), rt.handle()).map_err(Error::net)?;
    let fs = fs_of(&node);
    let ctx = Ctx {
        rt: &rt,
        bench: &bench,
        clock,
        upstream: upstream_name,
        fs: &fs,
    };
    let mut rows = Vec::with_capacity(cells.len());
    for (index, cell) in cells.iter().enumerate() {
        rows.push(measure_cell(&ctx, index, cell)?);
    }
    rt.block_on(bench.stop());
    Ok(rows)
}

/// Measures `cells` on a node whose outbox copies to `upstream`, with its files under
/// `<scratch>/ack-run`, which is removed first and afterwards whether the measurement succeeded or not
/// (a directory that cannot be removed is left: the rows are still what was measured).
///
/// # Errors
/// When the node cannot be opened or a put or a flush is not answered with a 200.
pub fn run(
    cells: &[Cell],
    upstream: Upstream,
    scratch: &Path,
    clock: &dyn Clock,
) -> Result<Vec<Row>, Error> {
    let work = scratch.join("ack-run");
    // What an earlier run left (one that was killed) is not replayed into this one.
    let _ = std::fs::remove_dir_all(&work);
    let rows = measure_all(cells, upstream, &work, clock);
    let _ = std::fs::remove_dir_all(&work);
    rows
}

/// Runs the verb: the cells the flags give, on the upstream they name.
///
/// # Errors
/// When the flags are not usable or the measurement fails.
pub fn verb(args: &Args, clock: &dyn Clock) -> Result<Vec<Row>, Error> {
    let upstream = args.upstream()?;
    run(&cells(args), upstream, &args.scratch, clock)
}

/// The table of the rows.
#[must_use]
pub fn tables(rows: &[Row]) -> Vec<Table> {
    let mut t = Table::new(
        "Put latency by level, one put in flight (ms)",
        &[
            "cell", "asked", "bytes", "mode", "upstream", "fs", "answered", "n", "p50", "p99",
            "mean", "max", "flush ms",
        ],
    );
    for r in rows {
        let lat =
            |f: fn(&Summary) -> f64| r.lat.as_ref().map_or_else(String::new, |s| num(f(s), 3));
        let answered: Vec<String> = r.answered.iter().map(|(k, n)| format!("{k} {n}")).collect();
        t.row(vec![
            r.cell.clone(),
            r.asked.clone(),
            r.bytes.to_string(),
            if r.create_only {
                "create-only"
            } else {
                "plain"
            }
            .to_string(),
            r.upstream.clone(),
            r.fs.clone(),
            answered.join(", "),
            r.lat.as_ref().map_or(0, |s| s.n).to_string(),
            lat(|s| s.p50),
            lat(|s| s.p99),
            lat(|s| s.mean),
            lat(|s| s.max),
            num(r.flush_ms, 3),
        ]);
    }
    vec![t]
}

#[cfg(test)]
mod tests;
