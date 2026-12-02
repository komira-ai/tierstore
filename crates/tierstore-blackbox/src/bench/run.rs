//! The run: the upstream and the node started, the header printed, the passes run, both stopped.

use std::io::Write;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser as _;

use super::args::{Args, Programs};
use super::passes::{Targets, run_all};
use super::procfs;
use super::sample::Probes;
use crate::driver::budget_mib;
use crate::live::{Live, NodeCommand, Setup, front_store};
use crate::os;
use crate::rig::Rig as _;

/// The `local_cache.max_concurrent_fills` of the bench's node.
const FILLS: u32 = 16;

/// The program: the flags, then the run; 0 when it passed.
pub fn main() -> ExitCode {
    let args = match Args::try_parse() {
        Ok(args) => args,
        Err(refused) => {
            let _ = refused.print();
            return ExitCode::from(u8::try_from(refused.exit_code()).unwrap_or(2));
        }
    };
    let programs = match args.programs(std::env::current_exe()) {
        Ok(programs) => programs,
        Err(why) => {
            let _ = writeln!(std::io::stderr(), "tierstore-bench: {why}");
            return ExitCode::from(1);
        }
    };
    let tierstore = programs.tierstore.clone();
    let command: NodeCommand = Box::new(move |file: &Path| {
        let mut command = Command::new(&tierstore);
        command.arg("--config").arg(file);
        command
    });
    let ran = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|why| format!("the runtime: {why}"))
        .and_then(|runtime| {
            runtime.block_on(run(&programs, &args, command, &mut std::io::stdout()))
        });
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            let _ = writeln!(std::io::stdout(), "FAIL {why}");
            ExitCode::from(1)
        }
    }
}

/// Starts `fake-s3` and the node (`node` is the command that runs it with its file), prints the
/// header, runs every pass, and stops both.
///
/// # Errors
/// What did not start, a scratch directory too small for the plan, the first wrong answer or
/// failure of a pass, or a program that did not stop as asked.
pub async fn run(
    programs: &Programs,
    args: &Args,
    node: NodeCommand,
    out: &mut impl Write,
) -> Result<(), String> {
    let size = os::disk_bytes(&programs.scratch).map_err(|e| e.to_string())?;
    let budget = budget_mib(size, false);
    let (plan, cuts) = args.plan().fit(budget)?;
    let setup = Setup {
        dir: programs.scratch.join("node"),
        fake_s3: programs.fake_s3.clone(),
        small_disk: None,
        budget_mib: budget,
        max_placements: None,
        write_through: true,
        max_concurrent_fills: Some(FILLS),
        answer_delay_ms: args.upstream_delay_ms(),
        fs: false,
        socket_wait: Duration::ZERO,
        switching: false,
        handover_wait: Duration::ZERO,
    };
    let live = Live::start(setup, node).await?;
    let ran = pass_through(&live, programs, args, plan, size, &cuts, out).await;
    let stopped = live.stop().await;
    ran.and(stopped)
}

/// The header and the passes against the running `live`.
async fn pass_through(
    live: &Live,
    programs: &Programs,
    args: &Args,
    plan: super::plan::Plan,
    size: u64,
    cuts: &[String],
    out: &mut impl Write,
) -> Result<(), String> {
    let device = procfs::device_of(&programs.scratch).ok();
    let free = procfs::free_bytes(&programs.scratch).ok();
    let device_text = device.map_or_else(
        || "unavailable".to_owned(),
        |(major, minor)| format!("{major}:{minor}"),
    );
    let free_text = free.map_or_else(|| "unavailable".to_owned(), |free| free.to_string());
    let (node_pid, fake_pid) = live.pids();
    let mut header = vec![
        format!("HOST {}", procfs::machine()),
        format!(
            "SCRATCH {} size_bytes={size} free_bytes={free_text} device={device_text}",
            programs.scratch.display()
        ),
        format!("NODE {}", live.node_line()),
        format!(
            "UPSTREAM fake-s3 answer_delay_ms={}",
            args.upstream_delay_ms()
        ),
        format!(
            "PLAN put_count={} miss_count={} objects={} readers={} hit_rounds={} object_mib={}",
            plan.put_count,
            plan.miss_count,
            plan.objects,
            plan.readers,
            plan.hit_rounds,
            plan.object_bytes >> 20
        ),
    ];
    header.extend(cuts.iter().map(|cut| format!("NOTE {cut}")));
    for line in header {
        writeln!(out, "{line}").map_err(|why| format!("the report: {why}"))?;
    }
    let probes = Probes {
        node_pid,
        fake_pid: Some(fake_pid),
        metrics: live.node_address().to_owned(),
        control: Some(live.upstream_control().to_owned()),
        device,
        hz: rustix::param::clock_ticks_per_second(),
    };
    let targets = Targets {
        node: Arc::new(front_store(live.node_address()).map_err(|e| e.to_string())?),
        direct: Arc::new(front_store(live.upstream_address()).map_err(|e| e.to_string())?),
        plan,
        cache: live.cache_dir().to_owned(),
    };
    run_all(&targets, &probes, out).await
}
