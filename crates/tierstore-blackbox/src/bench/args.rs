//! The flags of `tierstore-bench` and the programs and directory they name.

use std::path::PathBuf;

use clap::Parser;

use super::plan::Plan;
use crate::driver::PACKAGED_BINARY;

/// The scratch directory under the root of the first form.
const ROOT_SCRATCH: &str = "var/tmp/tierstore-bench";

/// The flags of `tierstore-bench`.
#[derive(Clone, Debug, Parser)]
#[command(
    name = "tierstore-bench",
    about = "The passthrough bench: a client through a tierstore node and the same client straight to its upstream, on one machine"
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
    /// What the run does.
    pub(super) fn plan(&self) -> Plan {
        Plan {
            put_count: self.put_count,
            miss_count: self.miss_count,
            objects: self.objects,
            readers: self.readers,
            hit_rounds: self.hit_rounds,
            object_bytes: u64::from(self.object_mib) << 20,
        }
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
