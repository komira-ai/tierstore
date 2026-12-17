//! How long the reads of what each holder of the cache holds keep the in-process store's locks,
//! on a store the size of a busy node's (`tierstore::server::local_cache::held_bench::HeldBench`): the walk of
//! every open entry that the control socket's `holders` makes, with the store's ledger and its map
//! of entries locked for the whole walk, and the read of the bytes the store keeps for each
//! holder that a scrape of `/metricz` makes, with the ledger alone locked. Each read is timed
//! whole: the locks are taken at its start and given back at its end, so its time is the time it
//! holds them.
//!
//! And the cost the kept bytes add to a hold: one more session holds every group of
//! `--late-packs` of the entries, which it shares with their sessions, in one hold as a mount's
//! admission does, and ends its holds on them as a mount's end does; each is timed whole (each
//! holds the ledger and the map of entries for its whole time).
//!
//! The store is made under `<scratch>/held-run`, which is removed first and at the end. Its
//! entries are not closed at the end: the process ends and the directory is removed, so the
//! measurement does not wait for tens of thousands of closes.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use tierstore::server::local_cache::held_bench::{GROUP_BYTES, HeldBench, Shape};

use crate::Error;
use crate::clock::Clock;
use crate::report::{Table, num};
use crate::stats::{Summary, summarize};

/// The flags of the `held` verb.
#[derive(Debug, Clone, clap::Args)]
pub struct Args {
    /// The directory the verb writes `held.jsonl` and `held.md` to.
    #[arg(long)]
    pub out: PathBuf,
    /// The directory the store goes under (in `held-run`, which the verb removes at the end).
    #[arg(long)]
    pub scratch: PathBuf,
    /// The entries open.
    #[arg(long, default_value_t = 57_000)]
    pub entries: u64,
    /// The tree sessions holding them.
    #[arg(long, default_value_t = 200)]
    pub sessions: u64,
    /// The sessions holding each entry.
    #[arg(long, default_value_t = 8)]
    pub per_entry: u64,
    /// The groups of 16 MiB of each pack, every one held.
    #[arg(long, default_value_t = 4)]
    pub groups: u32,
    /// The threads that open the entries.
    #[arg(long, default_value_t = 64)]
    pub threads: usize,
    /// How many times each read, and the late hold and end, are timed.
    #[arg(long, default_value_t = 20)]
    pub reads: usize,
    /// The packs the late session holds.
    #[arg(long, default_value_t = 1_000)]
    pub late_packs: u64,
}

impl Args {
    /// The store's shape.
    #[must_use]
    pub fn shape(&self) -> Shape {
        Shape {
            entries: self.entries,
            sessions: self.sessions,
            per_entry: self.per_entry,
            groups: self.groups,
        }
    }
}

/// One timed step.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    /// `walk` (`holders`), `kept` (a scrape), `hold` or `end` (the late session's).
    pub step: String,
    /// The locks the step holds for its whole time.
    pub locks: String,
    /// The entries open.
    pub entries: u64,
    /// The sessions holding them.
    pub sessions: u64,
    /// The sessions holding each entry.
    pub per_entry: u64,
    /// The groups held of each pack.
    pub groups: u32,
    /// The bytes of a group.
    pub group_bytes: u64,
    /// What the step found: the holders a read found, the packs the hold or the end touched.
    pub found: u64,
    /// The times, in milliseconds.
    pub ms: Option<Summary>,
    /// The time the store took to be made, open and held, in seconds.
    pub build_s: f64,
}

/// A duration in milliseconds.
fn millis(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// The times of `reads` calls of `step`, in milliseconds, and what its last call found.
fn timed(clock: &dyn Clock, reads: usize, mut step: impl FnMut() -> u64) -> (Vec<f64>, u64) {
    let mut times = Vec::with_capacity(reads);
    let mut found = 0;
    for _ in 0..reads {
        let start = clock.now();
        found = step();
        times.push(millis(clock.now().saturating_sub(start)));
    }
    (times, found)
}

/// Measures the steps on a store made under `work`.
fn measure(args: &Args, work: &Path, clock: &dyn Clock) -> Result<Vec<Row>, Error> {
    let shape = args.shape();
    let start = clock.now();
    let bench = HeldBench::build(work, shape, args.threads).map_err(Error::net)?;
    let build_s = clock.now().saturating_sub(start).as_secs_f64();
    let row = |step: &str, locks: &str, (times, found): (Vec<f64>, u64)| Row {
        step: step.to_string(),
        locks: locks.to_string(),
        entries: shape.entries,
        sessions: shape.sessions,
        per_entry: shape.per_entry,
        groups: shape.groups,
        group_bytes: GROUP_BYTES,
        found,
        ms: summarize(&times),
        build_s,
    };
    let walk = timed(clock, args.reads, || bench.walk() as u64);
    let kept = timed(clock, args.reads, || bench.kept() as u64);
    let (mut holds, mut ends, mut late) = (Vec::new(), Vec::new(), 0);
    for _ in 0..args.reads {
        let start = clock.now();
        bench.hold_late(args.late_packs).map_err(Error::net)?;
        holds.push(millis(clock.now().saturating_sub(start)));
        let start = clock.now();
        late = u64::from(bench.end_late(args.late_packs));
        ends.push(millis(clock.now().saturating_sub(start)));
    }
    let rows = vec![
        row("walk", "ledger, map of entries", walk),
        row("kept", "ledger", kept),
        row("hold", "ledger, map of entries", (holds, late)),
        row("end", "ledger, map of entries", (ends, late)),
    ];
    // Closing every entry would sync each; the process ends instead, and the directory goes.
    std::mem::forget(bench);
    Ok(rows)
}

/// Runs the verb: the store the flags shape, under `<scratch>/held-run`, removed first and
/// afterwards whether the measurement succeeded or not.
///
/// # Errors
/// When the store cannot be made or a hold is refused.
pub fn verb(args: &Args, clock: &dyn Clock) -> Result<Vec<Row>, Error> {
    let work = args.scratch.join("held-run");
    // What an earlier run left (one that was killed) is not opened into this one.
    let _ = std::fs::remove_dir_all(&work);
    let rows = measure(args, &work, clock);
    let _ = std::fs::remove_dir_all(&work);
    rows
}

/// The table of the rows.
#[must_use]
pub fn tables(rows: &[Row]) -> Vec<Table> {
    let mut t = Table::new(
        "The time each step holds the store's locks (ms)",
        &[
            "step",
            "locks",
            "entries",
            "sessions",
            "per entry",
            "groups",
            "found",
            "n",
            "p50",
            "p99",
            "mean",
            "max",
            "build s",
        ],
    );
    for r in rows {
        let ms = |f: fn(&Summary) -> f64| r.ms.as_ref().map_or_else(String::new, |s| num(f(s), 3));
        t.row(vec![
            r.step.clone(),
            r.locks.clone(),
            r.entries.to_string(),
            r.sessions.to_string(),
            r.per_entry.to_string(),
            r.groups.to_string(),
            r.found.to_string(),
            r.ms.as_ref().map_or(0, |s| s.n).to_string(),
            ms(|s| s.p50),
            ms(|s| s.p99),
            ms(|s| s.mean),
            ms(|s| s.max),
            num(r.build_s, 1),
        ]);
    }
    vec![t]
}

#[cfg(test)]
mod tests;
