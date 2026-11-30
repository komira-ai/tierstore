//! The rule that `release.yml` builds and signs none of the files it publishes
//! ([`build_problems`], called from `lint::release_problems`): every `cargo` there is
//! `cargo xtask <verb>` of [`XTASK_VERBS`], and no step uses the attest actions or `--release`.
//!
//! One build is let through, by its exact line and in one job: [`MAC_CHECK_BUILD`], the debug
//! build of the program the job [`super::desired::MAC_CHECK`] runs (the macOS package started on
//! a Mac before `deploy-mac` ships it). It makes no file the release publishes: the job installs
//! the `.pkg` that `verify` checked, and the program is its test. The same line in any other job,
//! or any other `cargo` in that job, is refused as before.

use super::desired::MAC_CHECK;

/// The `cargo xtask` verbs release.yml may run; the others build or fetch.
const XTASK_VERBS: [&str; 5] = ["--help", "channels", "release", "sums", "verify-assets"];

/// The one step of [`MAC_CHECK`] that builds: the check program, a debug build of the workspace's
/// own crate at the release's commit, from `Cargo.lock`.
pub const MAC_CHECK_BUILD: &str =
    "cargo build --locked -p tierstore-blackbox --bin tierstore-mac-check";

/// The job a line of a workflow's text opens (`  <name>:` at the indent of the jobs), if it opens
/// one.
fn job_opened(line: &str) -> Option<&str> {
    let name = line.strip_prefix("  ")?.strip_suffix(':')?;
    let job = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    job.then_some(name)
}

/// A line of `text` that builds, fetches or signs: a `cargo` that is not `cargo xtask <verb>`
/// of [`XTASK_VERBS`], or the attest actions; but [`MAC_CHECK_BUILD`] as the `run:` of a step of
/// the job [`MAC_CHECK`].
///
/// The rule is about the release FILES: nothing in release.yml builds or signs what is
/// published. Each job compiles xtask (`cargo xtask --help`), which produces no release file;
/// do not tighten this rule to forbid it.
pub fn build_problems(text: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut in_jobs = false;
    let mut job = "";
    for (n, line) in text.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        if !line.is_empty() && !line.starts_with(char::is_whitespace) {
            // A top-level key: the jobs are below `jobs:` alone.
            in_jobs = line == "jobs:";
            job = "";
        } else if let Some(name) = job_opened(line).filter(|_| in_jobs) {
            job = name;
        }
        let step = line.trim_start();
        let step = step.strip_prefix("- ").unwrap_or(step);
        if job == MAC_CHECK && step.strip_prefix("run: ") == Some(MAC_CHECK_BUILD) {
            continue;
        }
        let mut words = line.split_whitespace().peekable();
        while let Some(word) = words.next() {
            let next = words.peek().copied().unwrap_or_default();
            let after = line
                .split_once("cargo xtask ")
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .unwrap_or_default();
            let bad = match word {
                "cargo" => next != "xtask" || !XTASK_VERBS.contains(&after),
                _ => word.contains("attest-") || word == "--release",
            };
            if bad {
                problems.push(format!("line {}: release.yml builds or signs", n + 1));
                break;
            }
        }
    }
    problems
}
