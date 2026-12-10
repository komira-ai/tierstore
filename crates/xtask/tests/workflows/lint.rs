//! The rules every workflow of this repository is held to.
//!
//! [`lint`] reads one workflow file and returns one line per problem, none when it is clean.
//! A workflow is refused when:
//! - it lacks a top-level `permissions: {}`, so that jobs start with no token rights;
//! - its `on` names `pull_request_target` (it runs with the base repository's token and
//!   secrets on code from a fork), or any key or value names `self-hosted`;
//! - a step's (or a job's) `uses:` is not an action pinned to a full 40-character commit SHA
//!   followed on the same line by a version comment (`# v1.2.3`), or names a local path. In
//!   [`farm_lane::FILE`] and mac-check.yml alone, farm-connect and buck2-farm are pinned by commit
//!   with no version comment: komira tags no release of them; in `artifacts.yml` alone, the job
//!   [`macos_farm::CALLER`] calls [`macos_farm::CALL`], the workflow of the same commit, by its
//!   path, and in `release.yml` alone the jobs of [`super::mac_check::CALLERS`] call mac-check.yml ([`macos_farm::local_call_allowed`]);
//! - a job's `permissions` is not a mapping, or grants `write` for a scope that is not in
//!   [`WRITE_ALLOWED`] (or [`macos_farm::WRITE_ALLOWED`]) for that workflow file and job, or
//!   grants it under another `if:` than
//!   the one the table gives. So `id-token` and `attestations` (the scopes that sign) are
//!   written by the one `attest` job of `artifacts.yml`, on a push to `main` alone, `id-token`
//!   also by the site's deploy job, by the `set-desired` job of `hostkeeper-desired.yml`
//!   (the token the hostkeeper coordinator admits, and the tailnet's federated identity
//!   exchanges for a node), and by the release's `farm` job (the same token
//!   for the farm), and by the release's `testing-upload` and `promote-latest` jobs (the
//!   token the release-files role admits) and its twelve apt jobs that read and write the
//!   repository (the token the apt role admits), six for the suite `testing` and six for `stable`, and the same twelve for the rpm tree, and by the release's `deploy` and `deploy-mac`
//!   jobs (the token the hostkeeper coordinator admits, as for `set-desired`), by the `build`
//!   job of the farm lane's `farm.yml`, the one job a pull request starts that holds a write scope
//!   (the token the farm's network trusts, for farm-connect's join), and for the same join by
//!   artifacts.yml's [`macos_farm::CALLER`] and the job it calls ([`macos_farm::FILE`]), and by
//!   release.yml's [`super::mac_check::CALLERS`] and the job they call ([`super::mac_check::WRITE_ALLOWED`]); a token
//!   issued in a called workflow names that file, so it cannot sign as artifacts.yml; `contents: write`
//!   by the release's `publish` job alone; `issues` by `advisories.yml` and by the `red` job of
//!   `release.yml` and of `beta.yml` (the issue `RELEASE-RED: tierstore <stage>`).
//!
//! - it is [`farm_lane::FILE`] and breaks a rule of its own ([`farm_lane::problems`]: its triggers,
//!   job, rights, farm-connect's inputs, the buck2-farm build after it); or a step runs buck2's build
//!   itself, or a workflow that reaches the farm has a step with no bound under its job's ([`super::farm_steps`]).
//!
//! Keys are matched exactly. What this does not evaluate it refuses: a YAML tag, a second
//! document, an alias to an unfinished node, a document that does not parse.

use super::desired::SET_IF as DESIRED_SET_IF;
use super::farm_lane;
use super::macos_farm;
use super::yaml::{self, Node, Value};

/// A write permission a job may hold: the workflow file, the job, the scope, and the `if:` of
/// the job, exactly.
pub struct Allowed {
    pub file: &'static str,
    pub job: &'static str,
    pub scope: &'static str,
    pub condition: &'static str,
}

/// A push to `main` and nothing else (attest adds that `sums` passed: `macos_farm::ATTEST_IF`).
pub const SIGN_IF: &str = "${{ github.event_name == 'push' && github.ref == 'refs/heads/main' }}";

/// The site's deploy runs for a push to `main` or a manual run of `main`, once the repository
/// variable that turns publishing on is set.
pub const SITE_IF: &str = "${{ (github.event_name == 'push' || github.event_name == 'workflow_dispatch') && github.ref == 'refs/heads/main' && vars.TIERSTORE_SITE_PUBLISH == 'true' }}";

/// A manual run of `main`.
pub const MAIN_ONLY: &str = "${{ github.ref == 'refs/heads/main' }}";

pub const WRITE_ALLOWED: &[Allowed] = &[
    Allowed {
        file: "artifacts.yml",
        job: "attest",
        scope: "id-token",
        condition: macos_farm::ATTEST_IF,
    },
    Allowed {
        file: "artifacts.yml",
        job: "attest",
        scope: "attestations",
        condition: macos_farm::ATTEST_IF,
    },
    Allowed {
        file: "tierstore-site-publish.yml",
        job: "deploy",
        scope: "id-token",
        condition: SITE_IF,
    },
    Allowed {
        file: "hostkeeper-desired.yml",
        job: "set-desired",
        scope: "id-token",
        condition: DESIRED_SET_IF,
    },
    Allowed {
        file: "hostkeeper-desired.yml",
        job: "set-desired-mac",
        scope: "id-token",
        condition: DESIRED_SET_IF,
    },
    Allowed {
        file: "release.yml",
        job: "publish",
        scope: "contents",
        condition: RELEASE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "farm",
        scope: "id-token",
        condition: super::farm::FARM_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-upload",
        scope: "id-token",
        condition: RELEASE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-pkg-upload",
        scope: "id-token",
        condition: RELEASE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "promote-pkg",
        scope: "id-token",
        condition: super::apt::PROMOTE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "promote-latest",
        scope: "id-token",
        condition: super::apt::PROMOTE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-apt-read",
        scope: "id-token",
        condition: RELEASE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-apt-write",
        scope: "id-token",
        condition: RELEASE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-apt-read-2",
        scope: "id-token",
        condition: super::apt::RETRY_2_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-apt-write-2",
        scope: "id-token",
        condition: super::apt::TESTING_WRITE_2_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-apt-read-3",
        scope: "id-token",
        condition: super::apt::RETRY_3_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-apt-write-3",
        scope: "id-token",
        condition: super::apt::TESTING_WRITE_3_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-apt-read",
        scope: "id-token",
        condition: super::apt::PROMOTE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-apt-write",
        scope: "id-token",
        condition: super::apt::PROMOTE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-apt-read-2",
        scope: "id-token",
        condition: super::apt::STABLE_RETRY_2_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-apt-write-2",
        scope: "id-token",
        condition: super::apt::STABLE_WRITE_2_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-apt-read-3",
        scope: "id-token",
        condition: super::apt::STABLE_RETRY_3_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-apt-write-3",
        scope: "id-token",
        condition: super::apt::STABLE_WRITE_3_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-rpm-read",
        scope: "id-token",
        condition: RELEASE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-rpm-write",
        scope: "id-token",
        condition: RELEASE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-rpm-read-2",
        scope: "id-token",
        condition: super::rpm::RETRY_2_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-rpm-write-2",
        scope: "id-token",
        condition: super::rpm::TESTING_WRITE_2_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-rpm-read-3",
        scope: "id-token",
        condition: super::rpm::RETRY_3_IF,
    },
    Allowed {
        file: "release.yml",
        job: "testing-rpm-write-3",
        scope: "id-token",
        condition: super::rpm::TESTING_WRITE_3_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-rpm-read",
        scope: "id-token",
        condition: super::apt::PROMOTE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-rpm-write",
        scope: "id-token",
        condition: super::apt::PROMOTE_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-rpm-read-2",
        scope: "id-token",
        condition: super::rpm::STABLE_RETRY_2_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-rpm-write-2",
        scope: "id-token",
        condition: super::rpm::STABLE_WRITE_2_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-rpm-read-3",
        scope: "id-token",
        condition: super::rpm::STABLE_RETRY_3_IF,
    },
    Allowed {
        file: "release.yml",
        job: "stable-rpm-write-3",
        scope: "id-token",
        condition: super::rpm::STABLE_WRITE_3_IF,
    },
    Allowed {
        file: "advisories.yml",
        job: "advisories",
        scope: "issues",
        condition: MAIN_ONLY,
    },
    Allowed {
        file: farm_lane::FILE,
        job: farm_lane::JOB,
        scope: "id-token",
        condition: farm_lane::JOB_IF,
    },
    Allowed {
        file: "release.yml",
        job: "deploy",
        scope: "id-token",
        condition: super::desired::DEPLOY_IF,
    },
    Allowed {
        file: "release.yml",
        job: "deploy-mac",
        scope: "id-token",
        condition: super::desired::DEPLOY_MAC_IF,
    },
    Allowed {
        file: "release.yml",
        job: "red",
        scope: "issues",
        condition: super::red::RELEASE_RED_IF,
    },
    Allowed {
        file: "beta.yml",
        job: "red",
        scope: "issues",
        condition: super::red::BETA_RED_IF,
    },
];

pub fn entry<'a>(map: &'a Node, key: &str) -> Option<&'a Node> {
    match &map.value {
        Value::Map(entries) => entries
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v),
        _ => None,
    }
}

pub fn entries(map: &Node) -> &[(Node, Node)] {
    match &map.value {
        Value::Map(entries) => entries,
        _ => &[],
    }
}

/// The names of the triggers `on` lists, in any of the three shapes GitHub reads.
fn triggers(on: &Node) -> Vec<String> {
    match &on.value {
        Value::Scalar { .. } => on.as_str().map(str::to_owned).into_iter().collect(),
        Value::Seq(items) => items
            .iter()
            .filter_map(|i| i.as_str().map(str::to_owned))
            .collect(),
        Value::Map(entries) => entries
            .iter()
            .filter_map(|(k, _)| k.as_str().map(str::to_owned))
            .collect(),
    }
}

/// Every scalar of the tree, keys and values.
pub fn scalars<'a>(node: &'a Node, out: &mut Vec<&'a str>) {
    match &node.value {
        Value::Scalar { .. } => out.extend(node.as_str()),
        Value::Seq(items) => items.iter().for_each(|i| scalars(i, out)),
        Value::Map(entries) => {
            for (k, v) in entries {
                scalars(k, out);
                scalars(v, out);
            }
        }
    }
}

/// Every `uses:` value of the tree with its line.
fn uses<'a>(node: &'a Node, out: &mut Vec<(usize, &'a str)>) {
    match &node.value {
        Value::Scalar { .. } => {}
        Value::Seq(items) => items.iter().for_each(|i| uses(i, out)),
        Value::Map(entries) => {
            for (k, v) in entries {
                match (k.as_str(), v.as_str()) {
                    (Some("uses"), Some(value)) => out.push((v.line(), value)),
                    _ => uses(v, out),
                }
            }
        }
    }
}

/// What is wrong with the `uses:` value `value` on `line` of `text`, the workflow `file`, if
/// anything.
fn pin_problem(file: &str, text: &str, line: usize, value: &str) -> Option<String> {
    if macos_farm::local_call_allowed(file, value) {
        return None;
    }
    let Some((action, rest)) = value.split_once('@') else {
        return Some(format!(
            "line {line}: `uses: {value}` is not pinned (owner/repo@<40 hex digits>)"
        ));
    };
    if action.starts_with("./") || action.starts_with('.') {
        return Some(format!("line {line}: `uses: {value}` names a local path"));
    }
    let hex = rest.len() == 40 && rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !hex {
        return Some(format!(
            "line {line}: `uses: {value}` is not pinned to a 40-digit lowercase commit SHA"
        ));
    }
    let source = text.lines().nth(line - 1).unwrap_or_default();
    let comment = source.split_once(&format!("{value} # ")).map(|(_, c)| c);
    let versioned = comment.is_some_and(|c| {
        c.strip_prefix('v')
            .is_some_and(|v| v.starts_with(|ch: char| ch.is_ascii_digit()))
    });
    if versioned || farm_lane::unversioned_pin_allowed(file, value) {
        None
    } else {
        Some(format!(
            "line {line}: `uses: {value}` has no version comment (`# v1.2.3`) on its line"
        ))
    }
}

/// One line per problem in the workflow `text` of the file named `file` (`artifacts.yml`).
pub fn lint(file: &str, text: &str) -> Vec<String> {
    let doc = match yaml::load(text) {
        Ok(doc) => doc,
        Err(e) => return vec![e],
    };
    let mut problems = Vec::new();
    if !matches!(doc.value, Value::Map(_)) {
        return vec!["the document is not a mapping".to_owned()];
    }
    match entry(&doc, "permissions") {
        Some(p) if p.is_empty_map() => {}
        _ => problems.push("no top-level `permissions: {}`".to_owned()),
    }
    if let Some(on) = entry(&doc, "on")
        && triggers(on).iter().any(|t| t == "pull_request_target")
    {
        problems.push("`on` names pull_request_target".to_owned());
    }
    let mut all = Vec::new();
    scalars(&doc, &mut all);
    for word in ["self-hosted", "pull_request_target"] {
        if all.iter().any(|s| s.contains(word)) {
            problems.push(format!("the document names {word}"));
        }
    }
    let mut pinned = Vec::new();
    uses(&doc, &mut pinned);
    problems.extend(super::allowed_actions::action_problems(&pinned));
    for (line, value) in pinned {
        problems.extend(pin_problem(file, text, line, value));
    }
    let jobs = entry(&doc, "jobs").map_or(&[][..], entries);
    for (name, job) in jobs {
        let name = name.as_str().unwrap_or_default();
        problems.extend(permission_problems(file, name, job));
    }
    problems.extend(farm_lane::problems(file, &doc));
    problems.extend(super::farm_steps::problems(&doc));
    problems
}

fn permission_problems(file: &str, name: &str, job: &Node) -> Vec<String> {
    let Some(permissions) = entry(job, "permissions") else {
        return Vec::new();
    };
    if !matches!(permissions.value, Value::Map(_)) {
        return vec![format!(
            "job {name}: `permissions` is not a mapping of scopes"
        )];
    }
    let condition = entry(job, "if").and_then(Node::as_str);
    let mut problems = Vec::new();
    for (scope, level) in entries(permissions) {
        let (scope, level) = (scope.as_str().unwrap_or_default(), level.as_str());
        if level == Some("read") || level == Some("none") {
            continue;
        }
        let allowed = WRITE_ALLOWED
            .iter()
            .chain(macos_farm::WRITE_ALLOWED)
            .chain(super::mac_check::WRITE_ALLOWED)
            .find(|a| a.file == file && a.job == name && a.scope == scope);
        match (level, allowed) {
            (Some("write"), Some(a)) if condition == Some(a.condition) => {}
            (Some("write"), Some(a)) => problems.push(format!(
                "job {name}: `{scope}: write` needs the exact `if: {}`",
                a.condition
            )),
            _ => problems.push(format!(
                "job {name}: `{scope}: {}` is not allowed in {file}",
                level.unwrap_or("(none)")
            )),
        }
    }
    problems
}

/// The condition of the jobs after the plan: the plan said to release, on a run of `main`.
pub const RELEASE_IF: &str =
    "${{ needs.plan.outputs.release == 'true' && github.ref == 'refs/heads/main' }}";

/// The condition of the jobs that run after jobs that may be skipped (an attempt that was not
/// needed, a check with nothing to check): not cancelled, no predecessor failed, and the plan
/// said to release, on a run of `main`. A failed predecessor still stops the job; a skipped one does
/// not.
pub const AFTER_IF: &str = "${{ !cancelled() && !failure() && needs.plan.outputs.release == 'true' && github.ref == 'refs/heads/main' }}";

/// What the `if:` of the plan job must say of the run that started it: it is a completed
/// run that succeeded, for a push to `main` of this repository.
const PLAN_GUARDS: [&str; 4] = [
    "github.event.workflow_run.conclusion == 'success'",
    "github.event.workflow_run.event == 'push'",
    "github.event.workflow_run.head_branch == 'main'",
    "github.event.workflow_run.head_repository.full_name == github.repository",
];

/// The `if:` of the plan job, whole: a manual run of `main`, or a finished run that succeeded
/// for a push to `main` of this repository.
const PLAN_IF: &str = "${{ github.ref == 'refs/heads/main' && (github.event_name == 'workflow_dispatch' || (github.event_name == 'workflow_run' && github.event.workflow_run.conclusion == 'success' && github.event.workflow_run.event == 'push' && github.event.workflow_run.head_branch == 'main' && github.event.workflow_run.head_repository.full_name == github.repository)) }}";

/// The checkout of the plan job: the commit whose workflows the run follows (the tip of `main`
/// it walks from, or `main` for a manual run), whose xtask knows what they ask of it.
const PLAN_REF: &str = "${{ github.sha }}";

/// The commit the plan is given: the tip of `main` (for a `workflow_run`, the newest commit of
/// the default branch), not the commit the completed run built, which may be one a release has
/// since passed by.
const PLAN_COMMIT: &str = "${{ github.sha }}";

/// The `cargo xtask` verbs release.yml may run; the others build or fetch.
const XTASK_VERBS: [&str; 5] = ["--help", "channels", "release", "sums", "verify-assets"];

pub fn names(node: Option<&Node>) -> Vec<String> {
    let mut found = node.map(triggers).unwrap_or_default();
    found.sort();
    found
}

/// One line per way the text of `release.yml` is not the automatic release chain: started by
/// the completion of `ci`, `artifacts` and `beta` on `main` and by hand and by nothing else, one
/// run at a time and none cancelled, a read-only `plan` job that answers whether and as which tag,
/// `verify` and `publish` after it (the write scope in `publish` alone), the deploy as soon as
/// the suite `testing` lists the release (`desired::deploy_problems`), a last job `red` that
/// reports the run (`red::release_red_problems`), and no step that builds or signs.
pub fn release_problems(text: &str) -> Vec<String> {
    let doc = match yaml::load(text) {
        Ok(doc) => doc,
        Err(e) => return vec![e],
    };
    let mut problems = Vec::new();
    let on = entry(&doc, "on");
    let found = names(on);
    if found != ["workflow_dispatch", "workflow_run"] {
        problems.push(format!(
            "triggers are {found:?}, not workflow_dispatch and workflow_run"
        ));
    }
    let run = on.and_then(|o| entry(o, "workflow_run"));
    for (key, want) in [
        ("workflows", vec!["artifacts", "beta", "ci"]),
        ("types", vec!["completed"]),
        ("branches", vec!["main"]),
    ] {
        let got = names(run.and_then(|r| entry(r, key)));
        if got != want {
            problems.push(format!("workflow_run.{key} is {got:?}, not {want:?}"));
        }
    }
    problems.extend(concurrency_problems("release.yml", text));
    let jobs = entry(&doc, "jobs").map_or(&[][..], entries);
    let job = |name: &str| {
        jobs.iter()
            .find(|(k, _)| k.as_str() == Some(name))
            .map(|(_, v)| v)
    };
    let mut listed: Vec<&str> = jobs.iter().filter_map(|(k, _)| k.as_str()).collect();
    listed.sort_unstable();
    let mut expected = vec![
        "check-apt",
        "check-brew",
        "check-install-sh",
        "check-rpm",
        "deploy",
        "deploy-check",
        "deploy-mac",
        "farm",
        "farm-check",
        "formula",
        "plan",
        "promote-check",
        "promote-latest",
        "promote-pkg",
        "publish",
        "red",
        "soak",
        "tap",
        "testing-pkg-upload",
        "testing-upload",
        "verify",
    ];
    expected.extend(super::mac_check::CALLERS.iter().map(|(caller, _)| *caller));
    expected.extend(super::apt::JOBS.iter().map(|j| j.name));
    expected.extend(super::rpm::JOBS.iter().map(|j| j.name));
    expected.sort_unstable();
    if listed != expected {
        problems.push(format!(
            "jobs are {listed:?}, not plan, verify, publish, the deploy (deploy-check, deploy, deploy-mac), formula, testing-upload, testing-pkg-upload, the install checks, the lab (farm-check, farm, soak), promote-check, promote-latest, promote-pkg, tap, the apt and rpm jobs and red {expected:?}"
        ));
    }
    for (name, job) in jobs {
        let name = name.as_str().unwrap_or_default();
        let permissions = entry(job, "permissions").map_or(&[][..], entries);
        for (scope, level) in permissions {
            let level = level.as_str().unwrap_or_default();
            let writes = level != "read" && level != "none";
            let scope = scope.as_str().unwrap_or_default();
            // `testing-upload` and `promote-latest` hold `id-token: write` for the release-files role, the apt
            // jobs for the apt role, `farm`, `deploy` and `deploy-mac` for the hostkeeper coordinator,
            // the callers of mac-check.yml for the farm's network, none anything that writes to the repository; `red`
            // `issues: write` alone. The channels, apt, farm, desired, mac_check and red checks pin them.
            let oidc = (name == "testing-upload"
                || name == "promote-latest"
                || ["farm", "deploy", "deploy-mac"].contains(&name)
                || super::mac_check::is_caller(name)
                || super::apt::is_role_job(name))
                && scope == "id-token"
                && level == "write";
            let report = name == "red" && scope == "issues" && level == "write";
            if writes && name != "publish" && !oidc && !report {
                problems.push(format!(
                    "{name}: permissions grant `{scope}: {level}`; only publish writes"
                ));
            }
        }
    }
    let plan = job("plan");
    let plan_if = plan
        .and_then(|j| entry(j, "if"))
        .and_then(Node::as_str)
        .unwrap_or_default();
    for guard in PLAN_GUARDS {
        if !plan_if.contains(guard) {
            problems.push(format!("plan: `if` lacks {guard}"));
        }
    }
    if !plan_if.contains("github.event_name == 'workflow_dispatch'") {
        problems.push("plan: `if` lacks github.event_name == 'workflow_dispatch'".to_owned());
    }
    // Pinned whole: every part above can be present while an `&&` has become an `||`.
    if plan_if != PLAN_IF {
        problems.push(format!("plan: `if` is not {PLAN_IF}"));
    }
    let steps: &[Node] = match plan.and_then(|j| entry(j, "steps")).map(|s| &s.value) {
        Some(Value::Seq(items)) => items,
        _ => &[],
    };
    let checkout = steps.iter().find(|s| {
        entry(s, "uses")
            .and_then(Node::as_str)
            .is_some_and(|u| u.starts_with("actions/checkout@"))
    });
    let reference = checkout
        .and_then(|s| entry(s, "with"))
        .and_then(|w| entry(w, "ref"))
        .and_then(Node::as_str);
    if reference != Some(PLAN_REF) {
        problems.push(format!("plan: checkout ref is not {PLAN_REF}"));
    }
    let auto = steps
        .iter()
        .find(|s| entry(s, "id").and_then(Node::as_str) == Some("auto"));
    let auto_env = |key: &str| {
        auto.and_then(|s| entry(s, "env"))
            .and_then(|e| entry(e, key))
            .and_then(Node::as_str)
    };
    if auto_env("COMMIT") != Some(PLAN_COMMIT) {
        problems.push(format!("plan: env COMMIT is not {PLAN_COMMIT}"));
    }
    if auto_env("FREEZE") != Some("${{ vars.RELEASE_FREEZE }}") {
        problems.push("plan: env FREEZE is not ${{ vars.RELEASE_FREEZE }}".to_owned());
    }
    let auto_run = auto
        .and_then(|s| entry(s, "run"))
        .and_then(Node::as_str)
        .unwrap_or_default();
    for argument in ["--freeze \"$FREEZE\"", "--commit \"$COMMIT\""] {
        if !auto_run.contains(argument) {
            problems.push(format!("plan: {argument} is not passed to release plan"));
        }
    }
    let mut held: Vec<String> = plan
        .and_then(|j| entry(j, "permissions"))
        .map_or(&[][..], entries)
        .iter()
        .map(|(k, v)| {
            format!(
                "{}: {}",
                k.as_str().unwrap_or_default(),
                v.as_str().unwrap_or_default()
            )
        })
        .collect();
    held.sort();
    if held != ["actions: read", "contents: read"] {
        problems.push(format!(
            "plan: permissions are {held:?}, not contents: read and actions: read"
        ));
    }
    for (name, needs) in [
        ("verify", vec!["plan"]),
        ("publish", vec!["plan", "verify"]),
    ] {
        let got = names(job(name).and_then(|j| entry(j, "needs")));
        if got != needs {
            problems.push(format!("{name}: needs are {got:?}, not {needs:?}"));
        }
        let condition = job(name)
            .and_then(|j| entry(j, "if"))
            .and_then(Node::as_str);
        if condition != Some(RELEASE_IF) {
            problems.push(format!("{name}: `if` is not {RELEASE_IF}"));
        }
    }
    // The binary of the files about to be published says the tag and the commit, checked in
    // verify, before the publish job (which needs verify) can run.
    let verify = job("verify");
    let env_tag = verify
        .and_then(|j| entry(j, "env"))
        .and_then(|e| entry(e, "TAG"))
        .and_then(Node::as_str);
    if env_tag != Some("${{ needs.plan.outputs.tag }}") {
        problems.push("verify: env TAG is not ${{ needs.plan.outputs.tag }}".to_owned());
    }
    let check = runs(verify)
        .into_iter()
        .find(|r| r.contains("release check-binary"));
    match check {
        None => problems.push("verify: no step runs `cargo xtask release check-binary`".to_owned()),
        Some(run) if !(run.contains("--tag \"$TAG\"") && run.contains("--commit \"$COMMIT\"")) => {
            problems.push(
                "verify: the check-binary step must pass --tag \"$TAG\" and --commit \"$COMMIT\""
                    .to_owned(),
            );
        }
        Some(_) => {}
    }
    if !text.contains("vars.RELEASE_FREEZE") {
        problems.push("plan does not read vars.RELEASE_FREEZE".to_owned());
    }
    problems.extend(build_problems(text));
    problems.extend(super::farm::farm_problems(&doc, text));
    problems.extend(super::channels::channel_problems(&doc));
    problems.extend(super::apt::apt_problems(&doc));
    problems.extend(super::rpm::rpm_problems(&doc));
    problems.extend(super::checks::check_problems(&doc));
    problems.extend(super::checkout::checkout_problems(&doc));
    problems.extend(super::graph::graph_problems(&doc));
    problems.extend(super::desired::deploy_problems(&doc, text));
    problems.extend(super::red::release_red_problems(&doc));
    problems
}

/// A line of `text` that builds, fetches or signs: a `cargo` that is not `cargo xtask <verb>`
/// of [`XTASK_VERBS`], or the attest actions.
///
/// The rule is about the release FILES: nothing in release.yml builds or signs what is
/// published. Each job compiles xtask (`cargo xtask --help`), which produces no release file;
/// do not tighten this rule to forbid it.
fn build_problems(text: &str) -> Vec<String> {
    let mut problems = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim_start().starts_with('#') {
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

/// One line per way the text of `artifacts.yml` does not build under the version the release
/// will tag.
pub fn artifacts_problems(text: &str) -> Vec<String> {
    let doc = match yaml::load(text) {
        Ok(doc) => doc,
        Err(e) => return vec![e],
    };
    let jobs = entry(&doc, "jobs").map_or(&[][..], entries);
    let job = |name: &str| {
        jobs.iter()
            .find(|(k, _)| k.as_str() == Some(name))
            .map(|(_, v)| v)
    };
    let mut problems = Vec::new();
    let concurrency = entry(&doc, "concurrency");
    let group = concurrency
        .and_then(|c| entry(c, "group"))
        .and_then(Node::as_str);
    if group != Some(ARTIFACTS_GROUP) {
        problems.push(format!(
            "artifacts.yml: concurrency group is {group:?}, not {ARTIFACTS_GROUP}"
        ));
    }
    let cancel = concurrency
        .and_then(|c| entry(c, "cancel-in-progress"))
        .and_then(Node::as_str);
    if cancel != Some(ARTIFACTS_CANCEL) {
        problems.push(format!(
            "artifacts.yml: concurrency cancel-in-progress is {cancel:?}, not {ARTIFACTS_CANCEL}"
        ));
    }
    let version = job("version");
    let version_runs = runs(version);
    if !version_runs.iter().any(|r| r.contains("release version")) {
        problems.push("version job: no step runs `cargo xtask release version`".to_owned());
    }
    if !version_runs
        .iter()
        .any(|r| r.contains("--version-file VERSION"))
    {
        problems.push("version job: release version lacks --version-file VERSION".to_owned());
    }
    // The version is recorded on the run under the name the release plan reads.
    let record = format!(
        "{}${{{{ steps.version.outputs.version }}}}",
        xtask::release::VERSION_ARTIFACT
    );
    let steps: &[Node] = match version.and_then(|j| entry(j, "steps")).map(|s| &s.value) {
        Some(Value::Seq(items)) => items,
        _ => &[],
    };
    let recorded = steps.iter().any(|s| {
        let uses = entry(s, "uses").and_then(Node::as_str).unwrap_or_default();
        let with = |key: &str| {
            entry(s, "with")
                .and_then(|w| entry(w, key))
                .and_then(Node::as_str)
        };
        uses.starts_with("actions/upload-artifact@")
            && with("name") == Some(record.as_str())
            && with("path") == Some("${{ runner.temp }}/version")
            && with("if-no-files-found") == Some("error")
    });
    if !recorded {
        problems.push(format!(
            "version job: no upload-artifact step named {record} of ${{{{ runner.temp }}}}/version with if-no-files-found: error"
        ));
    }
    if !version_runs
        .iter()
        .any(|r| r.contains("release version") && r.contains("--record \"$RUNNER_TEMP/version\""))
    {
        problems.push(
            "version job: release version lacks --record \"$RUNNER_TEMP/version\"".to_owned(),
        );
    }
    let output = version
        .and_then(|j| entry(j, "outputs"))
        .and_then(|o| entry(o, "version"))
        .and_then(Node::as_str);
    if output != Some("${{ steps.version.outputs.version }}") {
        problems.push("version job: output version is not the version step's".to_owned());
    }
    for platform in xtask::package::Platform::ALL {
        let name = platform.name();
        let build = job(name);
        let needs = names(build.and_then(|j| entry(j, "needs")));
        if needs != ["version"] {
            problems.push(format!("{name}: needs are {needs:?}, not [\"version\"]"));
        }
        let given = build
            .and_then(|j| entry(j, "env"))
            .and_then(|e| entry(e, "RELEASE_VERSION"))
            .and_then(Node::as_str);
        if given != Some("${{ needs.version.outputs.version }}") {
            problems.push(format!(
                "{name}: env RELEASE_VERSION is not ${{{{ needs.version.outputs.version }}}}"
            ));
        }
        let checked = runs(build)
            .into_iter()
            .any(|r| r.contains("build-commit") && r.contains("--version \"$RELEASE_VERSION\""));
        if !checked {
            problems.push(format!(
                "{name}: the build-commit step does not check --version \"$RELEASE_VERSION\""
            ));
        }
    }
    problems
}

/// The `run:` text of each step of `job`.
pub fn runs(job: Option<&Node>) -> Vec<&str> {
    let steps = job.and_then(|j| entry(j, "steps"));
    match steps.map(|s| &s.value) {
        Some(Value::Seq(items)) => items
            .iter()
            .filter_map(|s| entry(s, "run").and_then(Node::as_str))
            .collect(),
        _ => Vec::new(),
    }
}

/// Workflows that look like the release path to [`discovery_problems`] (or are named for it)
/// and are outside the release group on purpose: the file and the reason. A reason is required.
pub const RELEASE_EXEMPT: &[(&str, &str)] = &[(
    "artifacts.yml",
    "builds and attests one commit and never tags, publishes or deploys; its own per-commit group",
)];

/// The group every release-path workflow is in: a run that succeeded for a push to this
/// repository joins `release-main`; any other takes a group of its own, so it cannot replace
/// the release that is waiting. A pull request from a fork's branch named main also matches
/// `branches: [main]` of `workflow_run`, and would take the one pending slot.
pub const RELEASE_GROUP: &str = "release-${{ (github.event.workflow_run.conclusion == 'success' && github.event.workflow_run.event == 'push' && github.event.workflow_run.head_repository.full_name == github.repository) && 'main' || github.run_id }}";

/// The group of artifacts.yml: one per commit (a pull request: per ref), outside the release
/// group because it only builds and attests.
pub const ARTIFACTS_GROUP: &str =
    "artifacts-${{ github.event_name == 'pull_request' && github.ref || github.sha }}";

/// A push run of artifacts.yml is never cancelled; a pull request's newer run replaces its older.
pub const ARTIFACTS_CANCEL: &str = "${{ github.event_name == 'pull_request' }}";

/// One line per release-path workflow of `files` (name, text) that is neither in the release
/// group without cancelling nor on `exempt` with a reason, and per exempt entry that has no
/// reason or names no file. A workflow is on the release path when it can tag, publish or
/// deploy: `contents: write`, `gh release`, a `git tag` or a tag push.
/// `id-token: write` with attest actions alone is not.
pub fn discovery_problems(files: &[(String, String)], exempt: &[(&str, &str)]) -> Vec<String> {
    let mut problems = Vec::new();
    for (file, reason) in exempt {
        if reason.trim().is_empty() {
            problems.push(format!(
                "{file}: exempt from the release group without a reason"
            ));
        }
        if !files.iter().any(|(name, _)| name == file) {
            problems.push(format!("{file}: exempt, but there is no such workflow"));
        }
    }
    for (file, text) in files {
        if !on_release_path(text) || exempt.iter().any(|(name, _)| name == file) {
            continue;
        }
        let found = concurrency_problems(file, text);
        if !found.is_empty() {
            problems.push(format!(
                "{file}: tags, publishes or deploys, so it must be in the release group (or exempt, with a reason):"
            ));
            problems.extend(found);
        }
    }
    problems
}

/// What marks a step or permission as tagging, publishing or deploying.
const RELEASE_MARKS: [&str; 4] = ["contents: write", "gh release", "git tag", "refs/tags"];

/// Whether the workflow `text` can tag, publish or deploy: a line that is not a comment holds
/// one of [`RELEASE_MARKS`]. Signing alone (`id-token`, the attest actions) is not.
fn on_release_path(text: &str) -> bool {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .any(|l| RELEASE_MARKS.iter().any(|m| l.contains(m)))
}

/// One line per way the workflow `file` is not in the shared release group without cancelling.
pub fn concurrency_problems(file: &str, text: &str) -> Vec<String> {
    let doc = match yaml::load(text) {
        Ok(doc) => doc,
        Err(e) => return vec![format!("{file}: {e}")],
    };
    let Some(concurrency) = entry(&doc, "concurrency") else {
        return vec![format!(
            "{file}: no top-level `concurrency` (group: {RELEASE_GROUP})"
        )];
    };
    let mut problems = Vec::new();
    let group = entry(concurrency, "group").and_then(Node::as_str);
    if group != Some(RELEASE_GROUP) {
        problems.push(format!(
            "{file}: concurrency group is {group:?}, not {RELEASE_GROUP}"
        ));
    }
    let cancel = entry(concurrency, "cancel-in-progress").and_then(Node::as_str);
    if cancel != Some("false") {
        problems.push(format!(
            "{file}: concurrency cancel-in-progress is {cancel:?}, not false"
        ));
    }
    problems
}
