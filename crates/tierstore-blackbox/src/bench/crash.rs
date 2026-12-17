//! The crash pass: the node's restart after a kill, for caches of the sizes asked for (README.md,
//! "The crash bench"). It judges no time: it prints what the node said of its restart, and when.
//!
//! For each size, in increasing order, on one node and one cache, the pass:
//!
//! 1. writes the objects the cache does not hold yet straight into the upstream and reads each
//!    through the node, so that the node fills it into its cache (`lanes` readers at once);
//! 2. waits `settle`, longer than the node's interval between two writes of its saved index
//!    (30 s), so that the saved index holds those objects;
//! 3. fills one object more, which the saved index does not hold: the state a crash leaves;
//! 4. kills the node (SIGKILL) and starts it again on the same files, reading the node's log as
//!    it is written, every [`POLL`], and stamping each line with the time since the kill, until
//!    the node says it took the write role (or `wait` passed);
//! 5. prints each line the restarted node said (`LOG`) and a summary (`CRASH`), and reads the
//!    last object through the restarted node, checking its bytes.
//!
//! The node's lines have no time of their own: a stamp is the time the pass read the line, late
//! by up to [`POLL`]. The node's own figures (`start: ready N ms after the start began (...)`,
//! `took the write role in N ms`) are in its lines.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use objstore_s3::s3::S3Store;

use super::client;
use super::data;
use super::passes::{emit, joined};
use crate::clock::Stopwatch;
use crate::live::{Live, front_store};
use crate::rig::Rig as _;

/// How often the node's log is read after the kill.
pub(super) const POLL: Duration = Duration::from_millis(10);

/// The line the node says when a tick of its lock took the write role.
const WRITE_ROLE: &str = "took the lock, read-write";

/// The text of the line the node says when its open found the saved index behind the directory
/// and left the read of the directory to the first tick of its lock.
const DEFERRED: &str = "a fill ran since the saved index was written";

/// The text of the line the node says when it is ready, before the milliseconds since its start.
const READY: &str = "start: ready ";

/// The tunables of the pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Crash {
    /// The objects the cache holds at each crash, in increasing order.
    pub objects: Vec<u32>,
    /// The size of each object.
    pub object_bytes: u64,
    /// The readers that fill the cache at once.
    pub lanes: u32,
    /// The wait between the fills and the one fill before the kill.
    pub settle: Duration,
    /// The longest wait after the kill for the node to take the write role.
    pub wait: Duration,
}

impl Crash {
    /// The `PLAN` line of the pass.
    pub(super) fn plan_line(&self) -> String {
        let objects: Vec<String> = self.objects.iter().map(ToString::to_string).collect();
        format!(
            "PLAN pass=crash crash_objects={} crash_object_bytes={} crash_lanes={} crash_settle_secs={} crash_wait_secs={}",
            objects.join(","),
            self.object_bytes,
            self.lanes,
            self.settle.as_secs(),
            self.wait.as_secs()
        )
    }
}

/// A line of the node's log, and when the pass read it: the time since the kill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Seen {
    pub at: Duration,
    pub line: String,
}

/// The end of the node's log, read from where it was when it was made.
#[derive(Debug)]
pub(super) struct Tail {
    path: PathBuf,
    offset: u64,
    partial: String,
}

impl Tail {
    /// The log at `path`, read from its end now (from its start when it is not there).
    pub(super) fn at_end(path: PathBuf) -> Self {
        let offset = std::fs::metadata(&path).map_or(0, |meta| meta.len());
        Self {
            path,
            offset,
            partial: String::new(),
        }
    }

    /// The whole lines written since the last read; none when the log cannot be read.
    pub(super) fn read(&mut self) -> Vec<String> {
        let mut bytes = Vec::new();
        let read = std::fs::File::open(&self.path).and_then(|mut file| {
            file.seek(SeekFrom::Start(self.offset))?;
            file.read_to_end(&mut bytes)
        });
        let Ok(read) = read else {
            return Vec::new();
        };
        self.offset += read as u64;
        self.partial.push_str(&String::from_utf8_lossy(&bytes));
        let Some(last) = self.partial.rfind('\n') else {
            return Vec::new();
        };
        let whole: String = self.partial.drain(..=last).collect();
        whole.lines().map(str::to_owned).collect()
    }
}

/// Reads `tail` every [`POLL`] and stamps each line on `clock`, until a line says the node took
/// the write role or the reads are made (`wait` over [`POLL`], and one more): every line read, a
/// line of the write role last if one came.
pub(super) async fn watch(mut tail: Tail, clock: Stopwatch, wait: Duration) -> Vec<Seen> {
    let reads = wait.as_millis() / POLL.as_millis() + 1;
    let mut seen = Vec::new();
    for _ in 0..reads {
        let lines = tail.read();
        let at = clock.elapsed();
        for line in lines {
            let took = line.contains(WRITE_ROLE);
            seen.push(Seen { at, line });
            if took {
                return seen;
            }
        }
        tokio::time::sleep(POLL).await;
    }
    seen
}

/// What a restart of a cache of `objects` objects prints, from what a watch of `wait` read
/// (`seen`): its `LOG` lines and its summary, and whether it passed, which it did when the node
/// said it took the write role; the lines come either way, so that a restart that failed shows
/// what the node said.
///
/// # Errors
/// No line said the node took the write role within `wait`.
pub(super) fn restart_lines(
    objects: u32,
    seen: &[Seen],
    wait: Duration,
) -> (Vec<String>, Result<(), String>) {
    let mut lines = log_lines(objects, seen);
    lines.push(summary(objects, seen));
    let took = seen
        .last()
        .is_some_and(|last| last.line.contains(WRITE_ROLE));
    let passed = if took {
        Ok(())
    } else {
        Err(format!(
            "the node did not say {WRITE_ROLE:?} within {} s of the kill",
            wait.as_secs()
        ))
    };
    (lines, passed)
}

/// The milliseconds of `at`, as the lines say them.
fn millis(at: Duration) -> u128 {
    at.as_millis()
}

/// The milliseconds a ready line says the start took, if `line` is one.
fn ready_ms(line: &str) -> Option<u64> {
    let (_, after) = line.split_once(READY)?;
    let (ms, _) = after.split_once(" ms after")?;
    ms.parse().ok()
}

/// The `LOG` lines of a restart of a cache of `objects` objects: what the node said, each with
/// the time it was read.
pub(super) fn log_lines(objects: u32, seen: &[Seen]) -> Vec<String> {
    seen.iter()
        .map(|seen| {
            format!(
                "LOG objects={objects} at_ms={} {}",
                millis(seen.at),
                seen.line
            )
        })
        .collect()
}

/// The `CRASH` line of a restart of a cache of `objects` objects: whether the open left the read
/// of the directory to the first tick (`deferred`), what the node said its start took
/// (`ready_ms`), when its ready line and its line of the write role were read, and the time
/// between the two; `n/a` for what it did not say.
pub(super) fn summary(objects: u32, seen: &[Seen]) -> String {
    let deferred = seen.iter().any(|seen| seen.line.contains(DEFERRED));
    let ready = seen
        .iter()
        .find_map(|seen| Some((seen.at, ready_ms(&seen.line)?)));
    let role = seen
        .iter()
        .find(|seen| seen.line.contains(WRITE_ROLE))
        .map(|seen| seen.at);
    let word = |value: Option<u128>| value.map_or_else(|| "n/a".to_owned(), |v| v.to_string());
    format!(
        "CRASH objects={objects} deferred={} ready_ms={} seen_ready_ms={} seen_write_role_ms={} write_role_after_ready_ms={}",
        if deferred { "yes" } else { "no" },
        word(ready.map(|(_, ms)| u128::from(ms))),
        word(ready.map(|(at, _)| millis(at))),
        word(role.map(millis)),
        word(
            ready
                .zip(role)
                .map(|((ready, _), role)| millis(role.saturating_sub(ready)))
        ),
    )
}

/// The name of the `i`th object of the pass.
fn name(i: u32) -> String {
    format!("cas/bench/crash/{i}")
}

/// The name of the object filled before the kill of the `round`th crash (the first is 0).
fn last_name(round: usize) -> String {
    format!("cas/bench/crash/last/{round}")
}

/// Writes the object `name` of `len` bytes into the upstream `direct` and reads it whole through
/// `node`, checking its bytes: the node fills it into its cache.
async fn fill_one(node: &S3Store, direct: &S3Store, object: &str, len: u64) -> Result<(), String> {
    let seed = data::seed_of(object);
    let key = client::key(object)?;
    let bytes = Bytes::from(data::object(seed, len as usize));
    client::put(direct, &key, &bytes).await?;
    client::get(node, &key, seed, len).await?;
    Ok(())
}

/// Fills the objects `from..to` (module docs, step 1) with `lanes` readers at once, the `i`th
/// taking the objects whose index is `i` modulo `lanes`.
async fn fill(
    node: &Arc<S3Store>,
    direct: &Arc<S3Store>,
    (from, to): (u32, u32),
    crash: &Crash,
) -> Result<(), String> {
    let lanes = crash.lanes.max(1);
    let mut tasks = Vec::new();
    for lane in 0..lanes {
        let (node, direct, len) = (Arc::clone(node), Arc::clone(direct), crash.object_bytes);
        tasks.push(tokio::spawn(async move {
            for i in (from + lane..to).step_by(lanes as usize) {
                fill_one(&node, &direct, &name(i), len).await?;
            }
            Ok::<_, String>(())
        }));
    }
    let mut failed = None;
    for task in tasks {
        if let Err(why) = joined(task, "a filler").await {
            failed = failed.or(Some(why));
        }
    }
    failed.map_or(Ok(()), Err)
}

/// The client of the node's S3 front now: its address is new at each start.
fn node_of(live: &Live) -> Result<Arc<S3Store>, String> {
    front_store(live.node_address())
        .map(Arc::new)
        .map_err(|e| e.to_string())
}

/// Runs the pass (module docs) against `live`, whose upstream `direct` is, printing to `out`.
///
/// # Errors
/// A fill or a read that failed or was answered wrong, a restart that failed, a node that did not
/// take the write role within `wait`, or a report that could not be written.
pub(super) async fn run_crash(
    live: &mut Live,
    direct: &Arc<S3Store>,
    crash: &Crash,
    out: &mut impl std::io::Write,
) -> Result<(), String> {
    let mut held = 0;
    for (round, &objects) in crash.objects.iter().enumerate() {
        let node = node_of(live)?;
        let filled = Stopwatch::start();
        fill(&node, direct, (held, objects.max(held)), crash)
            .await
            .map_err(|why| format!("crash: fill: {why}"))?;
        held = held.max(objects);
        emit(
            out,
            &[format!(
                "FILL objects={held} fill_ms={}",
                millis(filled.elapsed())
            )],
        )?;
        tokio::time::sleep(crash.settle).await;
        let last = last_name(round);
        fill_one(&node, direct, &last, crash.object_bytes)
            .await
            .map_err(|why| format!("crash: the fill before the kill: {why}"))?;
        let tail = Tail::at_end(live.node_log());
        let clock = Stopwatch::start();
        let (restarted, seen) = tokio::join!(live.restart(), watch(tail, clock, crash.wait));
        restarted.map_err(|why| format!("crash: the restart: {why}"))?;
        let (lines, passed) = restart_lines(held, &seen, crash.wait);
        emit(out, &lines)?;
        passed.map_err(|why| format!("crash: {why}"))?;
        let node = node_of(live)?;
        let key = client::key(&last)?;
        client::get(&node, &key, data::seed_of(&last), crash.object_bytes)
            .await
            .map_err(|why| format!("crash: the read after the restart: {why}"))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "crash_tests.rs"]
mod tests;
