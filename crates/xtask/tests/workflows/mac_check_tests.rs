//! The black-box test of a release's macOS build ([`super::mac_check`]): `mac-check.yml`,
//! release.yml's call of it and `deploy-mac`'s wait for it, the build of the test's program in
//! both macOS paths and its attestation pass, and each way of weakening them that the module
//! refuses is named by the exact problem.

use super::desired_deploy_tests::deploy;
use super::lint::{RELEASE_IF, entries, entry, lint, release_problems};
use super::mac_check::{
    ARGS_RUN, CALL, CALLER, CALLERS, COMMANDS, FILE, JOB, KILL_RUN, caller_problems,
    local_call_allowed, problems,
};
use super::macos_farm::{assets_step_problems, hosted_commands};
use super::platforms::pull_request_runner_problems;
use super::platforms_tests::{artifacts_problems_of, in_job, release_problems_of};
use super::{text_of, yaml};
use xtask::release::macos_assets::{Step, steps};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// `text` with its one occurrence of `from` replaced by `to`.
fn once(text: &str, from: &str, to: &str) -> String {
    assert_eq!(text.matches(from).count(), 1, "{from:?} once in the text");
    text.replace(from, to)
}

/// The problems of `text`, as the text of mac-check.yml, beside the repository's farm.yml.
fn file_problems_of(text: &str) -> Vec<String> {
    let doc = match yaml::load(text) {
        Ok(doc) => doc,
        Err(e) => return vec![e],
    };
    let farm = yaml::load(&text_of("farm.yml")).expect("farm.yml");
    problems(&doc, &farm)
}

/// What the file's own rules and the lint every workflow is held to say of `text`.
fn all_problems_of(text: &str) -> Vec<String> {
    let mut found = file_problems_of(text);
    found.extend(lint(FILE, text));
    found
}

/// The problems of the call in `release` (the text of release.yml).
fn call_problems_of(release: &str) -> Vec<String> {
    let doc = yaml::load(release).expect("release.yml");
    caller_problems(entry(&doc, "jobs").map_or(&[][..], entries))
}

fn assert_named(found: &[String], says: &str, what: &str) {
    assert!(
        found.iter().any(|p| p.contains(says)),
        "{what} must say {says:?}: {found:?}"
    );
}

#[test]
fn the_workflow_its_call_and_the_build_of_its_program_pass() {
    // Asserts: mac-check.yml, release.yml's call of it with the deploy rules, the build and the
    // attestation of the program in artifacts.yml, and the farm steps of `release macos-assets`
    // are as the module says, and pass the lint every workflow is held to.
    assert_eq!(all_problems_of(&text_of(FILE)), Vec::<String>::new());
    assert_eq!(
        call_problems_of(&text_of("release.yml")),
        Vec::<String>::new()
    );
    assert_eq!(
        lint("release.yml", &text_of("release.yml")),
        Vec::<String>::new()
    );
    assert_eq!(
        release_problems(&text_of("release.yml")),
        Vec::<String>::new()
    );
    assert_eq!(
        artifacts_problems_of(&text_of("artifacts.yml")),
        Vec::<String>::new()
    );
    assert_eq!(
        pull_request_runner_problems(FILE, &text_of(FILE)),
        Vec::<String>::new()
    );
}

/// Changes to mac-check.yml: the text replaced once, its replacement, and what a problem must say.
const FILE_DEFECTS: &[(&str, &str, &str)] = &[
    (
        "on:\n  workflow_call:\n",
        "on:\n  pull_request:\n  workflow_call:\n",
        "mac-check.yml: `on` is not exactly `workflow_call` with the three required string inputs `check`, `commit` and `tag`",
    ),
    (
        "on:\n  workflow_call:\n",
        "on:\n  workflow_dispatch:\n  workflow_call:\n",
        "mac-check.yml: `on` is not exactly `workflow_call` with the three required string inputs `check`, `commit` and `tag`",
    ),
    (
        "      check:\n        description: \"The test: mac (the macOS build), examples (the examples on a clean install) or linux (the black-box suite of the .deb)\"\n        type: string\n        required: true\n",
        "",
        "mac-check.yml: `on` is not exactly `workflow_call` with the three required string inputs `check`, `commit` and `tag`",
    ),
    (
        "      check:\n        description: \"The test: mac (the macOS build), examples (the examples on a clean install) or linux (the black-box suite of the .deb)\"\n        type: string\n        required: true\n",
        "      check:\n        description: \"The test: mac (the macOS build), examples (the examples on a clean install) or linux (the black-box suite of the .deb)\"\n        type: string\n        required: false\n",
        "mac-check.yml: `on` is not exactly `workflow_call` with the three required string inputs `check`, `commit` and `tag`",
    ),
    (
        "permissions: {}\n",
        "permissions: {}\nenv:\n  A: b\n",
        "mac-check.yml: has the key `env`",
    ),
    (
        "    runs-on: ubuntu-24.04\n",
        "    runs-on: ubuntu-24.04-arm\n",
        "mac-check.yml check: does not run on ubuntu-24.04",
    ),
    (
        "    runs-on: ubuntu-24.04\n",
        "    runs-on: macos-15\n",
        "mac-check.yml check: does not run on ubuntu-24.04",
    ),
    (
        "    if: ${{ github.ref == 'refs/heads/main' }}\n",
        "",
        "mac-check.yml check: does not run under `if: ${{ github.ref == 'refs/heads/main' }}`",
    ),
    (
        "    if: ${{ github.ref == 'refs/heads/main' }}\n",
        "    if: ${{ always() }}\n",
        "job check: `id-token: write` needs the exact `if: ${{ github.ref == 'refs/heads/main' }}`",
    ),
    (
        "      id-token: write\n    env:",
        "      id-token: write\n      actions: write\n    env:",
        "mac-check.yml check: permissions are not exactly `contents: read` and `id-token: write`",
    ),
    (
        "    runs-on: ubuntu-24.04\n",
        "    runs-on: ubuntu-24.04\n    continue-on-error: true\n",
        "mac-check.yml check: has continue-on-error",
    ),
    (
        "      BUCK2_SHA256: 51d209f834c3509bc83024bf4ede62cd907135e7b289b29ed69d763dcde67b04\n",
        "      BUCK2_SHA256: 0268fce33fb61273091dd5dd8c60b65de1521a3caa36b88983813e882b7ffd89\n",
        "mac-check.yml check: env is not exactly farm.yml's buck2 and Zig versions and sums",
    ),
    (
        "      ZIG_VERSION: 0.15.2\n",
        "      ZIG_VERSION: 0.15.1\n",
        "mac-check.yml check: env is not exactly farm.yml's buck2 and Zig versions and sums",
    ),
    (
        "          ref: ${{ inputs.commit }}\n",
        "          ref: main\n",
        "mac-check.yml check: the first checkout is not of `${{ inputs.commit }}` with `persist-credentials: false`",
    ),
    (
        "          ref: ${{ inputs.commit }}\n          persist-credentials: false\n",
        "          ref: ${{ inputs.commit }}\n          persist-credentials: true\n",
        "mac-check.yml check: the first checkout is not of `${{ inputs.commit }}` with `persist-credentials: false`",
    ),
    (
        "          path: target/komira\n",
        "          path: target/other\n",
        "mac-check.yml check: komira's sources are not checked out as farm.yml checks them out",
    ),
    (
        "          farm-properties: ${{ vars.FARM_LINUX_X86_64_PROPERTIES }}\n",
        "          farm-properties: ${{ vars.FARM_LINUX_X86_64_PROPERTIES }}\n          darwin-properties: ${{ vars.FARM_DARWIN_ARM64_PROPERTIES }}\n",
        "mac-check.yml check: the farm-connect step's `with:` is not exactly",
    ),
    (
        "          farm-address: ${{ vars.FARM_ADDRESS }}\n",
        "          farm-address: farm.example:443\n",
        "mac-check.yml check: the farm-connect step's `with:` is not exactly",
    ),
    (
        "farm-connect@b2080fe989248adf9b47d4bd14c0ecefa0802f79",
        "farm-connect@0123456789abcdef0123456789abcdef01234567",
        "mac-check.yml check: komira-ai/komira/.github/actions/farm-connect is at Some(\"0123456789abcdef0123456789abcdef01234567\"), not farm.yml's komira commit Some(\"b2080fe989248adf9b47d4bd14c0ecefa0802f79\")",
    ),
    (
        "buck2-farm@b2080fe989248adf9b47d4bd14c0ecefa0802f79",
        "buck2-farm@0123456789abcdef0123456789abcdef01234567",
        "mac-check.yml check: komira-ai/komira/.github/actions/buck2-farm is at Some(\"0123456789abcdef0123456789abcdef01234567\"), not farm.yml's komira commit Some(\"b2080fe989248adf9b47d4bd14c0ecefa0802f79\")",
    ),
    (
        "          name: release-assets\n",
        "          name: assets-macos-arm64\n",
        "mac-check.yml check: does not download exactly",
    ),
    (
        "          path: dist\n",
        "          path: release\n",
        "mac-check.yml check: does not download exactly",
    ),
    (
        "          args: ${{ steps.args.outputs.args }}\n",
        "          args: test //crates/tierstore-blackbox:released_macos_arm64\n",
        "mac-check.yml check: the buck2-farm step's `with:` is not exactly",
    ),
    (
        "          MOUNT_PROPERTIES: ${{ vars.FARM_MACOS_MOUNT_PROPERTIES }}\n",
        "          MOUNT_PROPERTIES: ${{ vars.FARM_MACOS_LOOPBACK_PROPERTIES }}\n",
        "mac-check.yml check: the step `args` does not run",
    ),
    (
        "          MACOS_PROPERTIES: ${{ vars.FARM_DARWIN_ARM64_PROPERTIES }}\n",
        "          MACOS_PROPERTIES: ${{ vars.FARM_LINUX_X86_64_PROPERTIES }}\n",
        "mac-check.yml check: the step `args` does not run",
    ),
    (
        "          CHECK: ${{ inputs.check }}\n",
        "          CHECK: mac\n",
        "mac-check.yml check: the step `args` does not run",
    ),
    (
        " --check \"$CHECK\"",
        "",
        "mac-check.yml check: the step `args` does not run",
    ),
    (
        "          TAG: ${{ inputs.tag }}\n",
        "          TAG: ${{ secrets.TAG }}\n",
        "mac-check.yml: reads a secret",
    ),
    (
        " --tag \"$TAG\"",
        " --tag \"${{ inputs.tag }}\"",
        "has an expression in its `run:`; values go in through `env`",
    ),
    (
        " --mount-properties \"$MOUNT_PROPERTIES\"",
        "",
        "mac-check.yml check: does not run `cargo xtask release mac-check-args",
    ),
    (
        "        id: args\n",
        "        id: arguments\n",
        "mac-check.yml check: the step `args` does not run",
    ),
    (
        "        if: ${{ always() }}\n",
        "",
        "mac-check.yml check: the stop of buck2 does not run under `if: ${{ always() }}`",
    ),
    (
        "        id: args\n",
        "        id: args\n        if: ${{ success() }}\n",
        "has an `if:`, which only the stop of buck2 has",
    ),
    (
        "        timeout-minutes: 90\n        with:\n          args:",
        "        timeout-minutes: 90\n        continue-on-error: true\n        with:\n          args:",
        "has continue-on-error",
    ),
];

#[test]
fn each_way_of_weakening_mac_check_yml_is_named() {
    // Asserts: a pull_request or any other trigger, another input, another runner, a job under
    // another condition or with other rights, other pins, another checkout, farm-connect given the
    // Mac properties or another input or another komira commit, another download, arguments from
    // another source, a property read from another variable, a secret, an expression in a command,
    // a stop of buck2 that is conditional or has no condition, and a continue-on-error are each
    // refused with the exact problem.
    let text = text_of(FILE);
    for (from, to, says) in FILE_DEFECTS {
        let found = all_problems_of(&once(&text, from, to));
        assert_named(&found, says, &format!("{from:?} -> {to:?}"));
    }
}

#[test]
fn a_second_buck2_command_or_a_second_farm_step_or_an_extra_job_is_refused() {
    // Asserts: a step that runs buck2 itself is refused as a command that is not the file's and
    // as a buck2 build outside buck2-farm; a second buck2-farm step and a second farm-connect step
    // are each refused as not exactly one; a second job is refused by name.
    let text = text_of(FILE);
    let marker = "      # The daemon outlives the test: stop it however the test ended.\n";
    let extra = "      - name: Another test\n        timeout-minutes: 5\n        run: '\"$RUNNER_TEMP/bin/buck2\" test //crates/tierstore-blackbox:released_macos_arm64'\n";
    let found = all_problems_of(&once(&text, marker, &format!("{extra}{marker}")));
    assert_named(
        &found,
        "mac-check.yml check: runs `\"$RUNNER_TEMP/bin/buck2\" test //crates/tierstore-blackbox:released_macos_arm64`, which is not one of its commands",
        "a second buck2 command",
    );
    assert_named(
        &found,
        "job check, step 12 (Another test): runs `buck2 test` itself",
        "a buck2 test outside buck2-farm",
    );
    let twice = "      - uses: komira-ai/komira/.github/actions/buck2-farm@b2080fe989248adf9b47d4bd14c0ecefa0802f79\n        timeout-minutes: 5\n        with:\n          args: build //:ci\n";
    let found = all_problems_of(&once(&text, marker, &format!("{twice}{marker}")));
    assert_named(
        &found,
        "mac-check.yml check: exactly one step must use komira-ai/komira/.github/actions/buck2-farm",
        "a second buck2-farm step",
    );
    let connect = "      - uses: komira-ai/komira/.github/actions/farm-connect@b2080fe989248adf9b47d4bd14c0ecefa0802f79\n        timeout-minutes: 5\n";
    let found = all_problems_of(&once(&text, marker, &format!("{connect}{marker}")));
    assert_named(
        &found,
        "mac-check.yml check: exactly one step must use komira-ai/komira/.github/actions/farm-connect",
        "a second farm-connect step",
    );
    let job = "\n  other:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: echo\n";
    let found = all_problems_of(&format!("{text}{job}"));
    assert_named(
        &found,
        "mac-check.yml: its jobs are [\"check\", \"other\"], not [\"check\"]",
        "a second job",
    );
}

#[test]
fn a_step_out_of_order_or_without_its_own_bound_is_refused() {
    // Asserts: the stop of buck2 moved before the test is refused by the two steps it swaps; a
    // step with no bound of its own, one at the job's bound and a job with none are refused by
    // the farm rule's exact problems.
    let text = text_of(FILE);
    let stop = "      # The daemon outlives the test: stop it however the test ended.\n      - name: Stop buck2\n        if: ${{ always() }}\n        timeout-minutes: 5\n        run: '\"$RUNNER_TEMP/bin/buck2\" kill'\n";
    let test = "      - name: The black-box test of the release on the farm, local 0\n";
    let moved = once(&once(&text, stop, ""), test, &format!("{stop}{test}"));
    assert_named(
        &all_problems_of(&moved),
        "mac-check.yml check: the step that uses buck2-farm must come before the step that stops buck2",
        "buck2 stopped before the test",
    );
    let args_step = "        timeout-minutes: 10\n        env:\n          CHECK:";
    assert_named(
        &all_problems_of(&once(&text, args_step, "        env:\n          CHECK:")),
        "job check, step 10 (The arguments of the test, from the release's files): no whole-number timeout-minutes of its own",
        "the arguments step without a bound",
    );
    assert_named(
        &all_problems_of(&once(
            &text,
            "        timeout-minutes: 90\n",
            "        timeout-minutes: 120\n",
        )),
        "job check, step 11 (The black-box test of the release on the farm, local 0): timeout-minutes 120 is not from 1 and under the job's 120",
        "the test at the job's bound",
    );
    assert_named(
        &all_problems_of(&once(&text, "    timeout-minutes: 120\n", "")),
        "job check: reaches the farm with no whole-number timeout-minutes",
        "a job without a bound",
    );
}

#[test]
fn the_write_scope_and_the_komira_pins_are_held_to_this_file_and_its_caller() {
    // Asserts: the tailnet token is held by each caller of mac-check.yml in release.yml under
    // their exact condition and by `check` of mac-check.yml on main alone, and by no other job of
    // those files or of a file of another name; the unversioned komira pins are allowed in this file and not in
    // another; a local call is allowed to release.yml's callers and to no other file.
    let release = text_of("release.yml");
    for (caller, _) in CALLERS {
        let spoiled = in_job(
            &release,
            caller,
            &format!("    if: {RELEASE_IF}\n"),
            "    if: ${{ github.ref == 'refs/heads/main' }}\n",
        );
        assert_named(
            &lint("release.yml", &spoiled),
            &format!("job {caller}: `id-token: write` needs the exact `if: {RELEASE_IF}`"),
            &format!("{caller} under another condition"),
        );
    }
    let text = text_of(FILE);
    let found = lint("other.yml", &text);
    assert_named(
        &found,
        &format!("job {JOB}: `id-token: write` is not allowed in other.yml"),
        "the file under another name",
    );
    assert_named(
        &found,
        "has no version comment",
        "the komira pins under another name",
    );
    assert!(local_call_allowed("release.yml", CALL));
    assert!(!local_call_allowed("artifacts.yml", CALL));
    assert!(!local_call_allowed(
        "release.yml",
        "./.github/workflows/farm.yml"
    ));
    let other = in_job(
        &release,
        CALLER,
        "    uses: ./.github/workflows/mac-check.yml\n",
        "    uses: ./.github/workflows/farm.yml\n",
    );
    assert_named(
        &lint("release.yml", &other),
        "`uses: ./.github/workflows/farm.yml` is not pinned",
        "a call of another local workflow",
    );
    let elsewhere = lint("beta.yml", &release);
    assert_named(
        &elsewhere,
        &format!("`uses: {CALL}` is not pinned"),
        "the call in another file",
    );
}

#[test]
fn each_way_of_changing_the_call_of_the_check_is_named() {
    // Asserts: each of `check-mac`, `check-examples` and `check-linux` is exactly a call of mac-check.yml that
    // needs `plan` and `publish`, under the release's condition, with `contents: read` and
    // `id-token: write`, handing on the plan's tag and commit and its own `check`; a missing job,
    // another workflow, other needs, another condition, other rights, other inputs (the other
    // job's check among them), a secret or a key a call has not are each named.
    let text = text_of("release.yml");
    for (caller, check) in CALLERS {
        let other = if check == "mac" { "linux" } else { "mac" };
        let with = format!("      check: {check}\n");
        let defects: [(&str, String, String); 11] = [
            (
                "    needs: [plan, publish]\n",
                "    needs: [plan]\n".to_owned(),
                format!("{caller}: does not need exactly [\"plan\", \"publish\"]"),
            ),
            (
                "    if: ${{ needs.plan.outputs.release == 'true' && github.ref == 'refs/heads/main' }}\n",
                "    if: ${{ !cancelled() }}\n".to_owned(),
                format!(
                    "{caller}: does not run under `if: ${{{{ needs.plan.outputs.release == 'true' && github.ref == 'refs/heads/main' }}}}`"
                ),
            ),
            (
                "      id-token: write\n",
                "      id-token: write\n      actions: write\n".to_owned(),
                format!(
                    "{caller}: permissions are not exactly `contents: read` and `id-token: write`"
                ),
            ),
            (
                "      contents: read\n      id-token: write\n",
                "      id-token: write\n".to_owned(),
                format!(
                    "{caller}: permissions are not exactly `contents: read` and `id-token: write`"
                ),
            ),
            (
                "    uses: ./.github/workflows/mac-check.yml\n",
                "    uses: ./.github/workflows/farm.yml\n".to_owned(),
                format!("{caller}: does not call ./.github/workflows/mac-check.yml"),
            ),
            (
                "      commit: ${{ needs.plan.outputs.commit }}\n",
                "      commit: ${{ github.sha }}\n".to_owned(),
                format!(
                    "{caller}: does not hand on exactly the tag and the commit of the plan and `check: {check}`"
                ),
            ),
            (
                with.as_str(),
                format!("{with}      note: x\n"),
                format!(
                    "{caller}: does not hand on exactly the tag and the commit of the plan and `check: {check}`"
                ),
            ),
            (
                with.as_str(),
                format!("      check: {other}\n"),
                format!(
                    "{caller}: does not hand on exactly the tag and the commit of the plan and `check: {check}`"
                ),
            ),
            (
                with.as_str(),
                String::new(),
                format!(
                    "{caller}: does not hand on exactly the tag and the commit of the plan and `check: {check}`"
                ),
            ),
            (
                "    uses: ./.github/workflows/mac-check.yml\n",
                "    uses: ./.github/workflows/mac-check.yml\n    secrets: inherit\n".to_owned(),
                format!(
                    "{caller}: has `secrets`, which a call of ./.github/workflows/mac-check.yml does not"
                ),
            ),
            (
                "    uses: ./.github/workflows/mac-check.yml\n",
                "    runs-on: macos-15\n    uses: ./.github/workflows/mac-check.yml\n".to_owned(),
                format!(
                    "{caller}: has `runs-on`, which a call of ./.github/workflows/mac-check.yml does not"
                ),
            ),
        ];
        for (from, to, says) in &defects {
            let found = call_problems_of(&in_job(&text, caller, from, to));
            assert_named(&found, says, &format!("{caller}: {from:?} -> {to:?}"));
        }
        let gone = once(
            &text,
            &format!("\n  {caller}:\n"),
            &format!("\n  {caller}-gone:\n"),
        );
        assert_eq!(call_problems_of(&gone), [format!("{caller}: no such job")]);
        let listed = release_problems(&gone);
        assert_named(
            &listed,
            "jobs are [",
            &format!("the job list without {caller}"),
        );
    }
}

#[test]
fn deploy_waits_for_the_linux_suite_alone_and_deploy_mac_for_the_macos_test_alone() {
    // Asserts: the Linux `deploy` needs `check-linux` and `deploy-check` and runs only when
    // `check-linux` succeeded; `deploy-mac` needs `check-mac` and `deploy-check` and runs only
    // when `check-mac` succeeded; the two conditions differ only in which test passed. A `deploy`
    // without `check-linux` in its needs, or whose `if` drops the result test or accepts any result
    // but success (a skipped or cancelled suite), is refused; so is a `deploy` that also waits for
    // the Mac test, a `deploy-mac` that waits for the Linux suite, and another job that waits for
    // either test; and a `deploy-mac` under `deploy`'s condition.
    // Catches: the build nodes sent a release whose black-box suite failed, was skipped or never
    // ran; and the build nodes held back by a test of the Macs.
    use super::desired::{DEPLOY_IF, DEPLOY_MAC_IF};
    use super::lint::names;
    let text = text_of("release.yml");
    let doc = yaml::load(&text).expect("parses");
    let jobs = entry(&doc, "jobs").expect("jobs");
    let job = |name: &str| entry(jobs, name).expect(name);
    let at = |name: &str, key: &str| entry(job(name), key).and_then(|n| n.as_str());
    assert_eq!(deploy(&text), Vec::<String>::new());
    assert_eq!(
        names(entry(job("deploy"), "needs")),
        ["check-linux", "deploy-check"]
    );
    assert_eq!(at("deploy", "if"), Some(DEPLOY_IF));
    assert_eq!(
        names(entry(job("deploy-mac"), "needs")),
        ["check-mac", "deploy-check"]
    );
    assert_eq!(at("deploy-mac", "if"), Some(DEPLOY_MAC_IF));
    let linux = " && needs.check-linux.result == 'success' }}";
    let mac = " && needs.check-mac.result == 'success' }}";
    assert_eq!(
        DEPLOY_IF.strip_suffix(linux),
        DEPLOY_MAC_IF.strip_suffix(mac)
    );
    assert!(DEPLOY_IF.strip_suffix(linux).is_some());
    let needs = "    needs: [check-linux, deploy-check]\n";
    let wanted = "not [\"check-linux\", \"deploy-check\"]";
    let unheld = in_job(&text, "deploy", needs, "    needs: [deploy-check]\n");
    assert_eq!(
        deploy(&unheld),
        vec![
            format!("deploy: needs are [\"deploy-check\"], {wanted}"),
            "deploy: `if` reads needs.check-linux, which is not in its needs [\"deploy-check\"]"
                .to_owned()
        ]
    );
    for weaker in [
        " }}",
        " && needs.check-linux.result != 'failure' }}",
        " && (needs.check-linux.result == 'success' || needs.check-linux.result == 'skipped') }}",
    ] {
        let spoiled = in_job(&text, "deploy", linux, weaker);
        let condition = format!("{}{weaker}", DEPLOY_IF.strip_suffix(linux).expect("ends"));
        assert_eq!(
            deploy(&spoiled),
            vec![format!(
                "deploy: `if` is Some({condition:?}), not {DEPLOY_IF}"
            )],
            "{weaker}"
        );
    }
    let held = in_job(
        &text,
        "deploy",
        needs,
        "    needs: [check-linux, check-mac, deploy-check]\n",
    );
    assert_eq!(
        deploy(&held),
        vec![
            format!(
                "deploy: needs are [\"check-linux\", \"check-mac\", \"deploy-check\"], {wanted}"
            ),
            "deploy: needs check-mac; only deploy-mac waits for it".to_owned()
        ]
    );
    let crossed = in_job(
        &text,
        "deploy-mac",
        "    needs: [check-mac, deploy-check]\n",
        "    needs: [check-linux, check-mac, deploy-check]\n",
    );
    assert_eq!(
        deploy(&crossed),
        vec![
            "deploy-mac: needs are [\"check-linux\", \"check-mac\", \"deploy-check\"], not [\"check-mac\", \"deploy-check\"]".to_owned(),
            "deploy-mac: needs check-linux; only deploy waits for it".to_owned()
        ]
    );
    for test in ["check-mac", "check-linux"] {
        let tied = once(
            &text,
            "  tap:\n    needs: [plan, promote-check, formula]\n",
            &format!("  tap:\n    needs: [plan, promote-check, formula, {test}]\n"),
        );
        let waiter = if test == "check-mac" {
            "deploy-mac"
        } else {
            "deploy"
        };
        assert_eq!(
            deploy(&tied),
            vec![format!("tap: needs {test}; only {waiter} waits for it")]
        );
    }
    let after = in_job(
        &text,
        "deploy-mac",
        &format!("    if: {DEPLOY_MAC_IF}\n"),
        &format!("    if: {DEPLOY_IF}\n"),
    );
    assert_eq!(
        deploy(&after),
        vec![
            format!("deploy-mac: `if` is Some({DEPLOY_IF:?}), not {DEPLOY_MAC_IF}"),
            "deploy-mac: `if` reads needs.check-linux, which is not in its needs [\"check-mac\", \"deploy-check\"]"
                .to_owned()
        ]
    );
}

#[test]
fn the_program_is_built_in_both_macos_paths_by_the_same_commands() {
    // Asserts: the hosted macOS job's last four commands are the commands of the test's program,
    // and `release macos-assets` runs the same four with the same arguments in the same order; a
    // hosted job that lost one of them, or gave one another argument, is named from the farm's side.
    let hosted = hosted_commands();
    let tail = &hosted[hosted.len() - COMMANDS.len()..];
    assert_eq!(tail, COMMANDS);
    let shown: Vec<String> = steps("1.2.3", COMMIT, "target/macos-assets")
        .iter()
        .map(Step::shown)
        .collect();
    assert_eq!(
        assets_step_problems(&shown, &hosted, "1.2.3", COMMIT, "target/macos-assets"),
        Vec::<String>::new()
    );
    let without: Vec<String> = hosted[..hosted.len() - 1].to_vec();
    assert_named(
        &assets_step_problems(&shown, &without, "1.2.3", COMMIT, "target/macos-assets"),
        &format!(
            "release macos-assets: runs `cargo xtask package --binary target/aarch64-apple-darwin/release/tierstore-mac-check --also target/aarch64-apple-darwin/release/tierstore-examples-check --licenses target/macos-assets/mac-check-licenses.txt --dir tierstore-mac-check --platform macos-arm64 --commit {COMMIT} --out dist`, which is not one of its commands"
        ),
        "a hosted job without the package of the program",
    );
    let mut changed = hosted.clone();
    let last = changed.len() - 1;
    changed[last] = changed[last].replace(" --dir tierstore-mac-check", "");
    assert_named(
        &assets_step_problems(&shown, &changed, "1.2.3", COMMIT, "target/macos-assets"),
        &format!(
            "release macos-assets: does not run `cargo xtask package --binary target/aarch64-apple-darwin/release/tierstore-mac-check --also target/aarch64-apple-darwin/release/tierstore-examples-check --licenses target/macos-assets/mac-check-licenses.txt --platform macos-arm64 --commit {COMMIT} --out dist`"
        ),
        "a hosted package without the directory",
    );
}

#[test]
fn each_way_of_changing_the_hosted_build_of_the_program_is_named() {
    // Asserts: the hosted macOS job of artifacts.yml, which builds the program after the files of
    // `tierstore`, is named when it lacks the build, the notice or the package of the program or
    // gives one another argument: another package, another binary, an SBOM, no directory (the
    // tarball would unpack over the tierstore tarball's files), or no `--locked`.
    let text = text_of("artifacts.yml");
    let build = "      - name: Build the Mac check\n        run: cargo build --locked --release --target \"$TARGET\" -p tierstore-blackbox --bin tierstore-mac-check --bin tierstore-examples-check\n";
    let package = "cargo xtask package --binary \"target/$TARGET/release/tierstore-mac-check\" --also \"target/$TARGET/release/tierstore-examples-check\" --licenses \"$RUNNER_TEMP/mac-check-licenses.txt\" --dir tierstore-mac-check --platform macos-arm64 --commit \"$GITHUB_SHA\" --out dist";
    let defects: &[(&str, &str, &str)] = &[
        (
            build,
            "",
            "macos-arm64: does not run `cargo build --locked --release --target \"$TARGET\" -p tierstore-blackbox --bin tierstore-mac-check --bin tierstore-examples-check`",
        ),
        (
            " -p tierstore-blackbox --bin tierstore-mac-check",
            " -p tierstore --bin tierstore-mac-check",
            "macos-arm64: does not run `cargo build --locked --release --target \"$TARGET\" -p tierstore-blackbox --bin tierstore-mac-check --bin tierstore-examples-check`",
        ),
        (
            "cargo build --locked --release --target \"$TARGET\" -p tierstore-blackbox",
            "cargo build --release --target \"$TARGET\" -p tierstore-blackbox",
            "macos-arm64: does not run `cargo build --locked --release --target \"$TARGET\" -p tierstore-blackbox",
        ),
        (
            " --bin tierstore-examples-check",
            "",
            "macos-arm64: does not run `cargo build --locked --release --target \"$TARGET\" -p tierstore-blackbox --bin tierstore-mac-check --bin tierstore-examples-check`",
        ),
        (
            " --also \"target/$TARGET/release/tierstore-examples-check\"",
            "",
            "macos-arm64: does not run `cargo xtask package --binary \"target/$TARGET/release/tierstore-mac-check\" --also",
        ),
        (
            " --dir tierstore-mac-check",
            "",
            "macos-arm64: does not run `cargo xtask package --binary \"target/$TARGET/release/tierstore-mac-check\"",
        ),
        (
            package,
            &format!("{package} --sbom crates/tierstore/tierstore_bin.cdx.json"),
            "macos-arm64: does not run `cargo xtask package --binary \"target/$TARGET/release/tierstore-mac-check\"",
        ),
        (
            " --package tierstore-blackbox --out",
            " --package tierstore --out",
            "macos-arm64: does not run `cargo xtask licenses --metadata \"$RUNNER_TEMP/mac-check-metadata.json\" --package tierstore-blackbox",
        ),
    ];
    for (from, to, says) in defects {
        let spoiled = in_job(&text, "macos-arm64", from, to);
        assert_named(
            &artifacts_problems_of(&spoiled),
            says,
            &format!("{from:?} -> {to:?}"),
        );
    }
}

#[test]
fn each_way_of_changing_the_attestation_of_the_program_is_named() {
    // Asserts: `attest` signs the tarball of the program as its own subject and copies its bundle
    // beside it; a missing or renamed attestation, another subject, a missing or another copy and
    // an SBOM attestation of a tarball that has no SBOM are each named.
    let text = text_of("artifacts.yml");
    let id = "      - id: provenance-mac-check-macos-arm64\n";
    let copy = "      - name: Name the bundle of the Mac check\n        env:\n          BUNDLE: ${{ steps.provenance-mac-check-macos-arm64.outputs.bundle-path }}\n        run: cp \"$BUNDLE\" \"dist/tierstore-mac-check-${GITHUB_SHA}-macos-arm64.tar.gz.sigstore.json\"\n";
    let sbom = "      - uses: actions/attest-sbom@c604332985a26aa8cf1bdc465b92731239ec6b9e # v4.1.0\n        with:\n          subject-path: dist/tierstore-mac-check-${{ github.sha }}-macos-arm64.tar.gz\n          sbom-path: dist/tierstore-mac-check-${{ github.sha }}-macos-arm64.cdx.json\n";
    let defects: &[(&str, String, &str)] = &[
        (
            "id: provenance-mac-check-macos-arm64\n",
            "id: provenance-mac-check\n".to_owned(),
            "attest: no provenance attestation `provenance-mac-check-macos-arm64` of dist/tierstore-mac-check-${{ github.sha }}-macos-arm64.tar.gz alone",
        ),
        (
            "subject-path: dist/tierstore-mac-check-${{ github.sha }}-macos-arm64.tar.gz\n",
            "subject-path: dist/tierstore-${{ github.sha }}-macos-arm64.tar.gz\n".to_owned(),
            "attest: no provenance attestation `provenance-mac-check-macos-arm64` of dist/tierstore-mac-check-${{ github.sha }}-macos-arm64.tar.gz alone",
        ),
        (
            copy,
            String::new(),
            "attest: does not run `cp \"$BUNDLE\" \"dist/tierstore-mac-check-${GITHUB_SHA}-macos-arm64.tar.gz.sigstore.json\"`",
        ),
        (
            "run: cp \"$BUNDLE\" \"dist/tierstore-mac-check-${GITHUB_SHA}-macos-arm64.tar.gz.sigstore.json\"",
            "run: cp \"$BUNDLE\" \"dist/tierstore-${GITHUB_SHA}-macos-arm64.tar.gz.sigstore.json\""
                .to_owned(),
            "attest: the bundle of `provenance-mac-check-macos-arm64` is not copied as `cp \"$BUNDLE\" \"dist/tierstore-mac-check-${GITHUB_SHA}-macos-arm64.tar.gz.sigstore.json\"`",
        ),
        (
            id,
            format!("{sbom}{id}"),
            "attest: attests an SBOM of the Mac check, which has none",
        ),
    ];
    for (from, to, says) in defects {
        let spoiled = in_job(&text, "attest", from, to);
        assert_named(
            &artifacts_problems_of(&spoiled),
            says,
            &format!("{from:?} -> {to:?}"),
        );
    }
    // The release's own verify job takes the file with the other assets, so nothing in it changes.
    assert_eq!(
        release_problems_of(&text_of("release.yml")),
        Vec::<String>::new()
    );
}

#[test]
fn the_args_run_is_the_one_the_verb_documents() {
    // Asserts: the lint's command is the verb's name with its flags, each value read from
    // a variable of the step's `env`, and the stop is buck2's own `kill`.
    assert!(
        ARGS_RUN.starts_with("cargo xtask release mac-check-args --check \"$CHECK\" --dist dist ")
    );
    for flag in [
        "--repository \"$GITHUB_REPOSITORY\"",
        "--tag \"$TAG\"",
        "--commit \"$COMMIT\"",
        "--macos-properties \"$MACOS_PROPERTIES\"",
        "--loopback-properties \"$LOOPBACK_PROPERTIES\"",
        "--mount-properties \"$MOUNT_PROPERTIES\"",
        "--output \"$GITHUB_OUTPUT\"",
    ] {
        assert!(ARGS_RUN.contains(flag), "{flag}");
    }
    assert_eq!(KILL_RUN, "\"$RUNNER_TEMP/bin/buck2\" kill");
}
