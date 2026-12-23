//! Small helpers of the start of a node: [`probe_run_id`], the id of a start for the probe of the
//! cache directory's file system, and [`parse_duration`], the parser of a duration flag, moved
//! here from `server/cli.rs` unchanged, which re-exports them; and [`COMMANDS_HELP`], the end of a
//! start's `--help`. They are here so that `server/cli.rs` stays under the limit of AGENTS.md R12.

use std::time::Duration;

/// The end of `tierstore --help`: the verbs that clap parses, each with its `about`, in the order
/// and the layout of clap's own `Commands:` block, so that a reader of the help, and the build's
/// command reference (buildrules' cli_reference, which reads that block to find the commands it
/// writes the help of), finds them. Text of the help only: a verb is answered before the flags of
/// a start are parsed (`server::verbs::answer`). The verbs read by hand (`update-hook`,
/// `config-hook`, `fs`, `command-helper`) are not listed: they are the host updater's and the
/// node's own, and answer no `--help`. Nor is `cache-volume`, the node's own too (the verb of the
/// cache volume's unit, on Linux). `cli_tests` holds it to the verbs and their `about`.
pub(super) const COMMANDS_HELP: &str = "\
Commands:
  format-epoch   Pause and resume writes for a change of the stored format
  entries        List and show the journal entries of keys
  attachments    The attachments of the virtual build file system of a node; it serves nothing
  gc             Garbage collection of a cache node's cache directory
  stub-backfill  Give every key held only in the cold tier its stub in the hot tier, so that a create-only put of it is refused by the hot store's own write
  tree           The trees of the node's store: a folder put as a tree, named by its id
  mount          Mount a tree of the node's store at a path, read-only, and stay in the foreground until Ctrl-C, SIGTERM or `tierstore unmount <path>`; its source names the agent tierstore-mount, so no host may be called that
  unmount        Remove the mount `tierstore mount` made at a path and release its tree; it succeeds also when the tree was released already
  outbox         The outbox of a node that writes behind: the records it keeps for the operator, the drop of one, and the node's claims

Each command answers `tierstore <command> --help`.";

/// The id of a start for the probe of the cache directory's file system: the proxy id (with any character a
/// key cannot carry replaced by `_`), the time of the start and the process id, so that two
/// starts never share a probe object.
pub(super) fn probe_run_id(proxy_id: &str, now: u64, process: u32) -> String {
    let safe = |c: char| {
        if c.is_ascii_alphanumeric() || c == '-' {
            c
        } else {
            '_'
        }
    };
    let proxy: String = proxy_id.chars().map(safe).collect();
    format!("{proxy}-{now}-{process}")
}

/// A duration: a whole number of `ms`, `s`, `m` or `h`, such as `250ms` or `15m`.
pub(crate) fn parse_duration(text: &str) -> Result<Duration, String> {
    let bad = || format!("{text:?} is not a duration; use a number and ms, s, m or h, as in 15m");
    let unit_at = text.find(|c: char| !c.is_ascii_digit()).ok_or_else(bad)?;
    let (digits, unit) = text.split_at(unit_at);
    let count: u64 = digits.parse().map_err(|_| bad())?;
    let millis = match unit {
        "ms" => 1,
        "s" => 1000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return Err(bad()),
    };
    count
        .checked_mul(millis)
        .map(Duration::from_millis)
        .ok_or_else(bad)
}
