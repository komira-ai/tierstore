//! The ruleset of `main` (docs/ci-and-release.md, "Merging into main"), as GitHub's REST API takes
//! it: `.github/rulesets/main.json`. GitHub does not read the file; it is the text the ruleset is
//! set from (`gh api --method PUT repos/<owner>/<repo>/rulesets/<id> --input
//! .github/rulesets/main.json`), and [`ruleset_problems`] holds it to the merge queue's table
//! ([`super::merge_queue::REQUIRED`]), so that a required check a workflow has and the ruleset
//! does not name is seen in a pull request and not first on `main`:
//!
//! - it is active on the branch `refs/heads/main`, with a merge queue rule;
//! - it has one required status checks rule, whose checks are exactly the jobs of
//!   [`super::merge_queue::REQUIRED`], each once and each of the GitHub Actions app
//!   ([`ACTIONS_APP`]). A job of that table the rule leaves out is not waited for: the queue lands
//!   a pull request whose run of it failed. A check the rule names that no queued workflow reports
//!   holds every pull request in the queue until it gives up.

use serde_json::Value;

use super::merge_queue::REQUIRED;

/// The id GitHub gives the GitHub Actions app, the app whose checks the ruleset requires.
pub const ACTIONS_APP: u64 = 15368;

/// The ref the ruleset applies to.
pub const MAIN: &str = "refs/heads/main";

/// The required checks the table names, sorted.
pub fn required_checks() -> Vec<&'static str> {
    let mut checks: Vec<&str> = REQUIRED
        .iter()
        .flat_map(|(_, _, jobs)| jobs.iter().copied())
        .collect();
    checks.sort_unstable();
    checks
}

/// One line per way the ruleset `text` fails the merge queue's table.
pub fn ruleset_problems(text: &str) -> Vec<String> {
    let doc: Value = match serde_json::from_str(text) {
        Ok(doc) => doc,
        Err(e) => return vec![format!("not JSON: {e}")],
    };
    let mut problems = Vec::new();
    if doc["target"] != "branch" {
        problems.push(format!("target is {}, not \"branch\"", doc["target"]));
    }
    if doc["enforcement"] != "active" {
        problems.push(format!(
            "enforcement is {}, not \"active\": a ruleset that is not active requires nothing",
            doc["enforcement"]
        ));
    }
    if doc["conditions"]["ref_name"]["include"] != serde_json::json!([MAIN]) {
        problems.push(format!(
            "conditions.ref_name.include is {}, not [\"{MAIN}\"]",
            doc["conditions"]["ref_name"]["include"]
        ));
    }
    let rules = doc["rules"].as_array().map_or(&[][..], Vec::as_slice);
    let of_type = |t: &str| -> Vec<&Value> { rules.iter().filter(|r| r["type"] == t).collect() };
    if of_type("merge_queue").is_empty() {
        problems.push("no merge_queue rule".to_owned());
    }
    match of_type("required_status_checks").as_slice() {
        [rule] => problems.extend(check_problems(rule)),
        [] => problems.push(format!(
            "no required_status_checks rule, so the merge queue waits for none of {:?}",
            required_checks()
        )),
        _ => problems.push("more than one required_status_checks rule".to_owned()),
    }
    problems
}

/// The problems of the one required status checks rule `rule`.
fn check_problems(rule: &Value) -> Vec<String> {
    let checks = rule["parameters"]["required_status_checks"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let mut problems = Vec::new();
    let mut named = Vec::new();
    for check in checks {
        let context = check["context"].as_str().unwrap_or_default();
        if check["integration_id"].as_u64() != Some(ACTIONS_APP) {
            problems.push(format!(
                "check {context:?}: integration_id is {}, not {ACTIONS_APP} (GitHub Actions)",
                check["integration_id"]
            ));
        }
        named.push(context);
    }
    let wanted = required_checks();
    for missing in wanted.iter().filter(|w| !named.contains(*w)) {
        problems.push(format!(
            "check {missing:?} is a required check of the merge queue (merge_queue::REQUIRED) and the ruleset does not name it, so the queue lands a pull request whose run of it failed"
        ));
    }
    for (i, name) in named.iter().enumerate() {
        if !wanted.contains(name) {
            problems.push(format!(
                "check {name:?} is not a job of merge_queue::REQUIRED, so no queue run reports it and the queue waits for it until it gives up"
            ));
        } else if named[..i].contains(name) {
            problems.push(format!("check {name:?} is named twice"));
        }
    }
    problems
}
