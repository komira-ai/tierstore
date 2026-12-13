//! The rules of the merge queue ([`super::merge_queue`]): each required workflow has the
//! `merge_group` trigger and an unfiltered `pull_request`, no other workflow has the trigger, its
//! jobs are the required checks (and beta.yml's macOS tests and `red`, each under its condition,
//! which no queue run meets), each reports under its own name with nothing written, ci.yml's on a
//! Linux x86_64 runner for every event and beta.yml's skipped for a pull request alone and never on
//! macOS, and no queue run is cancelled. Each rule
//! is shown to refuse its defect by putting it into the committed workflows and reading the exact
//! problems reported.

use super::merge_queue::{BESIDE, CANCEL, GROUP_TAILS, Gate, REQUIRED, merge_queue_problems};
use super::platforms::PUSH_OR_BY_HAND;
use super::platforms_tests::in_job;
use super::red::BETA_RED_IF;
use super::{text_of, workflows};

const CI: &str = "ci.yml";
const BETA: &str = "beta.yml";

/// The committed workflows with `file` replaced by `text`.
fn with_file(file: &str, text: &str) -> Vec<(String, String)> {
    workflows()
        .into_iter()
        .map(|(name, old)| {
            let text = if name == file { text.to_owned() } else { old };
            (name, text)
        })
        .collect()
}

/// The committed workflows with ci.yml's one occurrence of `from` replaced by `to`.
fn ci_with(from: &str, to: &str) -> Vec<(String, String)> {
    let ci = text_of(CI);
    assert_eq!(ci.matches(from).count(), 1, "{from:?} once in ci.yml");
    with_file(CI, &ci.replace(from, to))
}

/// The problems of the committed workflows with ci.yml's `from` replaced by `to`.
fn problems_with(from: &str, to: &str) -> Vec<String> {
    merge_queue_problems(&ci_with(from, to))
}

/// The problems of the committed workflows with beta.yml's one occurrence of `from` replaced by
/// `to`.
fn beta_with(from: &str, to: &str) -> Vec<String> {
    let beta = text_of(BETA);
    assert_eq!(beta.matches(from).count(), 1, "{from:?} once in beta.yml");
    merge_queue_problems(&with_file(BETA, &beta.replace(from, to)))
}

/// The problems of the committed workflows with `from` replaced by `to` in beta.yml's job `job`.
fn beta_job_with(job: &str, from: &str, to: &str) -> Vec<String> {
    merge_queue_problems(&with_file(BETA, &in_job(&text_of(BETA), job, from, to)))
}

/// The `if:` line of beta.yml's test jobs.
const BETA_IF: &str = "    if: ${{ github.event_name != 'pull_request' }}\n";

/// The problems of the committed workflows with ci.yml replaced by `text`.
fn problems_of_ci(text: &str) -> Vec<String> {
    merge_queue_problems(&with_file(CI, text))
}

/// ci.yml's `on:` block, exactly.
const ON: &str = "on:\n  pull_request:\n  merge_group:\n  push:\n    branches: [main]\n";

/// The problem of a job of ci.yml named `job`.
fn job_problem(job: &str, what: &str) -> Vec<String> {
    vec![format!("ci.yml: job {job}: {what}")]
}

/// A minimal ci.yml that passes every rule, for the shapes the committed file does not have.
fn minimal(on: &str, concurrency: &str) -> String {
    format!(
        "{on}{concurrency}jobs:\n  lint:\n    runs-on: ubuntu-latest\n  test:\n    runs-on: ubuntu-24.04\n"
    )
}

#[test]
fn the_committed_workflows_pass_every_rule() {
    // Catches: a committed workflow the rules below would refuse, or rules that refuse the files
    // they were written for.
    assert_eq!(merge_queue_problems(&workflows()), Vec::<String>::new());
}

#[test]
fn the_required_checks_are_lint_and_test_of_ci_and_the_linux_arm64_beta_test() {
    // Catches: the table the ruleset is written from losing or gaining a check unseen, a beta
    // test that a pull request would run, or the macOS tests made a check of the queue again; the
    // ruleset's required status checks name exactly these three, and beta.yml's macOS tests and
    // red are the other jobs of a required workflow, each under a condition no queue run meets.
    assert_eq!(
        REQUIRED
            .iter()
            .map(|(f, g, j)| (*f, *g, j.to_vec()))
            .collect::<Vec<_>>(),
        [
            (
                "beta.yml",
                Gate::NotForAPullRequest,
                vec!["beta-linux-arm64"]
            ),
            ("ci.yml", Gate::Always, vec!["lint", "test"]),
        ]
    );
    assert_eq!(
        BESIDE,
        [
            ("beta.yml", "beta-macos-arm64", PUSH_OR_BY_HAND),
            ("beta.yml", "red", BETA_RED_IF),
        ]
    );
}

#[test]
fn a_required_workflow_without_the_trigger_is_refused() {
    // Catches: merge_group dropped from ci.yml, after which every queued pull request waits for
    // lint and test until the queue gives up on it.
    assert_eq!(
        problems_with("  merge_group:\n", ""),
        [
            "ci.yml: no merge_group trigger, so the merge queue waits for its required checks until it gives up"
        ]
    );
    assert_eq!(
        problems_of_ci(&minimal("on: [pull_request, push]\n", "")),
        [
            "ci.yml: no merge_group trigger, so the merge queue waits for its required checks until it gives up"
        ]
    );
    assert_eq!(problems_of_ci(&minimal("", "")), ["ci.yml: no `on`"]);
}

#[test]
fn a_filter_on_merge_group_is_refused_and_its_one_type_is_not() {
    // Catches: a merge_group filtered so that some queue runs start no check; the one type
    // GitHub has, in list or scalar form, is the same as no filter.
    for allowed in ["types: [checks_requested]", "types: checks_requested"] {
        assert_eq!(
            problems_with(
                "  merge_group:\n",
                &format!("  merge_group:\n    {allowed}\n")
            ),
            Vec::<String>::new(),
            "{allowed}"
        );
    }
    assert_eq!(
        problems_with("  merge_group:\n", "  merge_group: {}\n"),
        Vec::<String>::new()
    );
    for filter in [
        "    branches: [main]\n",
        "    types: [checks_requested, other]\n",
        "    types: [checks_requested]\n    branches: [main]\n",
    ] {
        assert_eq!(
            problems_with("  merge_group:\n", &format!("  merge_group:\n{filter}")),
            ["ci.yml: merge_group must have no filter (or `types: [checks_requested]`)"],
            "{filter}"
        );
    }
}

#[test]
fn a_filtered_or_missing_pull_request_trigger_is_refused() {
    // Catches: a pull request whose paths a filter skips never reports lint and test, so it can
    // never be queued; and a required workflow that no pull request starts at all.
    let problem = [
        "ci.yml: pull_request must be a trigger with no filter: a pull request it skips never reports the required checks and cannot be queued",
    ];
    for to in [
        "  pull_request:\n    paths: [crates/**]\n",
        "  pull_request:\n    branches: [main]\n",
        "",
    ] {
        assert_eq!(problems_with("  pull_request:\n", to), problem, "{to:?}");
    }
    assert_eq!(problems_of_ci(&minimal("on: merge_group\n", "")), problem);
}

#[test]
fn the_list_form_of_on_holds_no_filter_and_passes() {
    // Catches: a rule that reads only the mapping form of `on` and refuses the others.
    assert_eq!(
        problems_of_ci(&minimal("on: [pull_request, merge_group, push]\n", "")),
        Vec::<String>::new()
    );
    assert_eq!(
        problems_with(ON, "on: [pull_request, merge_group, push]\n"),
        Vec::<String>::new()
    );
}

#[test]
fn another_workflow_with_the_trigger_is_refused() {
    // Catches: a queue run that starts a workflow the queue does not wait for, such as one that
    // builds release files or holds a write scope.
    let mut files = workflows();
    let farm = files
        .iter_mut()
        .find(|(name, _)| name == "farm.yml")
        .expect("farm.yml");
    farm.1 = farm
        .1
        .replacen("  pull_request:\n", "  pull_request:\n  merge_group:\n", 1);
    assert_eq!(
        merge_queue_problems(&files),
        [
            "farm.yml: runs on merge_group, but none of its jobs is a required check of the merge queue (merge_queue::REQUIRED)"
        ]
    );
}

#[test]
fn a_missing_required_workflow_is_refused() {
    // Catches: ci.yml or beta.yml deleted or renamed, which leaves the ruleset's checks with no
    // workflow.
    let files: Vec<(String, String)> = workflows().into_iter().filter(|(n, _)| n != CI).collect();
    assert_eq!(
        merge_queue_problems(&files),
        [
            r#"ci.yml: missing, and its jobs ["lint", "test"] are the required checks of the merge queue"#
        ]
    );
    let files: Vec<(String, String)> = workflows().into_iter().filter(|(n, _)| n != BETA).collect();
    assert_eq!(
        merge_queue_problems(&files),
        [
            r#"beta.yml: missing, and its jobs ["beta-linux-arm64"] are the required checks of the merge queue"#
        ]
    );
}

#[test]
fn a_workflow_that_is_not_yaml_is_named() {
    // Catches: a file the rules cannot read passing because nothing was found in it.
    let problems = problems_of_ci("jobs: [");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].starts_with("ci.yml: line "), "{problems:?}");
}

#[test]
fn the_jobs_are_exactly_the_required_checks() {
    // Catches: a job added to ci.yml that the queue runs but does not wait for, and a required
    // job renamed or removed, whose check the queue would then wait for in vain.
    let extra = "  docs:\n    runs-on: ubuntu-latest\n";
    assert_eq!(
        problems_of_ci(&format!("{}{extra}", minimal(ON, ""))),
        [
            r#"ci.yml: jobs are ["docs", "lint", "test"], not the required checks of the merge queue ["lint", "test"]"#
        ]
    );
    assert_eq!(
        problems_with("\n  test:\n", "\n  tests:\n"),
        [
            r#"ci.yml: jobs are ["lint", "tests"], not the required checks of the merge queue ["lint", "test"]"#
        ]
    );
}

#[test]
fn a_job_that_can_be_skipped_or_renamed_is_refused() {
    // Catches: an `if:` (a skipped required check counts as passed), a matrix and a `name:` (both
    // rename the check), and a call of a reusable workflow, on a required job.
    let at = "  test:\n    runs-on: ubuntu-latest\n";
    for (add, what) in [
        (
            "    if: ${{ github.event_name != 'merge_group' }}\n",
            "has an `if:`, and a required check that is skipped counts as passed",
        ),
        (
            "    strategy:\n      matrix:\n        os: [a]\n",
            "has a `strategy`, whose matrix renames the check the queue waits for",
        ),
        (
            "    name: coverage\n",
            "has a `name:` other than its id, which renames the check the queue waits for",
        ),
    ] {
        assert_eq!(
            problems_with(at, &format!("{at}{add}")),
            job_problem("test", what),
            "{add}"
        );
    }
    assert_eq!(
        problems_with(at, &format!("{at}    name: test\n")),
        Vec::<String>::new(),
        "a name equal to the id"
    );
    let called = minimal(ON, "").replace(
        "  test:\n    runs-on: ubuntu-24.04\n",
        "  test:\n    runs-on: ubuntu-24.04\n    uses: ./.github/workflows/x.yml\n",
    );
    assert_eq!(
        problems_of_ci(&called),
        job_problem(
            "test",
            "calls a reusable workflow, whose checks are named after its jobs"
        )
    );
}

#[test]
fn a_required_job_runs_on_a_named_linux_x86_64_runner() {
    // Catches: a required check moved to macOS, Windows, an arm image, a self-hosted or larger
    // runner label, a list of labels, an expression, or no runner at all.
    let what = "must run on one named GitHub-hosted Linux x86_64 runner (ubuntu-*, not -arm)";
    for label in [
        "macos-15",
        "ubuntu-24.04-arm",
        "windows-latest",
        "[ubuntu-latest]",
        "${{ matrix.os }}",
    ] {
        assert_eq!(
            problems_with(
                "  lint:\n    runs-on: ubuntu-latest\n",
                &format!("  lint:\n    runs-on: {label}\n")
            ),
            job_problem("lint", what),
            "{label}"
        );
    }
    assert_eq!(
        problems_with("  lint:\n    runs-on: ubuntu-latest\n", "  lint:\n"),
        job_problem("lint", what)
    );
}

#[test]
fn a_required_job_with_a_write_scope_is_refused() {
    // Catches: a queue run that could publish, tag, deploy or sign.
    let at = "  lint:\n    runs-on: ubuntu-latest\n    permissions:\n      contents: read\n";
    for scopes in [
        "      contents: write\n",
        "      contents: read\n      id-token: write\n",
    ] {
        assert_eq!(
            problems_with(
                at,
                &format!("  lint:\n    runs-on: ubuntu-latest\n    permissions:\n{scopes}")
            ),
            job_problem(
                "lint",
                "holds a write scope, and nothing is published from a merge queue's run"
            ),
            "{scopes}"
        );
    }
    assert_eq!(
        problems_with(
            at,
            "  lint:\n    runs-on: ubuntu-latest\n    permissions: write-all\n"
        ),
        job_problem(
            "lint",
            "holds a write scope, and nothing is published from a merge queue's run"
        )
    );
}

#[test]
fn a_concurrency_that_cancels_or_shares_a_queue_run_is_refused() {
    // Catches: a queue run cancelled by a newer one (cancel-in-progress true for it), and a queue
    // run made to share a group, in which GitHub cancels a run that is still waiting.
    let group = format!("  group: ci-{}\n", GROUP_TAILS[0]);
    let cancel = format!("  cancel-in-progress: {}\n", CANCEL[1]);
    for value in ["true", "${{ github.event_name != 'push' }}"] {
        assert_eq!(
            problems_with(&cancel, &format!("  cancel-in-progress: {value}\n")),
            [format!(
                "ci.yml: concurrency cancel-in-progress Some({value:?}) must be one of {CANCEL:?}, which never cancel a merge queue run"
            )],
            "{value}"
        );
    }
    for value in ["ci", "ci-${{ github.ref }}", "ci${{ github.sha }}-x"] {
        assert_eq!(
            problems_with(&group, &format!("  group: {value}\n")),
            [format!(
                "ci.yml: concurrency group Some({value:?}) must end in one of {GROUP_TAILS:?}, a group of its own for each merge queue run"
            )],
            "{value}"
        );
    }
    // The scalar form, `concurrency: <group>`, names one group for every run.
    assert_eq!(
        problems_of_ci(&minimal(ON, "concurrency: ci\n")),
        [format!(
            "ci.yml: concurrency group None must end in one of {GROUP_TAILS:?}, a group of its own for each merge queue run"
        )]
    );
    assert_eq!(
        problems_with(&cancel, "  cancel-in-progress: [true]\n"),
        [format!(
            "ci.yml: concurrency cancel-in-progress None must be one of {CANCEL:?}, which never cancel a merge queue run"
        )]
    );
}

#[test]
fn a_concurrency_that_never_cancels_passes() {
    // Catches: rules that refuse the shapes that keep every queue run: no concurrency at all, a
    // group of its own per run or per commit, no cancel-in-progress (GitHub's default, false),
    // and false.
    assert_eq!(problems_of_ci(&minimal(ON, "")), Vec::<String>::new());
    for tail in GROUP_TAILS {
        let group = format!("concurrency:\n  group: x{tail}\n");
        assert_eq!(
            problems_of_ci(&minimal(ON, &group)),
            Vec::<String>::new(),
            "{tail}"
        );
    }
    let group = format!("concurrency:\n  group: x-{}\n", GROUP_TAILS[0]);
    assert_eq!(
        problems_of_ci(&minimal(
            ON,
            &format!("{group}  cancel-in-progress: false\n")
        )),
        Vec::<String>::new()
    );
}

#[test]
fn beta_yml_without_the_queue_trigger_or_with_a_filtered_pull_request_is_refused() {
    // Catches: merge_group dropped from beta.yml, after which every queued pull request waits for
    // the linux-arm64 beta check until the queue gives up; and a pull request that a filter (or no
    // trigger) keeps from reporting it, which could then never be queued.
    assert_eq!(
        beta_with("  merge_group:\n", ""),
        [
            "beta.yml: no merge_group trigger, so the merge queue waits for its required checks until it gives up"
        ]
    );
    let problem = [
        "beta.yml: pull_request must be a trigger with no filter: a pull request it skips never reports the required checks and cannot be queued",
    ];
    for to in ["  pull_request:\n    paths: [crates/**]\n", ""] {
        assert_eq!(beta_with("  pull_request:\n", to), problem, "{to:?}");
    }
}

#[test]
fn a_beta_test_that_a_queue_run_skips_or_a_pull_request_runs_is_refused() {
    // Catches: the required beta test with no `if:` (a pull request would run it on arm), or with
    // another one, which could skip it in a queue run, where a skipped required check counts as
    // passed.
    let job = "beta-linux-arm64";
    for (to, got) in [
        ("", "None".to_owned()),
        (
            "    if: ${{ github.event_name == 'push' }}\n",
            format!("{:?}", Some("${{ github.event_name == 'push' }}")),
        ),
        (
            "    if: ${{ github.event_name != 'merge_group' }}\n",
            format!("{:?}", Some("${{ github.event_name != 'merge_group' }}")),
        ),
    ] {
        assert_eq!(
            beta_job_with(job, BETA_IF, to),
            [format!(
                "beta.yml: job {job}: `if` is {got}, not ${{{{ github.event_name != 'pull_request' }}}}: a pull request skips it and a merge queue run runs it, and a required check that is skipped counts as passed"
            )],
            "{job}: {to:?}"
        );
    }
}

#[test]
fn a_beta_test_on_an_unnamed_runner_renamed_or_writing_is_refused() {
    // Catches: a beta test whose runner the lint cannot read (a list or an expression), one whose
    // `name:` or matrix renames the check the queue waits for, one that calls a reusable workflow,
    // and one that holds a write scope in a queue run; while its own arm runner passes.
    let (job, runner) = ("beta-linux-arm64", "ubuntu-24.04-arm");
    let at = format!("    runs-on: {runner}\n");
    for to in [
        format!("    runs-on: [{runner}]\n"),
        "    runs-on: ${{ matrix.os }}\n".to_owned(),
    ] {
        assert_eq!(
            beta_job_with(job, &at, &to),
            [format!(
                "beta.yml: job {job}: must run on one named runner, not a list or an expression"
            )],
            "{job}: {to:?}"
        );
    }
    for (add, what) in [
        (
            "    name: beta tests\n",
            "has a `name:` other than its id, which renames the check the queue waits for",
        ),
        (
            "    strategy:\n      matrix:\n        os: [a]\n",
            "has a `strategy`, whose matrix renames the check the queue waits for",
        ),
        (
            "    uses: ./.github/workflows/x.yml\n",
            "calls a reusable workflow, whose checks are named after its jobs",
        ),
    ] {
        assert_eq!(
            beta_job_with(job, &at, &format!("{at}{add}")),
            [format!("beta.yml: job {job}: {what}")],
            "{job}: {add:?}"
        );
    }
    assert_eq!(
        beta_job_with(
            job,
            "      contents: read\n",
            "      contents: read\n      pull-requests: write\n"
        ),
        [format!(
            "beta.yml: job {job}: holds a write scope, and nothing is published from a merge queue's run"
        )],
        "{job}"
    );
}

#[test]
fn a_job_beside_the_beta_tests_runs_only_under_its_condition() {
    // Catches: a job added to beta.yml that a queue run starts but the queue does not wait for,
    // and red given a condition that lets it run, and write its issue, in a queue run; while red
    // under its condition of main alone stands beside the required checks.
    assert_eq!(
        beta_with(
            "\njobs:\n",
            "\njobs:\n  docs:\n    if: ${{ github.event_name != 'pull_request' }}\n    runs-on: ubuntu-24.04\n"
        ),
        [
            r#"beta.yml: jobs are ["beta-linux-arm64", "docs"], not the required checks of the merge queue ["beta-linux-arm64"]"#
        ]
    );
    for to in ["    if: ${{ !cancelled() }}\n", ""] {
        let got = if to.is_empty() {
            "None".to_owned()
        } else {
            format!("{:?}", Some("${{ !cancelled() }}"))
        };
        assert_eq!(
            beta_job_with("red", &format!("    if: {BETA_RED_IF}\n"), to),
            [format!(
                "beta.yml: job red: `if` is {got}, not {BETA_RED_IF}, which keeps a job that is not a required check out of a merge queue run"
            )],
            "{to:?}"
        );
    }
    assert!(BETA_RED_IF.contains("github.ref == 'refs/heads/main'"));
}

#[test]
fn the_macos_beta_test_never_runs_in_a_queue_run() {
    // Catches: beta.yml's macOS tests given back a condition that a merge queue run meets (the
    // linux-arm64 tests' one, which also makes them a check the queue reports), or none, or one a
    // pull request meets; and a required beta test moved onto a macOS runner. No check of the
    // queue runs on macOS: the macOS tests run after the merge, on a push to main.
    let job = "beta-macos-arm64";
    let at = format!("    if: {PUSH_OR_BY_HAND}\n");
    for (to, got) in [
        (
            BETA_IF.to_owned(),
            format!("{:?}", Some("${{ github.event_name != 'pull_request' }}")),
        ),
        (String::new(), "None".to_owned()),
        (
            "    if: ${{ github.event_name != 'merge_group' }}\n".to_owned(),
            format!("{:?}", Some("${{ github.event_name != 'merge_group' }}")),
        ),
    ] {
        assert_eq!(
            beta_job_with(job, &at, &to),
            [format!(
                "beta.yml: job {job}: `if` is {got}, not {PUSH_OR_BY_HAND}, which keeps a job that is not a required check out of a merge queue run"
            )],
            "{to:?}"
        );
    }
    for runner in ["macos-15", "macos-latest", "macOS-14"] {
        assert_eq!(
            beta_job_with(
                "beta-linux-arm64",
                "    runs-on: ubuntu-24.04-arm\n",
                &format!("    runs-on: {runner}\n")
            ),
            [
                "beta.yml: job beta-linux-arm64: runs on macOS, and no check of the merge queue runs there: the macOS tests run after the merge, on a push to main"
            ],
            "{runner}"
        );
    }
}
