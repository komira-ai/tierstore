//! Which commit each job of `release.yml` checks out, so that every job of a release runs one
//! commit's code with the workflows committed with it.
//!
//! `release.yml` is read from the tip of `main` (`github.sha`), and the plan picks the commit
//! released, which may be older; `cargo xtask release plan` and `release manual` refuse one whose
//! `.github/` differs from `github.sha`'s. That holds a run together only when every job checks
//! out one of those two commits for the code it runs, so [`checkout_problems`] refuses
//! release.yml when:
//! - a job other than `plan` and `red` checks out anything but [`RELEASED`], the commit the plan
//!   names, or checks out another repository (the plan job's checkout, [`PLAN_REF`] of
//!   [`super::lint`], is held there);
//! - `red` checks out a `ref` of its own: it runs whatever the plan did, a plan that failed before
//!   naming a commit included, so it takes the commit of the workflow, the default;
//! - the step of a manual run does not pass [`MANUAL_FLAG`] with [`WORKFLOW_COMMIT`]: without it
//!   `release manual` cannot refuse a commit whose workflows are not the run's.
//!
//! The jobs that call `mac-check.yml` pass it [`RELEASED`] as `commit`, which it checks out
//! (both held by [`super::mac_check`]).

use super::hostkeeper::{at, steps};
use super::lint::{entries, entry};
use super::yaml::Node;

/// The checkout of every job after the plan but `red`: the commit released.
pub const RELEASED: &str = "${{ needs.plan.outputs.commit }}";

/// What `release manual` is told of the commit whose workflows the run follows.
pub const MANUAL_FLAG: &str = "--workflow-commit \"$WORKFLOW_COMMIT\"";

/// The value of `WORKFLOW_COMMIT` on the step of a manual run.
pub const WORKFLOW_COMMIT: &str = "${{ github.sha }}";

/// `value` for a message: the text, or `(none)`.
fn shown(value: Option<&str>) -> &str {
    value.unwrap_or("(none)")
}

/// One line per way release.yml (`doc`) checks out a commit other than the ones above.
pub fn checkout_problems(doc: &Node) -> Vec<String> {
    let mut problems = Vec::new();
    for (name, job) in entry(doc, "jobs").map_or(&[][..], entries) {
        let name = name.as_str().unwrap_or_default();
        if name == "plan" {
            continue;
        }
        let want = (name != "red").then_some(RELEASED);
        for step in steps(Some(job)) {
            let checkout = at(step, &["uses"]).is_some_and(|u| u.starts_with("actions/checkout@"));
            if !checkout {
                continue;
            }
            let got = at(step, &["with", "ref"]);
            if got != want {
                problems.push(format!(
                    "{name}: checkout ref is {}, not {}",
                    shown(got),
                    shown(want)
                ));
            }
            if let Some(repository) = at(step, &["with", "repository"]) {
                problems.push(format!(
                    "{name}: checks out {repository}, not this repository"
                ));
            }
        }
    }
    let plan = entry(doc, "jobs").and_then(|j| entry(j, "plan"));
    let manual = steps(plan)
        .iter()
        .find(|s| at(s, &["id"]) == Some("manual"));
    let run = manual.and_then(|s| at(s, &["run"])).unwrap_or_default();
    if !run.contains(MANUAL_FLAG) {
        problems.push(format!(
            "plan: the manual step does not pass {MANUAL_FLAG} to release manual"
        ));
    }
    let env = manual.and_then(|s| at(s, &["env", "WORKFLOW_COMMIT"]));
    if env != Some(WORKFLOW_COMMIT) {
        problems.push(format!(
            "plan: the manual step's WORKFLOW_COMMIT is {}, not {WORKFLOW_COMMIT}",
            shown(env)
        ));
    }
    problems
}
