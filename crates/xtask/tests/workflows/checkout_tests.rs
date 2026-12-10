//! The checkouts of `release.yml` ([`super::checkout`]): the file of the repository passes, and
//! each way of checking out a commit whose code is not the one released is named.

use super::checkout::checkout_problems;
use super::lint::release_problems;
use super::{text_of, yaml};

/// The problems [`checkout_problems`] finds in `text`.
fn checkouts(text: &str) -> Vec<String> {
    checkout_problems(&yaml::load(text).expect("parses"))
}

/// `text` with the first `replace` after the line `  <job>:` replaced by `with`.
fn in_job(text: &str, job: &str, replace: &str, with: &str) -> String {
    let start = text
        .find(&format!("\n  {job}:\n"))
        .unwrap_or_else(|| panic!("no job {job}"));
    let offset = text[start..]
        .find(replace)
        .unwrap_or_else(|| panic!("{replace:?} is not in {job}"));
    let at = start + offset;
    format!("{}{with}{}", &text[..at], &text[at + replace.len()..])
}

#[test]
fn release_yml_checks_out_the_commit_released_in_every_job_after_the_plan() {
    // Catches: release.yml of the repository breaking the rule, and a release lint that does
    // not run it.
    let text = text_of("release.yml");
    assert_eq!(checkouts(&text), Vec::<String>::new());
    assert!(
        !release_problems(&text)
            .iter()
            .any(|p| p.contains("checkout ref") || p.contains("WORKFLOW_COMMIT")),
        "{:?}",
        release_problems(&text)
    );
}

#[test]
fn a_job_that_checks_out_another_commit_is_named() {
    // Catches: a job running the tip's code (or the built commit's, which the plan never judged)
    // beside the commit released, a checkout of another repository's code, and `red` pinned to
    // a commit the plan may not have named. Each case is also refused by the release lint.
    let released = "ref: ${{ needs.plan.outputs.commit }}";
    let text = text_of("release.yml");
    for (job, with, says) in [
        (
            "verify",
            "ref: ${{ github.sha }}".to_owned(),
            "verify: checkout ref is ${{ github.sha }}, not ${{ needs.plan.outputs.commit }}",
        ),
        (
            "deploy-check",
            "ref: ${{ github.event.workflow_run.head_sha }}".to_owned(),
            "deploy-check: checkout ref is ${{ github.event.workflow_run.head_sha }}, not ${{ needs.plan.outputs.commit }}",
        ),
        (
            "publish",
            String::new(),
            "publish: checkout ref is (none), not ${{ needs.plan.outputs.commit }}",
        ),
        (
            "formula",
            format!("{released}\n          repository: example/other"),
            "formula: checks out example/other, not this repository",
        ),
    ] {
        let changed = in_job(&text, job, released, &with);
        assert!(
            checkouts(&changed).iter().any(|p| p == says),
            "{job}: {:?}",
            checkouts(&changed)
        );
        assert!(
            release_problems(&changed).iter().any(|p| p == says),
            "{job}"
        );
    }
    let red = in_job(
        &text,
        "red",
        "persist-credentials: false",
        "ref: ${{ needs.plan.outputs.commit }}\n          persist-credentials: false",
    );
    assert_eq!(
        checkouts(&red),
        vec!["red: checkout ref is ${{ needs.plan.outputs.commit }}, not (none)".to_owned()]
    );
}

#[test]
fn a_manual_run_that_does_not_name_the_commit_of_its_workflows_is_named() {
    // Catches: `release manual` not told which commit's workflows the run follows (so it cannot
    // refuse an older commit with other workflows), or told the commit it releases instead.
    let text = text_of("release.yml");
    let flag = " --workflow-commit \"$WORKFLOW_COMMIT\"";
    assert!(text.contains(flag));
    assert_eq!(
        checkouts(&text.replace(flag, "")),
        vec![
            "plan: the manual step does not pass --workflow-commit \"$WORKFLOW_COMMIT\" to release manual"
                .to_owned()
        ]
    );
    let env = "WORKFLOW_COMMIT: ${{ github.sha }}";
    assert!(text.contains(env));
    assert_eq!(
        checkouts(&text.replace(env, "WORKFLOW_COMMIT: ${{ inputs.commit }}")),
        vec![
            "plan: the manual step's WORKFLOW_COMMIT is ${{ inputs.commit }}, not ${{ github.sha }}"
                .to_owned()
        ]
    );
}
