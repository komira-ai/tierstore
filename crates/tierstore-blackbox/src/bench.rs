//! `tierstore-bench`: the passthrough bench. It runs the same client against two ways to the same
//! bytes, a tierstore node (a local cache over an S3 upstream) and the upstream itself, `fake-s3`,
//! on one machine, and prints what each arm took, with samples of the machine (README.md, "The
//! passthrough bench"). With `--pass heap` it runs the heap pass instead: reads replayed over a
//! warm cache for a long time, with the node's memory sampled (README.md, "The heap bench"). With
//! `--pass crash` it runs the crash pass: the node killed and started again over caches of the
//! sizes asked for, with what the node said of each restart (README.md, "The crash bench").
//!
//! ```text
//! tierstore-bench [flags] <root>
//! tierstore-bench --tierstore <binary> --fake-s3 <binary> --scratch <dir> [flags]
//! flags: [--put-count <n>] [--miss-count <n>] [--objects <n>] [--readers <n>] [--hit-rounds <n>]
//!     [--object-mib <n>] [--upstream-delay-ms <n>]
//!     [--pass <passthrough|heap|crash>] [--heap-minutes <n>] [--heap-idle-secs <n>]
//!     [--sample-secs <n>] [--heap-readers <n>,<n>,...]
//!     [--crash-objects <n>,<n>,...] [--crash-object-bytes <n>] [--crash-lanes <n>]
//!     [--crash-settle-secs <n>] [--crash-wait-secs <n>]
//! ```
//!
//! The first form is the driver of a `blackbox_test` of buildrules: the node is
//! `<root>/usr/libexec/tierstore/tierstore`, `fake-s3` is beside this program and the scratch
//! directory is `<root>/var/tmp/tierstore-bench`. It prints one `ROW` line per arm of each pass,
//! a `PAIR` line for the paired passes, a `CHECK` line, and the samples of each pass (`COUNTERS`,
//! `UPSTREAM`, `CPU`, `THREADS`, `DISK`; the heap pass prints `HEAP`, `WAVE` and `HEAPSUM` lines
//! instead, and the crash pass `FILL`, `LOG` and `CRASH` lines), and exits 0 when every request was answered right
//! (status, length and bytes), 1 on a wrong answer or a failure (a `FAIL` line says which) and 2
//! when its flags are refused. It never judges a time.

mod args;
mod client;
mod counters;
mod crash;
mod data;
mod heap;
mod passes;
mod plan;
mod procfs;
mod run;
mod sample;
mod stats;

pub use args::{Args, Programs};
pub use run::{main, run};
