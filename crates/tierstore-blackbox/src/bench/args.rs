//! The flags of `tierstore-bench` and the programs and directory they name.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, ValueEnum};

use super::crash::Crash;
use super::heap::Heap;
use super::plan::Plan;
use crate::driver::PACKAGED_BINARY;

/// The scratch directory under the root of the first form.
const ROOT_SCRATCH: &str = "var/tmp/tierstore-bench";

/// What a run does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum Pass {
    /// The passes of the passthrough bench: a client through the node and straight to the upstream.
    Passthrough,
    /// The heap pass: reads replayed over a warm cache for a long time, the node's memory sampled.
    Heap,
    /// The crash pass: the node killed and started again over caches of the sizes asked for.
    Crash,
}

/// The flags of `tierstore-bench`.
#[derive(Clone, Debug, Parser)]
#[command(
    name = "tierstore-bench",
    about = "The passthrough bench: a client through a tierstore node and the same client straight to its upstream, on one machine; with --pass heap, reads replayed over a warm cache with the node's memory sampled; with --pass crash, the node's restart after a kill over caches of the sizes asked for"
)]
pub struct Args {
    /// The root the package under test was unpacked onto, in place of the three flags below.
    #[arg(conflicts_with_all = ["tierstore", "fake_s3", "scratch"])]
    root: Option<PathBuf>,
    /// The node binary.
    #[arg(long, required_unless_present = "root")]
    tierstore: Option<PathBuf>,
    /// The `fake-s3` program, the node's upstream and the direct arm's.
    #[arg(long, required_unless_present = "root")]
    fake_s3: Option<PathBuf>,
    /// The directory the node's files, cache and logs are made under.
    #[arg(long, required_unless_present = "root")]
    scratch: Option<PathBuf>,
    /// The PUTs of `put-8m`, each arm.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..))]
    put_count: u32,
    /// The misses of `miss-8m`, each arm.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..))]
    miss_count: u32,
    /// The objects the 16-reader passes read.
    #[arg(long, default_value_t = 32, value_parser = clap::value_parser!(u32).range(1..))]
    objects: u32,
    /// The readers of the 16-reader passes.
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u32).range(1..))]
    readers: u32,
    /// The rounds of the hit passes.
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u32).range(1..))]
    hit_rounds: u32,
    /// The size of every object, in MiB.
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u32).range(1..=64))]
    object_mib: u32,
    /// The milliseconds `fake-s3` holds each answer: an upstream's first-byte time.
    #[arg(long, default_value_t = 10)]
    upstream_delay_ms: u64,
    /// What the run does: the passthrough passes, the heap pass (the `heap` flags below it), or
    /// the crash pass (the `crash` flags).
    #[arg(long, value_enum, default_value_t = Pass::Passthrough)]
    pass: Pass,
    /// The minutes the heap pass replays reads for (0: the baseline sample only).
    #[arg(long, default_value_t = 24)]
    heap_minutes: u32,
    /// The seconds of rest after each wave of the heap pass: longer than the node's blocking
    /// threads live idle (10 s), so that they end and the next wave makes new ones.
    #[arg(long, default_value_t = 15, value_parser = clap::value_parser!(u32).range(1..))]
    heap_idle_secs: u32,
    /// The seconds between the samples of the node's memory in the heap pass.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u32).range(1..))]
    sample_secs: u32,
    /// The readers of each wave of the heap pass, comma-separated: the waves take them in turn.
    #[arg(
        long,
        value_delimiter = ',',
        default_values_t = [64u32, 256, 512, 128],
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    heap_readers: Vec<u32>,
    /// The objects the cache holds at each crash of the crash pass, comma-separated, in
    /// increasing order: one cache grows from one crash to the next.
    #[arg(
        long,
        value_delimiter = ',',
        default_values_t = [20_000u32, 80_000],
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    crash_objects: Vec<u32>,
    /// The size of each object of the crash pass, in bytes.
    #[arg(long, default_value_t = 1024, value_parser = clap::value_parser!(u32).range(1..=1_048_576))]
    crash_object_bytes: u32,
    /// The readers that fill the cache at once in the crash pass.
    #[arg(long, default_value_t = 16, value_parser = clap::value_parser!(u32).range(1..))]
    crash_lanes: u32,
    /// The seconds the crash pass waits after its fills and before the one fill before the
    /// kill: longer than the node's 30 s between two writes of its saved index, so that the
    /// file holds the fills.
    #[arg(long, default_value_t = 35)]
    crash_settle_secs: u64,
    /// The most seconds the crash pass waits after a kill for the node to take the write role.
    #[arg(long, default_value_t = 600)]
    crash_wait_secs: u64,
}

/// The programs a run starts and its directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Programs {
    /// The node binary.
    pub tierstore: PathBuf,
    /// The `fake-s3` program.
    pub fake_s3: PathBuf,
    /// The directory of the run's files.
    pub scratch: PathBuf,
}

impl Args {
    /// What the run does. The heap pass puts and misses nothing, reads no round of its own and
    /// can do with one object, so its plan is the objects alone, which a small cache cuts. The
    /// crash pass has its own sizes ([`crash`](Self::crash)): its plan is one object.
    pub(super) fn plan(&self) -> Plan {
        let object_bytes = u64::from(self.object_mib) << 20;
        match self.pass {
            Pass::Passthrough => Plan {
                put_count: self.put_count,
                miss_count: self.miss_count,
                objects: self.objects,
                readers: self.readers,
                hit_rounds: self.hit_rounds,
                object_bytes,
            },
            Pass::Heap => Plan {
                put_count: 0,
                miss_count: 0,
                objects: self.objects,
                readers: 1,
                hit_rounds: 0,
                object_bytes,
            },
            Pass::Crash => Plan {
                put_count: 0,
                miss_count: 0,
                objects: 1,
                readers: 1,
                hit_rounds: 0,
                object_bytes: u64::from(self.crash_object_bytes),
            },
        }
    }

    /// The crash pass's tunables; none when the run is another pass.
    pub(super) fn crash(&self) -> Option<Crash> {
        (self.pass == Pass::Crash).then(|| Crash {
            objects: self.crash_objects.clone(),
            object_bytes: u64::from(self.crash_object_bytes),
            lanes: self.crash_lanes,
            settle: Duration::from_secs(self.crash_settle_secs),
            wait: Duration::from_secs(self.crash_wait_secs),
        })
    }

    /// The heap pass's tunables; none when the run is the passthrough passes.
    pub(super) fn heap(&self) -> Option<Heap> {
        (self.pass == Pass::Heap).then(|| Heap {
            minutes: self.heap_minutes,
            idle: Duration::from_secs(u64::from(self.heap_idle_secs)),
            sample: Duration::from_secs(u64::from(self.sample_secs)),
            readers: self.heap_readers.clone(),
        })
    }

    /// The milliseconds `fake-s3` holds each answer.
    pub(super) fn upstream_delay_ms(&self) -> u64 {
        self.upstream_delay_ms
    }

    /// The programs and the scratch directory: the flags', or, under a root, the package's
    /// binary, the `fake-s3` beside `exe` (the path of this program) and the root's scratch
    /// directory, made if it is not there.
    ///
    /// # Errors
    /// The path of this program is not known, or the scratch directory cannot be made.
    pub fn programs(&self, exe: std::io::Result<PathBuf>) -> Result<Programs, String> {
        let Some(root) = &self.root else {
            return match (&self.tierstore, &self.fake_s3, &self.scratch) {
                (Some(tierstore), Some(fake_s3), Some(scratch)) => Ok(Programs {
                    tierstore: tierstore.clone(),
                    fake_s3: fake_s3.clone(),
                    scratch: scratch.clone(),
                }),
                _ => {
                    Err("--tierstore, --fake-s3 and --scratch are needed without a root".to_owned())
                }
            };
        };
        let exe = exe.map_err(|why| format!("the path of this program: {why}"))?;
        let beside = exe
            .parent()
            .ok_or_else(|| format!("{} is in no directory", exe.display()))?;
        let scratch = root.join(ROOT_SCRATCH);
        std::fs::create_dir_all(&scratch).map_err(|why| format!("{}: {why}", scratch.display()))?;
        Ok(Programs {
            tierstore: root.join(PACKAGED_BINARY),
            fake_s3: beside.join("fake-s3"),
            scratch,
        })
    }
}

#[cfg(test)]
#[path = "args_tests.rs"]
mod tests;
