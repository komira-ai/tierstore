//! `check-mac` of `release.yml` ([`super::checks`], [`super::desired`]): the release's macOS
//! package started on a hosted Mac before `deploy-mac` ships it. The file passes; each way of
//! weakening the job (another runner, other files, another program, the check run before its
//! inputs are there, a right or a secret it does not need) is named; and `deploy-mac` waits for
//! the job and ships only when it succeeded, while the Linux `deploy` does not wait for it.

use super::checks::{MAC_CHECK_RUN, check_problems};
use super::desired::{DEPLOY_IF, DEPLOY_MAC_IF, MAC_CHECK, deploy_problems};
use super::lint::lint;
use super::platforms_tests::{each_named, in_job};
use super::release_build::MAC_CHECK_BUILD;
use super::{text_of, yaml};

fn checks_of(text: &str) -> Vec<String> {
    match yaml::load(text) {
        Ok(doc) => check_problems(&doc),
        Err(e) => vec![e],
    }
}

fn deploy_of(text: &str) -> Vec<String> {
    match yaml::load(text) {
        Ok(doc) => deploy_problems(&doc, text),
        Err(e) => vec![e],
    }
}

/// `(job, text to replace once in it, its replacement, what a problem must say)`.
const JOB_DEFECTS: &[(&str, &str, &str, &str)] = &[
    (
        "check-mac",
        "    runs-on: macos-15\n",
        "    runs-on: macos-14\n",
        "check-mac: runs-on is not macos-15, the hosted macOS runner",
    ),
    (
        "check-mac",
        "    needs: [plan, verify]\n",
        "    needs: [plan]\n",
        "check-mac: needs are not [\"plan\", \"verify\"]",
    ),
    (
        "check-mac",
        "    if: ${{ !cancelled() && !failure() && ",
        "    if: ${{ always() && ",
        "check-mac: `if` is not",
    ),
    (
        "check-mac",
        "          name: release-assets\n",
        "          name: assets-pkg-macos-arm64\n",
        "check-mac: no step downloads the artifact `release-assets` to dist",
    ),
    (
        "check-mac",
        "          path: dist\n",
        "          path: elsewhere\n",
        "check-mac: no step downloads the artifact `release-assets` to dist",
    ),
    (
        "check-mac",
        "--bin tierstore-mac-check\n",
        "--bin tierstore-mac-check --features x\n",
        "check-mac: no step runs `cargo build --locked -p tierstore-blackbox --bin tierstore-mac-check`",
    ),
    (
        "check-mac",
        " --disposable-host",
        "",
        "check-mac: no step runs `sudo ",
    ),
    (
        "check-mac",
        "--node-file crates/tierstore/tests/live_configs/mac-build-node.toml",
        "--node-file packaging/macos/tierstore.toml",
        "check-mac: no step runs `sudo ",
    ),
    (
        "check-mac",
        "      - uses: actions/download-artifact@",
        "      - run: sudo \"$GITHUB_WORKSPACE/target/debug/tierstore-mac-check\" --disposable-host --pkg \"dist/tierstore-${TAG#v}-macos-arm64.pkg\" --version \"${TAG#v}\" --node-file crates/tierstore/tests/live_configs/mac-build-node.toml --scratch \"$RUNNER_TEMP/mac-check\"\n      - uses: actions/download-artifact@",
        "check-mac: the check runs before the release's files are downloaded or the check is built",
    ),
    (
        "check-mac",
        "      contents: read\n",
        "      contents: read\n      id-token: write\n",
        "check-mac: permissions are",
    ),
    (
        "check-mac",
        "      TAG: ${{ needs.plan.outputs.tag }}\n",
        "      TAG: ${{ needs.plan.outputs.tag }}\n      KEY: ${{ secrets.KEY }}\n",
        "check-mac: names secrets.; this job holds no secret",
    ),
    // The program is check-mac's alone, and macOS is still refused to every other job.
    (
        "tap",
        "    runs-on: ubuntu-24.04\n",
        "    runs-on: macos-15\n",
        "tap: runs on macOS; only check-brew, check-install-sh and check-mac may",
    ),
    (
        "formula",
        "      - name: Render Formula",
        "      - run: sudo target/debug/tierstore-mac-check --disposable-host\n      - name: Render Formula",
        "formula: runs `tierstore-mac-check...`, which only check-mac may",
    ),
];

#[test]
fn check_mac_runs_the_release_pkg_on_a_hosted_mac_and_each_weakening_is_named() {
    // Asserts: release.yml's check-mac passes as it is, and each change above (another macOS
    // image, a job it does not wait for, an `if:` without the stop at a failure, the files of
    // another artifact or place, another build or another command line of the check, the check
    // before its inputs, a write right or a secret, the program in another job, macOS for another
    // job) is refused with its message.
    let text = text_of("release.yml");
    assert_eq!(checks_of(&text), Vec::<String>::new());
    each_named("release.yml", checks_of, JOB_DEFECTS);
    let gone = text.replacen("\n  check-mac:\n", "\n  check-macs:\n", 1);
    assert!(
        checks_of(&gone).contains(&"check-mac: there is no such job".to_owned()),
        "{:?}",
        checks_of(&gone)
    );
}

#[test]
fn the_job_runs_the_build_and_the_command_the_lint_lets_through() {
    // Asserts: the two lines the lint names are the ones release.yml runs, so the exception of the
    // build rule and the rule of the job pin the same step.
    let text = text_of("release.yml");
    assert!(text.contains(&format!("        run: {MAC_CHECK_BUILD}\n")));
    assert!(text.contains(&format!("        run: {MAC_CHECK_RUN}\n")));
    assert!(text.contains(&format!("\n  {MAC_CHECK}:\n")));
}

#[test]
fn deploy_mac_ships_only_after_check_mac_succeeded_and_deploy_does_not_wait_for_it() {
    // Asserts: deploy-mac needs check-mac beside deploy-check and its `if:` requires check-mac's
    // success; dropping the need, the clause, or loosening it to "not failed" (a skipped or
    // cancelled check would then let the Macs through) is refused; the Linux deploy waiting for
    // the Mac check is refused; and deploy-mac's `id-token: write` is held under that `if:` alone.
    let text = text_of("release.yml");
    assert_eq!(deploy_of(&text), Vec::<String>::new());
    assert_eq!(
        DEPLOY_MAC_IF,
        format!(
            "{} && needs.check-mac.result == 'success' }}}}",
            DEPLOY_IF.strip_suffix(" }}").expect("an expression")
        )
    );
    let without_need = in_job(
        &text,
        "deploy-mac",
        "    needs: [deploy-check, check-mac]\n",
        "    needs: [deploy-check]\n",
    );
    assert!(
        deploy_of(&without_need).contains(
            &"deploy-mac: needs are [\"deploy-check\"], not [\"check-mac\", \"deploy-check\"]"
                .to_owned()
        ),
        "{:?}",
        deploy_of(&without_need)
    );
    for loose in ["", " && needs.check-mac.result != 'failure'"] {
        let spoiled = in_job(
            &text,
            "deploy-mac",
            " && needs.check-mac.result == 'success' }}",
            &format!("{loose} }}}}"),
        );
        let condition = DEPLOY_MAC_IF.replace(" && needs.check-mac.result == 'success'", loose);
        assert!(
            deploy_of(&spoiled).contains(&format!(
                "deploy-mac: `if` is Some({condition:?}), not {DEPLOY_MAC_IF}"
            )),
            "{loose:?}: {:?}",
            deploy_of(&spoiled)
        );
        assert!(
            lint("release.yml", &spoiled).contains(&format!(
                "job deploy-mac: `id-token: write` needs the exact `if: {DEPLOY_MAC_IF}`"
            )),
            "{loose:?}: {:?}",
            lint("release.yml", &spoiled)
        );
    }
    let linux_waits = in_job(
        &text,
        "deploy",
        "    needs: [deploy-check]\n",
        "    needs: [deploy-check, check-mac]\n",
    );
    assert!(
        deploy_of(&linux_waits).contains(
            &"deploy: needs are [\"check-mac\", \"deploy-check\"], not [\"deploy-check\"]"
                .to_owned()
        ),
        "{:?}",
        deploy_of(&linux_waits)
    );
}
