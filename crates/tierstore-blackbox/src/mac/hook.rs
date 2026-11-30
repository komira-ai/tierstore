//! The steps of `tierstore update-hook` and `tierstore config-hook` as hostkeeper runs them
//! (`crates/tierstore/docs/update-hook.md`): one process a step, `<program> <verb> <step>
//! [<staged release>] --params <file>`, as root; exit 0 is done, 75 is deferred (hostkeeper runs
//! the step again after the `retry_after_secs` of the last line), anything else failed, and the
//! last line of standard output is the step's report.
//!
//! The params are the manifest's (`config_file`, `service_manager`, `launchd_label`; crates/xtask
//! `release/macos_pkg.rs`, `manifest_json`) and hostkeeper's (`updater.staged_release`,
//! `updater.target_version`), with no previous release: a first install, and a node's first
//! config package.

use std::path::Path;
use std::time::Duration;

use toml::Value;

use super::Mac;

/// The node file the package's manifest names.
pub(crate) const CONFIG_FILE: &str = "/usr/local/tierstore/etc/tierstore.toml";

/// The launchd job the package's manifest names.
pub(crate) const LABEL: &str = "tierstore";

/// The exit status of a deferred step.
const DEFERRED: i32 = 75;

/// How long a step may defer, in all: hostkeeper's `verifyDeadlineSecs` of the package.
pub(crate) const DEFER_WITHIN: Duration = Duration::from_secs(2500);

/// The wait before a deferred step is run again when its report names none.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// The params file of an update whose staged release is `staged` and whose target version is
/// `target`.
pub(crate) fn params(staged: &Path, target: &str) -> String {
    let quoted = |text: &str| Value::String(text.to_owned()).to_string();
    format!(
        "\"updater.staged_release\" = {}\n\"updater.target_version\" = {}\nconfig_file = {}\nservice_manager = \"launchd\"\nlaunchd_label = {}\n",
        quoted(&staged.display().to_string()),
        quoted(target),
        quoted(CONFIG_FILE),
        quoted(LABEL),
    )
}

/// One run of a hook.
pub(crate) struct Step<'a> {
    /// The binary whose verb runs.
    pub program: &'a str,
    /// `update-hook` or `config-hook`.
    pub verb: &'a str,
    /// The step.
    pub step: &'a str,
    /// The staged release, which `prepare` is given as its argument too.
    pub staged: Option<&'a Path>,
    /// The params file.
    pub params: &'a Path,
}

/// The last line of `stdout`, the step's report.
fn report(stdout: &str) -> &str {
    stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
}

/// The `retry_after_secs` of a report, or [`RETRY_AFTER`].
fn retry_after(report: &str) -> Duration {
    serde_json::from_str::<serde_json::Value>(report)
        .ok()
        .and_then(|value| {
            value
                .get("retry_after_secs")
                .and_then(serde_json::Value::as_u64)
        })
        .map_or(RETRY_AFTER, Duration::from_secs)
}

/// Runs `step` until it is done: its report. A deferred step is run again after the wait its
/// report names, as long as that ends within [`DEFER_WITHIN`] of the first run.
///
/// # Errors
/// The step failed, could not be run, or deferred past [`DEFER_WITHIN`]: a sentence with its
/// report and the end of its standard error.
pub(crate) fn run(mac: &mut impl Mac, step: &Step<'_>) -> Result<String, String> {
    let staged = step.staged.map(|path| path.display().to_string());
    let params = step.params.display().to_string();
    let mut args = vec![step.verb, step.step];
    if let Some(staged) = &staged {
        args.push(staged);
    }
    args.extend(["--params", &params]);
    let named = format!("{} {}", step.verb, step.step);
    let began = mac.now();
    loop {
        let ran = mac
            .run(step.program, &args)
            .map_err(|why| format!("{named}: {why}"))?;
        let said = report(&ran.stdout).to_owned();
        if ran.ok() {
            return Ok(said);
        }
        if ran.code == Some(DEFERRED) {
            let wait = retry_after(&said);
            if mac.now() + wait <= began + DEFER_WITHIN {
                mac.pause(wait);
                continue;
            }
            return Err(format!(
                "{named} still deferred after {}s: {said}",
                DEFER_WITHIN.as_secs()
            ));
        }
        let tail: Vec<&str> = ran.stderr.lines().rev().take(5).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        return Err(format!(
            "{named} exited {}: {said} (standard error: {})",
            ran.code
                .map_or_else(|| "on a signal".to_owned(), |code| code.to_string()),
            tail.join(" | ")
        ));
    }
}

#[cfg(test)]
#[path = "hook_tests.rs"]
mod tests;
