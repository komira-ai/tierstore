//! The black-box tests of a release on the farm: the workflow [`FILE`] that runs one of them, the
//! release's macOS build on a farm Mac (`--check mac`, which `deploy-mac` of release.yml waits
//! for), the examples on a clean install on Linux and on a farm Mac (`--check examples`, which
//! `promote-check` waits for) or the black-box suite of the release's .deb on the farm's Linux
//! workers (`--check linux`, which `deploy` waits for); release.yml's jobs [`CALLERS`] that call
//! it, one for each; and the
//! release file the tests need besides the `tierstore` tarball, as the workflow lint holds them.
//!
//! [`caller_problems`] refuses release.yml when a job of [`CALLERS`] is not exactly a call of
//! [`CALL`] that needs `plan` and `publish`, runs under [`super::lint::RELEASE_IF`], holds
//! `contents: read` and `id-token: write` and nothing else, hands on the plan's tag and commit and
//! its own check and nothing else (no `secrets`), and has any key a call has not. The deploy's
//! rules (`desired.rs`) hold what waits for [`CALLER`] and [`LINUX_CALLER`]: `deploy-mac` alone
//! and `deploy` alone; the promotion's (`checks.rs`) that `promote-check` waits for
//! [`EXAMPLES_CALLER`].
//!
//! [`problems`] refuses [`FILE`] when:
//! - its `on` is anything but `workflow_call` with the three required string inputs `check`,
//!   `commit` and `tag` (so no `pull_request`, and nothing a person could start), it has a key other than
//!   `name`, `on`, `permissions` and `jobs`, or it reads a secret;
//! - its jobs are anything but [`JOB`], on `ubuntu-24.04`, under [`super::lint::MAIN_ONLY`], with
//!   `permissions` exactly `contents: read` and `id-token: write` (the tailnet join), no key but
//!   those a job of this file has, `env` exactly farm.yml's (the buck2 and Zig versions and
//!   sums), no `continue-on-error`, and no step with an `if:` but the last, which stops buck2
//!   under `always()`;
//! - its `run:` commands are not exactly, in order: the toolchain, the build of xtask, buck2 and
//!   Zig as farm.yml fetches them, the build of assert_remote ([`TOOL_RUN`]), [`ARGS_RUN`] (the
//!   one step that makes the test's arguments from the release's files, its values read from
//!   `env`), and `buck2 kill`; or a `run:` holds an expression (`${{ }}`): a value in a command is
//!   read by the shell;
//! - it uses an action other than checkout, farm-connect, the download and buck2-farm; the first
//!   checkout is not of `inputs.commit` with no credentials kept; komira's sources are not
//!   checked out as farm.yml checks them out; farm-connect is used other than once with
//!   farm.yml's inputs and no more (no Mac properties: those are `-c` keys of the test),
//!   buck2-farm other than once, or any of the two komira actions is at another commit than
//!   farm.yml's; the download is not of `release-assets` into `dist` alone; or the buck2-farm
//!   `with:` is not exactly the arguments the xtask step wrote and the buck2 and assert_remote
//!   this job installs;
//! - the steps are not in this order: the build of xtask, then of assert_remote, then
//!   farm-connect (so no build script runs beside the farm), the download, the arguments,
//!   buck2-farm and the stop of buck2.
//!
//! [`COMMANDS`] are the commands of the hosted macOS job of artifacts.yml, and of `release
//! macos-assets` (macos_farm.rs holds the two equal), that build and package the program of the
//! test, and [`attest_problems`] refuses `attest` when it does not sign the tarball as its own
//! subject, copy its bundle beside it, or attests an SBOM of it (it has none).

use super::farm_lane::{self, CONNECT_INPUTS, KOMIRA};
use super::farm_steps::{BUCK2_FARM, FARM_CONNECT};
use super::lint::{Allowed, MAIN_ONLY, RELEASE_IF, entries, entry, names, scalars};
use super::platforms::{DOWNLOAD, action_problems, at, command_problems, commands, steps, using};
use super::yaml::Node;

/// The workflow that runs the test.
pub const FILE: &str = "mac-check.yml";
/// Its one job.
pub const JOB: &str = "check";
/// The job of release.yml that calls it for the macOS build.
pub const CALLER: &str = "check-mac";
/// The job of release.yml that calls it for the examples on a clean install.
pub const EXAMPLES_CALLER: &str = "check-examples";
/// The job of release.yml that calls it for the black-box suite of the release's .deb.
pub const LINUX_CALLER: &str = "check-linux";
/// Each job of release.yml that calls it, with the `check` it hands on (`--check` of the verb).
pub const CALLERS: [(&str, &str); 3] = [
    (EXAMPLES_CALLER, "examples"),
    (LINUX_CALLER, "linux"),
    (CALLER, "mac"),
];
/// Whether the job `name` of release.yml is one of [`CALLERS`].
pub fn is_caller(name: &str) -> bool {
    CALLERS.iter().any(|(caller, _)| *caller == name)
}

/// The `uses:` of [`CALLER`]: the workflow of the same commit.
pub const CALL: &str = "./.github/workflows/mac-check.yml";
/// The runner of [`JOB`].
pub const RUNNER: &str = "ubuntu-24.04";

/// The write scopes of the tests, beside [`super::lint::WRITE_ALLOWED`]: `id-token` for the
/// tailnet join, held by each of [`CALLERS`] (which grants it to the workflow it calls) under the
/// release's condition, and by [`JOB`] on main alone.
pub const WRITE_ALLOWED: &[Allowed] = &[
    Allowed {
        file: "release.yml",
        job: CALLER,
        scope: "id-token",
        condition: RELEASE_IF,
    },
    Allowed {
        file: "release.yml",
        job: EXAMPLES_CALLER,
        scope: "id-token",
        condition: RELEASE_IF,
    },
    Allowed {
        file: "release.yml",
        job: LINUX_CALLER,
        scope: "id-token",
        condition: RELEASE_IF,
    },
    Allowed {
        file: FILE,
        job: JOB,
        scope: "id-token",
        condition: MAIN_ONLY,
    },
];

/// Whether `value` is the one local `uses:` the lint lets `file` name here: [`CALL`] in
/// release.yml (by each of [`CALLERS`]).
pub fn local_call_allowed(file: &str, value: &str) -> bool {
    file == "release.yml" && value == CALL
}

/// The files of the tests beside the `tierstore` tarball, as the commands that build them say:
/// the build of the two programs (the Mac check and the check of the examples), the resolution of
/// the crates they link, their licence notice and the tarball (`tierstore-mac-check/` below it,
/// no SBOM), in the hosted macOS job's shell.
pub const COMMANDS: [&str; 4] = [
    "cargo build --locked --release --target \"$TARGET\" -p tierstore-blackbox --bin tierstore-mac-check --bin tierstore-examples-check",
    "cargo metadata --locked --format-version 1 --manifest-path crates/tierstore-blackbox/Cargo.toml --filter-platform \"$TARGET\" > \"$RUNNER_TEMP/mac-check-metadata.json\"",
    "cargo xtask licenses --metadata \"$RUNNER_TEMP/mac-check-metadata.json\" --package tierstore-blackbox --out \"$RUNNER_TEMP/mac-check-licenses.txt\"",
    "cargo xtask package --binary \"target/$TARGET/release/tierstore-mac-check\" --also \"target/$TARGET/release/tierstore-examples-check\" --licenses \"$RUNNER_TEMP/mac-check-licenses.txt\" --dir tierstore-mac-check --platform macos-arm64 --commit \"$GITHUB_SHA\" --out dist",
];

/// The copy of the bundle of the tarball of the test's program under the tarball's name.
pub fn mac_check_copy() -> String {
    "cp \"$BUNDLE\" \"dist/tierstore-mac-check-${GITHUB_SHA}-macos-arm64.tar.gz.sigstore.json\""
        .to_owned()
}

/// The `id:` of the step that attests the tarball of the test's program.
pub const PROVENANCE_ID: &str = "provenance-mac-check-macos-arm64";

/// The tarball of the test's program as `attest` names it.
pub const TARBALL: &str = "dist/tierstore-mac-check-${{ github.sha }}-macos-arm64.tar.gz";

/// One line per way `attest` does not sign the tarball of the test's program as its own subject
/// and copy that attestation's bundle under the tarball's name, or attests an SBOM of it.
pub fn attest_problems(attest: Option<&Node>, provenance_steps: &[&Node]) -> Vec<String> {
    let mut problems = Vec::new();
    let own = provenance_steps.iter().any(|s| {
        at(s, &["id"]) == Some(PROVENANCE_ID) && at(s, &["with", "subject-path"]) == Some(TARBALL)
    });
    if !own {
        problems.push(format!(
            "attest: no provenance attestation `{PROVENANCE_ID}` of {TARBALL} alone"
        ));
    }
    let output = format!("${{{{ steps.{PROVENANCE_ID}.outputs.bundle-path }}}}");
    let copy = mac_check_copy();
    let copied = steps(attest).iter().any(|s| {
        at(s, &["env", "BUNDLE"]) == Some(output.as_str())
            && at(s, &["run"]).is_some_and(|r| r.trim_end() == copy)
    });
    if !copied {
        problems.push(format!(
            "attest: the bundle of `{PROVENANCE_ID}` is not copied as `{copy}` from {output}"
        ));
    }
    let sbom = using(attest, "actions/attest-sbom@")
        .iter()
        .any(|s| at(s, &["with", "subject-path"]).is_some_and(|p| p.contains("mac-check")));
    if sbom {
        problems.push("attest: attests an SBOM of the Mac check, which has none".to_owned());
    }
    problems
}

/// The pairs of the mapping `node`, `(key, value)` of each scalar entry, in order.
fn pairs(node: Option<&Node>) -> Vec<(&str, &str)> {
    node.map_or(&[][..], entries)
        .iter()
        .filter_map(|(k, v)| Some((k.as_str()?, v.as_str()?)))
        .collect()
}

/// One line per way the jobs `jobs` of release.yml do not call [`FILE`] as the module says.
pub fn caller_problems(jobs: &[(Node, Node)]) -> Vec<String> {
    CALLERS
        .iter()
        .flat_map(|(caller, check)| one_caller_problems(jobs, caller, check))
        .collect()
}

/// One line per way the job `caller` of `jobs` is not a call of [`FILE`] for `check`.
fn one_caller_problems(jobs: &[(Node, Node)], caller: &str, check: &str) -> Vec<String> {
    let Some((_, job)) = jobs.iter().find(|(k, _)| k.as_str() == Some(caller)) else {
        return vec![format!("{caller}: no such job")];
    };
    let mut problems = Vec::new();
    if at(job, &["uses"]) != Some(CALL) {
        problems.push(format!("{caller}: does not call {CALL}"));
    }
    if names(entry(job, "needs")) != ["plan", "publish"] {
        problems.push(format!(
            "{caller}: does not need exactly [\"plan\", \"publish\"]"
        ));
    }
    if at(job, &["if"]) != Some(RELEASE_IF) {
        problems.push(format!("{caller}: does not run under `if: {RELEASE_IF}`"));
    }
    if pairs(entry(job, "permissions")) != [("contents", "read"), ("id-token", "write")] {
        problems.push(format!(
            "{caller}: permissions are not exactly `contents: read` and `id-token: write`"
        ));
    }
    let with = [
        ("tag", "${{ needs.plan.outputs.tag }}"),
        ("commit", "${{ needs.plan.outputs.commit }}"),
        ("check", check),
    ];
    if pairs(entry(job, "with")) != with {
        problems.push(format!(
            "{caller}: does not hand on exactly the tag and the commit of the plan and `check: {check}`"
        ));
    }
    for (key, _) in entries(job) {
        let key = key.as_str().unwrap_or_default();
        if !["needs", "if", "permissions", "uses", "with"].contains(&key) {
            problems.push(format!(
                "{caller}: has `{key}`, which a call of {CALL} does not"
            ));
        }
    }
    problems
}

/// The commit the first step of `steps` that uses the komira action `action` ([`FARM_CONNECT`] or
/// [`BUCK2_FARM`]) is pinned to.
fn commit_of<'a>(steps: &'a [Node], action: &str) -> Option<&'a str> {
    steps
        .iter()
        .filter_map(|s| at(s, &["uses"]))
        .find_map(|u| u.strip_prefix(action)?.strip_prefix('@'))
}

/// The `run:` of the first step of `steps` that holds `part`, trimmed.
fn run_holding<'a>(steps: &'a [Node], part: &str) -> Option<&'a str> {
    steps
        .iter()
        .filter_map(|s| at(s, &["run"]))
        .map(str::trim_end)
        .find(|r| r.contains(part))
}

/// The step of `steps` that checks out [`KOMIRA`].
fn komira_checkout(steps: &[Node]) -> Option<&Node> {
    steps
        .iter()
        .find(|s| at(s, &["with", "repository"]) == Some(KOMIRA))
}

/// The build of assert_remote from komira's sources, exactly (farm.yml's).
pub const TOOL_RUN: &str = farm_lane::TOOL_RUN;
/// The one step that makes the arguments of the test from the release's files, exactly.
pub const ARGS_RUN: &str = "cargo xtask release mac-check-args --check \"$CHECK\" --dist dist --repository \"$GITHUB_REPOSITORY\" --tag \"$TAG\" --commit \"$COMMIT\" --macos-properties \"$MACOS_PROPERTIES\" --loopback-properties \"$LOOPBACK_PROPERTIES\" --mount-properties \"$MOUNT_PROPERTIES\" --output \"$GITHUB_OUTPUT\"";
/// The stop of the buck2 daemon.
pub const KILL_RUN: &str = "\"$RUNNER_TEMP/bin/buck2\" kill";
/// The `env` of the arguments step, exactly: the check, the release's tag and commit, and the
/// three property sets from the repository's variables.
pub const ARGS_ENV: [(&str, &str); 6] = [
    ("CHECK", "${{ inputs.check }}"),
    ("TAG", "${{ inputs.tag }}"),
    ("COMMIT", "${{ inputs.commit }}"),
    (
        "MACOS_PROPERTIES",
        "${{ vars.FARM_DARWIN_ARM64_PROPERTIES }}",
    ),
    (
        "LOOPBACK_PROPERTIES",
        "${{ vars.FARM_MACOS_LOOPBACK_PROPERTIES }}",
    ),
    (
        "MOUNT_PROPERTIES",
        "${{ vars.FARM_MACOS_MOUNT_PROPERTIES }}",
    ),
];
/// The `with:` of the buck2-farm step, exactly: the arguments the arguments step wrote.
pub const TEST_INPUTS: [(&str, &str); 3] = [
    ("args", "${{ steps.args.outputs.args }}"),
    ("assert-remote", "${{ runner.temp }}/bin/assert_remote"),
    ("buck2", "${{ runner.temp }}/bin/buck2"),
];
/// The `id:` of the arguments step.
pub const ARGS_ID: &str = "args";
/// The `with:` of the download, exactly: the run's `release-assets` into `dist`.
pub const DOWNLOAD_INPUTS: [(&str, &str); 2] = [("name", "release-assets"), ("path", "dist")];

/// One line per way the workflow `doc` ([`FILE`]) is not as the module says, with `farm` farm.yml's
/// document, whose pins and komira commit it shares.
pub fn problems(doc: &Node, farm: &Node) -> Vec<String> {
    let mut problems = Vec::new();
    let on = entry(doc, "on");
    let inputs = on
        .and_then(|o| entry(o, "workflow_call"))
        .and_then(|c| entry(c, "inputs"));
    let typed = |name: &str| {
        inputs.and_then(|i| entry(i, name)).is_some_and(|v| {
            at(v, &["type"]) == Some("string") && at(v, &["required"]) == Some("true")
        })
    };
    if names(on) != ["workflow_call"]
        || names(inputs) != ["check", "commit", "tag"]
        || !(typed("check") && typed("commit") && typed("tag"))
    {
        problems.push(format!(
            "{FILE}: `on` is not exactly `workflow_call` with the three required string inputs `check`, `commit` and `tag`"
        ));
    }
    for (key, _) in entries(doc) {
        let key = key.as_str().unwrap_or_default();
        if !["name", "on", "permissions", "jobs"].contains(&key) {
            problems.push(format!("{FILE}: has the key `{key}`"));
        }
    }
    let mut found = Vec::new();
    scalars(doc, &mut found);
    if found.iter().any(|s| s.contains("secrets.")) {
        problems.push(format!("{FILE}: reads a secret"));
    }
    let jobs = entry(doc, "jobs").map_or(&[][..], entries);
    let job_names: Vec<&str> = jobs.iter().filter_map(|(k, _)| k.as_str()).collect();
    if job_names != [JOB] {
        problems.push(format!("{FILE}: its jobs are {job_names:?}, not [{JOB:?}]"));
    }
    if let Some((_, job)) = jobs.iter().find(|(k, _)| k.as_str() == Some(JOB)) {
        let farm_job = entry(farm, "jobs").and_then(|j| entry(j, "build"));
        problems.extend(job_problems(job, farm_job));
    }
    problems
}

fn job_problems(job: &Node, farm_job: Option<&Node>) -> Vec<String> {
    let mut problems = Vec::new();
    let name = format!("{FILE} {JOB}");
    if at(job, &["runs-on"]) != Some(RUNNER) {
        problems.push(format!("{name}: does not run on {RUNNER}"));
    }
    if at(job, &["if"]) != Some(MAIN_ONLY) {
        problems.push(format!("{name}: does not run under `if: {MAIN_ONLY}`"));
    }
    if pairs(entry(job, "permissions")) != [("contents", "read"), ("id-token", "write")] {
        problems.push(format!(
            "{name}: permissions are not exactly `contents: read` and `id-token: write`"
        ));
    }
    if pairs(entry(job, "env")) != pairs(farm_job.and_then(|j| entry(j, "env"))) {
        problems.push(format!(
            "{name}: env is not exactly farm.yml's buck2 and Zig versions and sums"
        ));
    }
    for (key, _) in entries(job) {
        let key = key.as_str().unwrap_or_default();
        if ![
            "if",
            "runs-on",
            "timeout-minutes",
            "permissions",
            "env",
            "steps",
        ]
        .contains(&key)
        {
            problems.push(format!("{name}: has the key `{key}`"));
        }
    }
    if entry(job, "continue-on-error").is_some() {
        problems.push(format!("{name}: has continue-on-error"));
    }
    let all = steps(Some(job));
    let farm_steps = steps(farm_job);
    problems.extend(step_problems(&name, all));
    let fetch = |part: &str| run_holding(farm_steps, part).unwrap_or_default().to_owned();
    let want = [
        "rustup toolchain install".to_owned(),
        "cargo xtask --help".to_owned(),
        fetch("facebook/buck2"),
        fetch("ziglang.org"),
        TOOL_RUN.to_owned(),
        ARGS_RUN.to_owned(),
        KILL_RUN.to_owned(),
    ];
    problems.extend(command_problems(&name, &commands(Some(job)), &want));
    problems.extend(action_problems(
        &name,
        Some(job),
        &["actions/checkout@", FARM_CONNECT, DOWNLOAD, BUCK2_FARM],
    ));
    problems.extend(use_problems(&name, job, all, farm_steps));
    problems.extend(order_problems(&name, all));
    problems
}

/// One line per step of `all` that has an `if:` but the stop of buck2, a stop of buck2 that does not
/// run under `always()`, `continue-on-error`, or a `run:` that holds an expression.
fn step_problems(name: &str, all: &[Node]) -> Vec<String> {
    let mut problems = Vec::new();
    for step in all {
        let label = at(step, &["name"])
            .or_else(|| at(step, &["uses"]))
            .or_else(|| at(step, &["run"]))
            .unwrap_or_default();
        let stops = at(step, &["run"]).map(str::trim_end) == Some(KILL_RUN);
        let condition = at(step, &["if"]);
        if stops && condition != Some("${{ always() }}") {
            problems.push(format!(
                "{name}: the stop of buck2 does not run under `if: ${{{{ always() }}}}`"
            ));
        }
        if !stops && entry(step, "if").is_some() {
            problems.push(format!(
                "{name}: the step `{label}` has an `if:`, which only the stop of buck2 has"
            ));
        }
        if entry(step, "continue-on-error").is_some() {
            problems.push(format!("{name}: the step `{label}` has continue-on-error"));
        }
        if at(step, &["run"]).is_some_and(|r| r.contains("${{")) {
            problems.push(format!(
                "{name}: the step `{label}` has an expression in its `run:`; values go in through `env`"
            ));
        }
    }
    problems
}

/// One line per way the actions of `all` are not as the module says, with `farm_steps` farm.yml's.
fn use_problems(name: &str, job: &Node, all: &[Node], farm_steps: &[Node]) -> Vec<String> {
    let mut problems = Vec::new();
    let checkouts = using(Some(job), "actions/checkout@");
    let first = checkouts.first().copied();
    let ref_ok = first.and_then(|c| at(c, &["with", "ref"])) == Some("${{ inputs.commit }}");
    let kept = first.and_then(|c| at(c, &["with", "persist-credentials"])) == Some("false");
    if !(ref_ok && kept) {
        problems.push(format!(
            "{name}: the first checkout is not of `${{{{ inputs.commit }}}}` with `persist-credentials: false`"
        ));
    }
    let komira = komira_checkout(all).map(|s| pairs(entry(s, "with")));
    if komira != komira_checkout(farm_steps).map(|s| pairs(entry(s, "with"))) || komira.is_none() {
        problems.push(format!(
            "{name}: komira's sources are not checked out as farm.yml checks them out"
        ));
    }
    let connecting = using(Some(job), FARM_CONNECT);
    match &connecting[..] {
        [only] if pairs(entry(only, "with")) == CONNECT_INPUTS => {}
        [_] => problems.push(format!(
            "{name}: the farm-connect step's `with:` is not exactly {CONNECT_INPUTS:?}"
        )),
        _ => problems.push(format!("{name}: exactly one step must use {FARM_CONNECT}")),
    }
    let testing = using(Some(job), BUCK2_FARM);
    match &testing[..] {
        [only] if pairs(entry(only, "with")) == TEST_INPUTS => {}
        [_] => problems.push(format!(
            "{name}: the buck2-farm step's `with:` is not exactly {TEST_INPUTS:?}, so its args are not the arguments the step `{ARGS_ID}` wrote"
        )),
        _ => problems.push(format!("{name}: exactly one step must use {BUCK2_FARM}")),
    }
    for action in [FARM_CONNECT, BUCK2_FARM] {
        let want = commit_of(farm_steps, action);
        let got = commit_of(all, action);
        if got != want {
            problems.push(format!(
                "{name}: {action} is at {got:?}, not farm.yml's komira commit {want:?}"
            ));
        }
    }
    let downloads = using(Some(job), DOWNLOAD);
    let held = downloads.len() == 1 && pairs(entry(downloads[0], "with")) == DOWNLOAD_INPUTS;
    if !held {
        problems.push(format!(
            "{name}: does not download exactly {DOWNLOAD_INPUTS:?} (one download of the run's release files)"
        ));
    }
    let args = all.iter().find(|s| at(s, &["id"]) == Some(ARGS_ID));
    if args.map(|s| pairs(entry(s, "env"))) != Some(ARGS_ENV.to_vec())
        || args.and_then(|s| at(s, &["run"])).map(str::trim_end) != Some(ARGS_RUN)
    {
        problems.push(format!(
            "{name}: the step `{ARGS_ID}` does not run {ARGS_RUN} with exactly the env {ARGS_ENV:?}"
        ));
    }
    problems
}

/// One line per step of the chain that is missing or out of order: the build of xtask, of
/// assert_remote, farm-connect, the download, the arguments, buck2-farm and the stop of buck2.
fn order_problems(name: &str, all: &[Node]) -> Vec<String> {
    let runs =
        |wanted: &'static str| move |s: &Node| at(s, &["run"]).map(str::trim_end) == Some(wanted);
    let uses = |action: &'static str| {
        move |s: &Node| at(s, &["uses"]).is_some_and(|u| u.starts_with(action))
    };
    let chain: [(&str, Option<usize>); 7] = [
        (
            "builds xtask",
            all.iter().position(runs("cargo xtask --help")),
        ),
        ("builds assert_remote", all.iter().position(runs(TOOL_RUN))),
        ("uses farm-connect", all.iter().position(uses(FARM_CONNECT))),
        (
            "downloads the release files",
            all.iter().position(uses(DOWNLOAD)),
        ),
        ("makes the arguments", all.iter().position(runs(ARGS_RUN))),
        ("uses buck2-farm", all.iter().position(uses(BUCK2_FARM))),
        ("stops buck2", all.iter().position(runs(KILL_RUN))),
    ];
    let mut problems: Vec<String> = chain
        .iter()
        .filter(|(_, at)| at.is_none())
        .map(|(what, _)| format!("{name}: no step {what}"))
        .collect();
    let found: Vec<&(&str, Option<usize>)> = chain.iter().filter(|(_, at)| at.is_some()).collect();
    for pair in found.windows(2) {
        if pair[0].1 > pair[1].1 {
            problems.push(format!(
                "{name}: the step that {} must come before the step that {}",
                pair[0].0, pair[1].0
            ));
        }
    }
    problems
}
