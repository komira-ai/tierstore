//! The deploy of `release.yml` ([`super::desired::deploy_problems`]): the file of the repository
//! passes, each way of breaking what it is held to is named, its `deploy-check` waits as the apt
//! install check does and builds what the dispatch builds, every host group (`all-in-one`,
//! `linux-build` once `deploy` set `all-in-one`, and `mac-build`) is sent the one `targets`, by
//! hand and in the deploy, and a job's `if:` reads only the jobs it needs.

use super::checks::APT_IF;
use super::desired::{
    DEPLOY_CHECK_IF, DEPLOY_IF, DEPLOY_LINUX_BUILD_IF, DEPLOY_MAC_IF, FILE, HOST_GROUP,
    LINUX_BUILD_HOST_GROUP, MAC_HOST_GROUP, OUTPUTS, SET_IF, SET_LINUX_BUILD_IF, check_command,
    deploy_command, deploy_problems, desired_problems, unlisted_needs_problems, with_wanted,
    with_wanted_from,
};
use super::hostkeeper::at;
use super::lint::{entries, entry, lint, names};
use super::platforms_tests::in_job;
use super::{text_of, yaml};

/// The problems of the deploy of release.yml in `text`.
pub fn deploy(text: &str) -> Vec<String> {
    deploy_problems(&yaml::load(text).expect("parses"), text)
}

/// `(job, text to replace once in it, its replacement, what a problem must start with)` for the
/// deploy of release.yml.
const DEPLOY_DEFECTS: &[(&str, &str, &str, &str)] = &[
    // The deploy held by a slow or unrelated job: the install checks, the promotion, the lab.
    (
        "deploy-check",
        "    needs: [plan, testing-apt-write, testing-apt-write-2, testing-apt-write-3]\n",
        "    needs: [plan, testing-apt-write, testing-apt-write-2, testing-apt-write-3, check-apt]\n",
        "deploy-check: needs are [\"check-apt\", \"plan\",",
    ),
    (
        "deploy",
        "    needs: [check-linux, deploy-check]\n",
        "    needs: [check-linux, deploy-check, promote-check]\n",
        "deploy: needs are [\"check-linux\", \"deploy-check\", \"promote-check\"], not [\"check-linux\", \"deploy-check\"]",
    ),
    (
        "deploy-mac",
        "    needs: [check-mac, deploy-check]\n",
        "    needs: [check-mac, deploy-check, check-brew]\n",
        "deploy-mac: needs are [\"check-brew\", \"check-mac\", \"deploy-check\"], not [\"check-mac\", \"deploy-check\"]",
    ),
    // The Macs sent the release without the test of the macOS build having passed.
    (
        "deploy-mac",
        "    needs: [check-mac, deploy-check]\n",
        "    needs: [deploy-check]\n",
        "deploy-mac: needs are [\"deploy-check\"], not [\"check-mac\", \"deploy-check\"]",
    ),
    (
        "deploy-mac",
        " && needs.check-mac.result == 'success' }}",
        " }}",
        "deploy-mac: `if` is Some(",
    ),
    (
        "deploy-mac",
        " && needs.check-mac.result == 'success' }}",
        " && needs.check-mac.result != 'failure' }}",
        "deploy-mac: `if` is Some(",
    ),
    // A deploy before the suite lists the release, without the variable, or of another release.
    (
        "deploy-check",
        " && vars.TIERSTORE_SETS_DESIRED == 'true' }}",
        " }}",
        "deploy-check: `if` is Some(",
    ),
    (
        "deploy-check",
        " --skip-superseded",
        "",
        "deploy-check: the step `desired` does not run",
    ),
    (
        "deploy-check",
        "--version \"${TAG#v}\"",
        "--version \"$VERSION\"",
        "deploy-check: the step `desired` does not run",
    ),
    (
        "deploy-check",
        "      TAG: ${{ needs.plan.outputs.tag }}\n",
        "      TAG: v0.0.1\n",
        "deploy-check: env TAG is not ${{ needs.plan.outputs.tag }}",
    ),
    (
        "deploy-check",
        "      contents: read\n",
        "      contents: read\n      id-token: write\n",
        "deploy-check: permissions are",
    ),
    (
        "deploy-check",
        "      set: ${{ steps.desired.outputs.set }}\n",
        "      set: 'true'\n",
        "deploy-check: output set is",
    ),
    // The call: whatever deploy-check said, to another group, with other targets or another pin.
    (
        "deploy",
        " && needs.deploy-check.outputs.set == 'true'",
        "",
        "deploy: `if` is Some(",
    ),
    (
        "deploy-mac",
        "host_group: mac-build",
        "host_group: all-in-one",
        "deploy-mac: with.host_group is Some(\"all-in-one\"), not \"mac-build\"",
    ),
    // The Linux build servers: their own group, the same targets, and only after `deploy`.
    (
        "deploy-linux-build",
        "host_group: linux-build",
        "host_group: all-in-one",
        "deploy-linux-build: with.host_group is Some(\"all-in-one\"), not \"linux-build\"",
    ),
    (
        "deploy-linux-build",
        "targets: ${{ needs.deploy-check.outputs.targets }}",
        "targets: ${{ needs.deploy-check.outputs.targets-linux }}",
        "deploy-linux-build: with.targets is Some(\"${{ needs.deploy-check.outputs.targets-linux }}\")",
    ),
    (
        "deploy-linux-build",
        "    needs: [deploy, deploy-check]\n",
        "    needs: [deploy-check]\n",
        "deploy-linux-build: needs are [\"deploy-check\"], not [\"deploy\", \"deploy-check\"]",
    ),
    (
        "deploy-linux-build",
        "    needs: [deploy, deploy-check]\n",
        "    needs: [deploy-check]\n",
        "deploy-linux-build: `if` reads needs.deploy, which is not in its needs [\"deploy-check\"]",
    ),
    (
        "deploy-linux-build",
        " && needs.deploy.result == 'success' }}",
        " }}",
        "deploy-linux-build: `if` is Some(",
    ),
    // The brief's literal gate, `deploy`'s with `needs.check-linux.result`: never true, since
    // `check-linux` is not among the jobs it needs, so the job would never run.
    (
        "deploy-linux-build",
        "needs.deploy.result == 'success' }}",
        "needs.check-linux.result == 'success' && needs.deploy.result == 'success' }}",
        "deploy-linux-build: `if` reads needs.check-linux, which is not in its needs [\"deploy\", \"deploy-check\"]",
    ),
    (
        "deploy-linux-build",
        "      id-token: write\n",
        "",
        "deploy-linux-build: permissions are",
    ),
    (
        "deploy",
        "targets: ${{ needs.deploy-check.outputs.targets }}",
        "targets: ${{ needs.deploy-check.outputs.targets-mac }}",
        "deploy: with.targets is Some(\"${{ needs.deploy-check.outputs.targets-mac }}\")",
    ),
    (
        "deploy-mac",
        "targets: ${{ needs.deploy-check.outputs.targets }}",
        "targets: ${{ needs.deploy-check.outputs.targets-mac }}",
        "deploy-mac: with.targets is Some(\"${{ needs.deploy-check.outputs.targets-mac }}\")",
    ),
    (
        "deploy-mac",
        "version: ${{ needs.deploy-check.outputs.package-version }}",
        "version: ${{ needs.check.outputs.package-version }}",
        "deploy-mac: with.version is",
    ),
    (
        "deploy",
        "      wait: true\n",
        "      wait: false\n",
        "deploy: with.wait is Some(\"false\"), not \"true\"",
    ),
    (
        "deploy",
        "      audience: tierstore-hostkeeper-desired\n",
        "      audience: tierstore-hostkeeper-release\n",
        "deploy: with.audience is Some(\"tierstore-hostkeeper-release\")",
    ),
    (
        "deploy-mac",
        "komira-ai/hostkeeper/.github/workflows/set-desired.yml@30141591c292d8881ce5bc16c9d0b3ba7fcfdca1",
        "komira-ai/hostkeeper/.github/workflows/set-desired.yml@32a9cc6f8242d0efbc3476391302062ff444dd47",
        "deploy-mac: `uses` is not",
    ),
];

#[test]
fn the_deploy_of_release_yml_sets_the_release_once_the_testing_suite_lists_it() {
    // Catches: the deploy of a release run held by the install checks, the lab or the promotion
    // (what made a failed macOS upload keep the build nodes on the old release for hours), a deploy
    // that starts before the suite lists the release or with the variable off, one that moves the
    // fleet back to a release a newer one superseded, and a call that differs from the one the
    // coordinator's allow-list entry admits for hostkeeper-desired.yml.
    let text = text_of("release.yml");
    assert_eq!(deploy(&text), Vec::<String>::new());
    for (job, replace, with, says) in DEPLOY_DEFECTS {
        let problems = deploy(&in_job(&text, job, replace, with));
        assert!(
            problems.iter().any(|p| p.starts_with(says)),
            "{job}: {replace:?} -> {with:?} must say {says:?}: {problems:?}"
        );
    }
    let tied = text.replacen(
        "  tap:\n    needs: [plan, promote-check, formula]\n",
        "  tap:\n    needs: [plan, promote-check, formula, deploy]\n",
        1,
    );
    assert_eq!(
        deploy(&tied),
        vec!["tap: needs deploy; only the deploy and red wait for it".to_owned()]
    );
    let tied = text.replacen(
        "  check-brew:\n    needs: [plan, formula]\n",
        "  check-brew:\n    needs: [plan, formula, deploy-check]\n",
        1,
    );
    assert_eq!(
        deploy(&tied),
        vec!["check-brew: needs deploy-check; only the deploy and red wait for it".to_owned()]
    );
    let gone = text.replacen("\n  deploy-mac:\n", "\n  deploy-macs:\n", 1);
    assert!(
        deploy(&gone).contains(&format!("deploy-mac: `if` is None, not {DEPLOY_MAC_IF}")),
        "a missing deploy-mac"
    );
    // The release that set all-in-one and mac-build alone, so the Linux build servers, which run
    // every Linux job, kept an older version.
    let gone = text.replacen("\n  deploy-linux-build:\n", "\n  deploy-linux-builds:\n", 1);
    assert!(
        deploy(&gone).contains(&format!(
            "deploy-linux-build: `if` is None, not {DEPLOY_LINUX_BUILD_IF}"
        )),
        "a missing deploy-linux-build"
    );
    // Only the deploy's own jobs wait for `deploy`: a promotion that needed it is named.
    let tied = text.replacen(
        "  tap:\n    needs: [plan, promote-check, formula]\n",
        "  tap:\n    needs: [plan, promote-check, formula, deploy-linux-build]\n",
        1,
    );
    assert_eq!(
        deploy(&tied),
        vec!["tap: needs deploy-linux-build; only the deploy and red wait for it".to_owned()]
    );
}

#[test]
fn a_job_condition_reads_only_the_jobs_it_needs() {
    // Asserts: a job's `if:` that reads `needs.<job>` of a job it does not need is named, with the
    // job, the job read and the needs it has, once per read; a read of a job it needs, and a
    // condition that reads no job, pass.
    // Catches: a deploy gated on a job it does not need, whose result GitHub never gives it, so
    // the condition is never true and the host group is never sent a release.
    let doc = yaml::load(concat!(
        "jobs:\n",
        "  a:\n",
        "    runs-on: x\n",
        "  b:\n",
        "    needs: [a]\n",
        "    if: ${{ needs.a.result == 'success' && needs.c.result == 'success' }}\n",
        "  c:\n",
        "    if: ${{ github.ref == 'refs/heads/main' }}\n",
        "  d:\n",
        "    needs: [a, b]\n",
        "    if: ${{ needs.b.outputs.set-x == 'true' || needs.e_f.result != '' }}\n",
    ))
    .expect("parses");
    let jobs = entries(entry(&doc, "jobs").expect("jobs"));
    assert_eq!(
        unlisted_needs_problems(jobs),
        vec![
            "b: `if` reads needs.c, which is not in its needs [\"a\"]".to_owned(),
            "d: `if` reads needs.e_f, which is not in its needs [\"a\", \"b\"]".to_owned(),
        ]
    );
    for file in [FILE, "release.yml"] {
        let doc = yaml::load(&text_of(file)).expect("yaml");
        let jobs = entries(entry(&doc, "jobs").expect("jobs"));
        assert_eq!(
            unlisted_needs_problems(jobs),
            Vec::<String>::new(),
            "{file}"
        );
    }
}

#[test]
fn the_deploy_check_waits_as_the_apt_install_check_does_and_sets_what_the_dispatch_sets() {
    // Catches: the deploy gate drifting from the install check's (it would start after an attempt
    // that did not land, or not start after one that did), and the deploy and the dispatch
    // building the targets of one release with two floors or two lists of inputs, so the
    // coordinator refuses the second set (`release_exists`).
    assert_eq!(
        DEPLOY_CHECK_IF,
        format!(
            "{} && vars.TIERSTORE_SETS_DESIRED == 'true' }}}}",
            APT_IF.strip_suffix(" }}").expect("an expression")
        )
    );
    assert_eq!(
        deploy_command()
            .replace(" --skip-superseded", "")
            .replace("${TAG#v}", "$VERSION"),
        check_command()
    );
    let by_hand = with_wanted();
    let deployed = with_wanted_from("deploy-check", "all-in-one");
    assert_eq!(by_hand.len(), deployed.len());
    for ((key, hand), (other, deploy)) in by_hand.iter().zip(&deployed) {
        assert_eq!(key, other);
        assert_eq!(hand.replace("needs.check.", "needs.deploy-check."), *deploy);
    }
    let text = text_of("release.yml");
    let spoiled = in_job(
        &text,
        "deploy-linux-build",
        DEPLOY_LINUX_BUILD_IF,
        DEPLOY_IF,
    );
    assert!(
        lint("release.yml", &spoiled).iter().any(|p| p
            == &format!(
                "job deploy-linux-build: `id-token: write` needs the exact `if: {DEPLOY_LINUX_BUILD_IF}`"
            )),
        "deploy-linux-build under deploy's condition"
    );
    assert_eq!(
        DEPLOY_LINUX_BUILD_IF,
        DEPLOY_IF.replace(
            "needs.check-linux.result == 'success'",
            "needs.deploy.result == 'success'"
        )
    );
    assert_eq!(
        SET_LINUX_BUILD_IF,
        format!(
            "{} && needs.set-desired.result == 'success' }}}}",
            SET_IF.strip_suffix(" }}").expect("an expression")
        )
    );
    let spoiled = in_job(
        &text,
        "deploy",
        DEPLOY_IF,
        "${{ github.ref == 'refs/heads/main' }}",
    );
    assert!(
        lint("release.yml", &spoiled)
            .iter()
            .any(|p| p
                == &format!("job deploy: `id-token: write` needs the exact `if: {DEPLOY_IF}`")),
        "deploy under another condition"
    );
}

#[test]
fn every_host_group_is_sent_the_one_targets_the_check_hands_on() {
    // Asserts: the old Linux build nodes' call, the Linux build servers' call and the Macs' call,
    // by hand and in the deploy, each name their own host group and are each held to the same
    // `targets` input, the one output of the check; the check hands on no second
    // targets output; and a Macs' call sent another output is refused by name.
    // Catches: the two calls of one version sent different targets, which the coordinator, keeping
    // one release per version whatever the host group, refuses for the second (`release_exists`),
    // so the Macs (or the Linux nodes) are never set.
    for check in ["check", "deploy-check"] {
        let targets = |group| {
            with_wanted_from(check, group)
                .into_iter()
                .find(|(key, _)| *key == "targets")
                .map(|(_, value)| value)
        };
        let want = format!("${{{{ needs.{check}.outputs.targets }}}}");
        for group in [HOST_GROUP, LINUX_BUILD_HOST_GROUP, MAC_HOST_GROUP] {
            assert_eq!(targets(group), Some(want.clone()), "{check}: {group}");
        }
    }
    assert_eq!(
        [HOST_GROUP, LINUX_BUILD_HOST_GROUP, MAC_HOST_GROUP],
        ["all-in-one", "linux-build", "mac-build"]
    );
    assert_eq!(OUTPUTS, ["set", "package-version", "targets"]);
    for (file, check, linux, linux_build, mac) in [
        (
            FILE,
            "check",
            "set-desired",
            "set-desired-linux-build",
            "set-desired-mac",
        ),
        (
            "release.yml",
            "deploy-check",
            "deploy",
            "deploy-linux-build",
            "deploy-mac",
        ),
    ] {
        let doc = yaml::load(&text_of(file)).expect("yaml");
        let jobs = entry(&doc, "jobs").expect("jobs");
        let sent = |job: &str| {
            entry(jobs, job)
                .and_then(|j| at(j, &["with", "targets"]))
                .map(str::to_owned)
        };
        assert_eq!(
            sent(linux),
            Some(format!("${{{{ needs.{check}.outputs.targets }}}}")),
            "{file}"
        );
        assert_eq!(sent(linux), sent(mac), "{file}");
        assert_eq!(sent(linux), sent(linux_build), "{file}");
        let group = |job: &str| {
            entry(jobs, job)
                .and_then(|j| at(j, &["with", "host_group"]))
                .map(str::to_owned)
        };
        assert_eq!(
            [group(linux), group(linux_build), group(mac)],
            [HOST_GROUP, LINUX_BUILD_HOST_GROUP, MAC_HOST_GROUP].map(|g| Some(g.to_owned())),
            "{file}"
        );
        let outputs = names(entry(jobs, check).and_then(|j| entry(j, "outputs")));
        assert!(
            !outputs.iter().any(|o| o.starts_with("targets-")),
            "{file}: {outputs:?}"
        );
    }
    let spoiled = in_job(
        &text_of(FILE),
        "set-desired-mac",
        "targets: ${{ needs.check.outputs.targets }}",
        "targets: ${{ needs.check.outputs.package-version }}",
    );
    assert_eq!(
        desired_problems(&spoiled),
        vec![
            "set-desired-mac: with.targets is Some(\"${{ needs.check.outputs.package-version }}\"), not \"${{ needs.check.outputs.targets }}\"".to_owned()
        ]
    );
}
