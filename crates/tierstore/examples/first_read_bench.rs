//! Measures a first read through tierstore's cache (a miss) against a read of the same store
//! directly, for the four shapes of a first read: an object of 4 KiB, a range of 256 KiB of an
//! object of 8 MiB, an object of 8 MiB, and one of 64 MiB.
//!
//! ```text
//! cargo run --release -p tierstore --example first_read_bench -- --dir DIR \
//!     [--runs N] [--first-byte-ms MS] [--mib-per-s RATE] [--scale DIVISOR] \
//!     [--endpoint URL --bucket BUCKET --credentials FILE [--region REGION] [--prefix PREFIX]]
//! ```
//!
//! Without `--endpoint` the store is an S3 service in this process, on a loopback port (the S3
//! fake of `objstore-s3`), so the run needs no network and runs anywhere a test runs. Both paths
//! read it through the same S3 client (`S3Backend`) and the same model of a store farther away:
//! each request waits `MS` milliseconds (0 unless set) before its answer, and each body arrives
//! at `RATE` MiB a second (no limit unless set). The direct path is that client's one-call read
//! (`open_read`); the path through tierstore is the same call on a `LocalCache` in `DIR` over that
//! client, which is what the S3 front calls for a GET. The S3 front's own HTTP hop is in neither.
//!
//! Each run reads a key nothing has read, on each path, one after the other; after each read
//! through the cache the run waits for the cache to keep the object (the copy of the read, or the
//! whole object a range asks for) before the next read, so a copy that is still being written is
//! not in the next read's time. Every size is divided by `DIVISOR` (1), for a quick run.
//!
//! With `--endpoint` the store is that S3-compatible endpoint (a credentials file holds the access
//! key id on its first line and the secret on its second): the objects are put under `PREFIX`
//! (`first-read-bench/`), read, and deleted at the end.
//!
//! The table gives, for each shape and path, the median and the largest time to the first byte
//! and to the last, in milliseconds, and the median difference of the two paths.

use std::fmt::Write as _;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt as _;
use objstore_s3::Capabilities;
use objstore_s3::s3::fake::FakeS3;
use objstore_s3::s3::{Addressing, Credentials, S3Config};
use tierstore::server::local_cache::{CacheConfig, SystemDisk};
use tierstore::{
    Backend, ByteRange, Error, Listed, Meta, Opened, ReadBody, S3Backend, Span, SystemClock,
};
use tokio::time::Instant;

/// What the benchmark stops on: a bad flag, a store that failed, a read that gave wrong bytes.
pub type Failure = Box<dyn std::error::Error>;

/// How the benchmark is run.
const USAGE: &str = "usage: first_read_bench --dir DIR [--runs N] [--first-byte-ms MS] \
                     [--mib-per-s RATE] [--scale DIVISOR] [--endpoint URL --bucket BUCKET \
                     --credentials FILE [--region REGION] [--prefix PREFIX]]";

const MIB: u64 = 1 << 20;

/// The settings of a run.
#[derive(Debug)]
struct Settings {
    dir: PathBuf,
    runs: usize,
    first_byte: Duration,
    rate: Option<f64>,
    scale: u64,
    endpoint: Option<String>,
    bucket: Option<String>,
    credentials: Option<PathBuf>,
    region: String,
    prefix: String,
}

fn number<T: std::str::FromStr>(flag: &str, value: Option<String>) -> Result<T, Failure> {
    let value = value.ok_or_else(|| format!("{flag} needs a value; {USAGE}"))?;
    value
        .parse()
        .map_err(|_| format!("{flag}: not a number: {value}").into())
}

fn settings(args: impl IntoIterator<Item = String>) -> Result<Settings, Failure> {
    let mut settings = Settings {
        dir: PathBuf::new(),
        runs: 20,
        first_byte: Duration::ZERO,
        rate: None,
        scale: 1,
        endpoint: None,
        bucket: None,
        credentials: None,
        region: "us-east-1".to_owned(),
        prefix: "first-read-bench/".to_owned(),
    };
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let text = |value: Option<String>| value.ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--dir" => settings.dir = PathBuf::from(text(args.next())?),
            "--runs" => settings.runs = number(&flag, args.next())?,
            "--first-byte-ms" => {
                settings.first_byte = Duration::from_millis(number(&flag, args.next())?);
            }
            "--mib-per-s" => settings.rate = Some(number::<f64>(&flag, args.next())? * 1_048_576.0),
            "--scale" => settings.scale = number(&flag, args.next())?,
            "--endpoint" => settings.endpoint = Some(text(args.next())?),
            "--bucket" => settings.bucket = Some(text(args.next())?),
            "--credentials" => settings.credentials = Some(PathBuf::from(text(args.next())?)),
            "--region" => settings.region = text(args.next())?,
            "--prefix" => settings.prefix = text(args.next())?,
            _ => return Err(format!("unknown flag {flag}; {USAGE}").into()),
        }
    }
    if settings.dir.as_os_str().is_empty() || settings.runs == 0 || settings.scale == 0 {
        return Err(format!("--dir is needed, and --runs and --scale above 0; {USAGE}").into());
    }
    if settings.endpoint.is_some() && (settings.bucket.is_none() || settings.credentials.is_none())
    {
        return Err(format!("--endpoint needs --bucket and --credentials; {USAGE}").into());
    }
    Ok(settings)
}

/// A store farther away: each request waits `first_byte` before its answer, and each body arrives
/// at `rate` bytes a second.
struct Modelled {
    inner: Arc<dyn Backend>,
    first_byte: Duration,
    rate: Option<f64>,
}

impl Modelled {
    /// `body`, each piece held until the bytes before it and it would have arrived at the rate.
    fn paced(&self, body: ReadBody) -> ReadBody {
        let Some(rate) = self.rate else {
            return body;
        };
        let start = Instant::now();
        let mut passed = 0_u64;
        body.then(move |piece| {
            if let Ok(piece) = &piece {
                passed += piece.len() as u64;
            }
            let due = start + Duration::from_secs_f64(passed as f64 / rate);
            async move {
                tokio::time::sleep_until(due).await;
                piece
            }
        })
        .boxed()
    }
}

#[async_trait]
impl Backend for Modelled {
    async fn put(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.inner.put(key, body).await
    }

    async fn put_if_match(&self, key: &str, body: Bytes, etag: &str) -> Result<String, Error> {
        self.inner.put_if_match(key, body, etag).await
    }

    async fn get(&self, key: &str, range: Option<ByteRange>) -> Result<Bytes, Error> {
        let mut whole = Vec::new();
        let mut body = self.get_stream(key, range).await?;
        while let Some(piece) = body.next().await {
            whole.extend_from_slice(&piece?);
        }
        Ok(Bytes::from(whole))
    }

    async fn get_stream(&self, key: &str, range: Option<ByteRange>) -> Result<ReadBody, Error> {
        tokio::time::sleep(self.first_byte).await;
        Ok(self.paced(self.inner.get_stream(key, range).await?))
    }

    async fn open_read(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        tokio::time::sleep(self.first_byte).await;
        let Opened { meta, window, body } = self.inner.open_read(key, span).await?;
        let body = self.paced(body);
        Ok(Opened { meta, window, body })
    }

    async fn head(&self, key: &str) -> Result<Meta, Error> {
        tokio::time::sleep(self.first_byte).await;
        self.inner.head(key).await
    }

    async fn delete(&self, key: &str) -> Result<(), Error> {
        self.inner.delete(key).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<Listed>, Error> {
        self.inner.list(prefix).await
    }
}

/// A shape of first read: its name, the object's size and the span read of it.
struct Shape {
    name: &'static str,
    size: u64,
    span: Option<(u64, u64)>,
}

fn shapes(scale: u64) -> [Shape; 4] {
    let (kib4, kib256, mib8, mib64) = (
        4096 / scale,
        256 * 1024 / scale,
        8 * MIB / scale,
        64 * MIB / scale,
    );
    [
        Shape {
            name: "4 KiB",
            size: kib4,
            span: None,
        },
        Shape {
            name: "256 KiB range of 8 MiB",
            size: mib8,
            span: Some((mib8 / 2, kib256)),
        },
        Shape {
            name: "8 MiB",
            size: mib8,
            span: None,
        },
        Shape {
            name: "64 MiB",
            size: mib64,
            span: None,
        },
    ]
}

/// The times of one read: to its first byte and to its last.
#[derive(Clone, Copy)]
struct Timed {
    first: Duration,
    last: Duration,
}

/// Reads `span` of `key` from `backend`, checks that it gave `len` bytes, and times it.
async fn timed(
    backend: &dyn Backend,
    key: &str,
    span: Option<(u64, u64)>,
    len: u64,
) -> Result<Timed, Failure> {
    let span = span.map(|(first, len)| Span::From {
        first,
        last: Some(first + len - 1),
    });
    let start = Instant::now();
    let mut body = backend.open_read(key, span).await?.body;
    let mut got = 0_u64;
    let mut first = None;
    while let Some(piece) = body.next().await {
        got += piece?.len() as u64;
        first.get_or_insert_with(|| start.elapsed());
    }
    let last = start.elapsed();
    if got != len {
        return Err(format!("{key}: read {got} bytes, not {len}").into());
    }
    Ok(Timed {
        first: first.unwrap_or(last),
        last,
    })
}

/// The median and the largest of `times`, in milliseconds.
fn spread(times: &mut [Duration]) -> (f64, f64) {
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let median = times.get(times.len() / 2).copied().unwrap_or_default();
    (ms(median), ms(times.last().copied().unwrap_or_default()))
}

/// The store the run reads, as the client sees it, and the fake that serves it if there is one.
async fn store(settings: &Settings) -> Result<(Arc<dyn Backend>, Option<FakeS3>), Failure> {
    let (config, fake) = match &settings.endpoint {
        None => {
            let fake = FakeS3::start().await;
            (fake.config(Capabilities::default()), Some(fake))
        }
        Some(endpoint) => {
            let path = settings.credentials.clone().unwrap_or_default();
            let text = std::fs::read_to_string(&path)?;
            let mut lines = text.lines();
            let (Some(id), Some(secret)) = (lines.next(), lines.next()) else {
                return Err(
                    format!("{}: two lines, the key id and the secret", path.display()).into(),
                );
            };
            let config = S3Config {
                endpoint: endpoint.clone(),
                region: settings.region.clone(),
                bucket: settings.bucket.clone().unwrap_or_default(),
                addressing: Addressing::Path,
                ca_pem: None,
                credentials: Credentials::new(id.trim(), secret.trim()),
                capabilities: Capabilities::default(),
                connect_timeout: Duration::from_secs(5),
                request_timeout: Duration::from_secs(60),
                min_body_rate: None,
            };
            (config, None)
        }
    };
    let client: Arc<dyn Backend> = Arc::new(S3Backend::new(config)?);
    Ok((client, fake))
}

/// Runs the benchmark with `args` (the flags, without the program's name), writing the table to
/// `out`.
pub async fn run(
    args: impl IntoIterator<Item = String>,
    out: &mut dyn Write,
) -> Result<(), Failure> {
    let settings = settings(args)?;
    let (client, _fake) = store(&settings).await?;
    let modelled: Arc<dyn Backend> = Arc::new(Modelled {
        inner: Arc::clone(&client),
        first_byte: settings.first_byte,
        rate: settings.rate,
    });
    let prefix = &settings.prefix;
    let mut config = CacheConfig::new(
        settings.dir.join("cache"),
        1 << 40,
        vec![(prefix.clone(), true)],
    );
    config.critical = 100;
    // No floor of free space either: no first read is passed through uncached for the free space
    // of the machine the benchmark runs on.
    config.free_floor = 0;
    let cache = tierstore::server::LocalCache::open(
        config,
        Arc::clone(&modelled),
        Arc::new(SystemDisk),
        Arc::new(SystemClock),
    )?;
    let mut table = String::new();
    let _ = writeln!(
        table,
        "| first read | path | runs | first byte p50 ms | first byte max ms | last byte p50 ms | last byte max ms |"
    );
    let _ = writeln!(table, "|---|---|---|---|---|---|---|");
    let mut summary = String::new();
    let mut keys = Vec::new();
    for (index, shape) in shapes(settings.scale).into_iter().enumerate() {
        let len = shape.span.map_or(shape.size, |(_, len)| len);
        let body = Bytes::from(vec![0_u8; usize::try_from(shape.size)?]);
        let (mut direct, mut through) = (Vec::new(), Vec::new());
        for run in 0..settings.runs {
            let key = |path: &str| format!("{prefix}{index}/{path}/{run}");
            for path in ["direct", "through"] {
                client.put(&key(path), body.clone()).await?;
                keys.push(key(path));
            }
            direct.push(timed(&*modelled, &key("direct"), shape.span, len).await?);
            let (_, objects) = cache.held();
            through.push(timed(&cache, &key("through"), shape.span, len).await?);
            // The copy is kept off the reader's way: the next read waits for it, not this one.
            while cache.held().1 == objects {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        let mut medians = [0.0; 2];
        for (slot, (path, times)) in [("direct", &direct), ("through tierstore", &through)]
            .into_iter()
            .enumerate()
        {
            let (first_p50, first_max) =
                spread(&mut times.iter().map(|t| t.first).collect::<Vec<_>>());
            let (last_p50, last_max) =
                spread(&mut times.iter().map(|t| t.last).collect::<Vec<_>>());
            medians[slot] = last_p50;
            let _ = writeln!(
                table,
                "| {} | {path} | {} | {first_p50:.2} | {first_max:.2} | {last_p50:.2} | {last_max:.2} |",
                shape.name, settings.runs
            );
        }
        let [direct_p50, through_p50] = medians;
        let percent = if direct_p50 > 0.0 {
            (through_p50 / direct_p50 - 1.0) * 100.0
        } else {
            0.0
        };
        let _ = writeln!(
            summary,
            "- {}: through tierstore {:+.2} ms ({percent:+.1}%) at the median of the last byte",
            shape.name,
            through_p50 - direct_p50
        );
    }
    if settings.endpoint.is_some() {
        for key in &keys {
            client.delete(key).await?;
        }
    }
    writeln!(out, "{table}\n{summary}")?;
    Ok(())
}

fn main() -> Result<(), Failure> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let mut out = std::io::stdout();
    runtime.block_on(run(std::env::args().skip(1), &mut out))
}
