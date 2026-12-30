//! The rules of `beta-front.yml`, the beta check of the Mojo S3 front: the Rust release's
//! conformance runner against the front, `buck2 test` of [`TARGET`] on the build farm.
//!
//! A beta check runs on the merged commit, never on a pull request (docs/design/mojo-tierstore.md,
//! section 6), and its one job holds `id-token: write` for the farm's join under [`JOB_IF`] alone
//! (the lint's write table). [`problems`] refuses the file when:
//! - anything but a push to `main` and a run by hand starts it;
//! - it has another job than [`JOB`], or that job's `if:` is not [`JOB_IF`];
//! - the job has not exactly one step through komira's buck2-farm action, or that step's `args`
//!   is not `test` of [`TARGET`].
//!
//! [`unversioned_pin_allowed`] lets this file pin farm-connect and buck2-farm by commit with no
//! version comment, as farm.yml does (komira tags no release of them).

use super::farm_lane;
use super::lint::{MAIN_ONLY, entries, entry, names};
use super::yaml::{Node, Value};

/// The workflow file.
pub const FILE: &str = "beta-front.yml";
/// Its one job.
pub const JOB: &str = "conformance";
/// The job's `if:`: a run of `main`, pushed or by hand.
pub const JOB_IF: &str = MAIN_ONLY;
/// The buck2 target the job tests.
pub const TARGET: &str = "//src/tierstore_front:rust_conformance";
/// The problem of a file started by anything but a push to `main` and a run by hand.
pub const ON_PROBLEM: &str =
    "beta-front.yml: `on` must be exactly a push to main and workflow_dispatch";

/// Whether `value`, a `uses:` value of [`FILE`], may pin farm-connect or buck2-farm by commit
/// with no version comment.
pub fn unversioned_pin_allowed(file: &str, value: &str) -> bool {
    file == FILE && farm_lane::unversioned_pin_allowed(farm_lane::FILE, value)
}

/// Whether `on` is a push to `[main]` and `workflow_dispatch`, and nothing else.
fn push_to_main_and_by_hand(on: Option<&Node>) -> bool {
    let Some(on) = on.filter(|on| matches!(on.value, Value::Map(_))) else {
        return false;
    };
    let to_main = entry(on, "push").is_some_and(|push| match entries(push) {
        [(key, branches)] => {
            key.as_str() == Some("branches")
                && matches!(&branches.value, Value::Seq(items) if matches!(&items[..], [only] if only.as_str() == Some("main")))
        }
        _ => false,
    });
    names(Some(on)) == ["push", "workflow_dispatch"] && to_main
}

/// The steps of `job`.
fn steps(job: &Node) -> &[Node] {
    match entry(job, "steps").map(|s| &s.value) {
        Some(Value::Seq(items)) => items,
        _ => &[],
    }
}

/// One line per way the workflow `file` breaks a rule of [`FILE`] (module header); none for
/// another file.
pub fn problems(file: &str, doc: &Node) -> Vec<String> {
    if file != FILE {
        return Vec::new();
    }
    let mut problems = Vec::new();
    if !push_to_main_and_by_hand(entry(doc, "on")) {
        problems.push(ON_PROBLEM.to_owned());
    }
    let jobs = entry(doc, "jobs").map_or(&[][..], entries);
    if !jobs.iter().any(|(name, _)| name.as_str() == Some(JOB)) {
        problems.push(format!("{FILE}: no job {JOB}"));
    }
    for (name, job) in jobs {
        let name = name.as_str().unwrap_or_default();
        if name != JOB {
            problems.push(format!("job {name} is not a job of {FILE}"));
            continue;
        }
        if entry(job, "if").and_then(Node::as_str) != Some(JOB_IF) {
            problems.push(format!("job {JOB}: its `if:` must be {JOB_IF}"));
        }
        let testing: Vec<&Node> = steps(job)
            .iter()
            .filter(|s| {
                entry(s, "uses")
                    .and_then(Node::as_str)
                    .and_then(|u| u.strip_prefix(farm_lane::BUCK2_FARM))
                    .is_some_and(|rest| rest.starts_with('@'))
            })
            .collect();
        let want = format!("test {TARGET}");
        match &testing[..] {
            [only]
                if entry(only, "with")
                    .and_then(|w| entry(w, "args"))
                    .and_then(Node::as_str)
                    == Some(want.as_str()) => {}
            _ => problems.push(format!(
                "job {JOB}: exactly one step must use {} with args `{want}`",
                farm_lane::BUCK2_FARM
            )),
        }
    }
    problems
}
