//! The rules of `beta-front.yml` ([`super::beta_front`]): the committed file passes, and each rule
//! is shown to refuse its defect by putting it into the committed workflow and reading the exact
//! problems the lint reports.

use super::beta_front::{FILE, JOB_IF, ON_PROBLEM, TARGET, unversioned_pin_allowed};
use super::lint::lint;
use super::text_of;

/// The committed beta-front.yml with its one occurrence of `from` replaced by `to`.
fn with(from: &str, to: &str) -> String {
    let text = text_of(FILE);
    assert_eq!(text.matches(from).count(), 1, "{from:?} once in {FILE}");
    text.replace(from, to)
}

#[test]
fn the_committed_beta_front_passes_the_lint() {
    // Catches: a rule that refuses the file it was written for.
    assert_eq!(lint(FILE, &text_of(FILE)), Vec::<String>::new());
}

#[test]
fn a_pull_request_trigger_is_refused() {
    // Catches: the beta check run on a pull request, with the farm's token.
    let text = with("on:\n  push:", "on:\n  pull_request:\n  push:");
    assert_eq!(lint(FILE, &text), vec![ON_PROBLEM.to_owned()]);
}

#[test]
fn the_token_under_another_if_is_refused() {
    // Catches: the job's OIDC token held on a run that is not of main.
    let text = with(
        &format!("if: {JOB_IF}"),
        "if: ${{ github.event_name == 'push' }}",
    );
    let problems = lint(FILE, &text);
    assert!(
        problems.contains(&format!("job conformance: its `if:` must be {JOB_IF}")),
        "{problems:?}"
    );
    assert!(
        problems.iter().any(|p| p.contains("id-token")),
        "{problems:?}"
    );
}

#[test]
fn another_target_or_a_second_job_is_refused() {
    // Catches: the beta job turned to build something else, or a job added beside it.
    let other = with(&format!("args: test {TARGET}"), "args: build //:mojo");
    assert_eq!(
        lint(FILE, &other),
        vec![format!(
            "job conformance: exactly one step must use komira-ai/komira/.github/actions/buck2-farm with args `test {TARGET}`"
        )]
    );
    let second = with(
        "jobs:\n",
        "jobs:\n  more:\n    runs-on: ubuntu-24.04\n    timeout-minutes: 5\n    steps:\n      - run: \"true\"\n        timeout-minutes: 1\n",
    );
    assert_eq!(
        lint(FILE, &second),
        vec![format!("job more is not a job of {FILE}")]
    );
}

#[test]
fn an_unversioned_pin_is_allowed_here_and_for_the_farm_actions_alone() {
    // Catches: the exception widened to another file or another action.
    let connect =
        "komira-ai/komira/.github/actions/farm-connect@b2080fe989248adf9b47d4bd14c0ecefa0802f79";
    assert!(unversioned_pin_allowed(FILE, connect));
    assert!(!unversioned_pin_allowed("beta.yml", connect));
    assert!(!unversioned_pin_allowed(
        FILE,
        "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1"
    ));
}
