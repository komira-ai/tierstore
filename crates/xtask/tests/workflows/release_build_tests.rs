//! [`super::release_build`]: release.yml builds and signs none of the files it publishes, and the
//! one build it makes, the program of `check-mac`, is let through by its exact line in that job
//! alone.

use super::lint::release_problems;
use super::platforms_tests::in_job;
use super::release_build::{MAC_CHECK_BUILD, build_problems};
use super::text_of;

#[test]
fn release_yml_builds_only_the_mac_check_and_only_in_check_mac() {
    // Asserts: release.yml as it is has no build problem, its build of the check program among
    // its lines.
    let text = text_of("release.yml");
    assert!(text.contains(&format!("run: {MAC_CHECK_BUILD}\n")));
    assert_eq!(build_problems(&text), Vec::<String>::new());
}

#[test]
fn the_mac_check_build_in_another_job_or_another_build_in_check_mac_is_refused() {
    // Asserts: the exception is the one line in the one job: the same build in another job, a
    // build of another package, binary or profile in check-mac, a release build, and a build
    // chained after the allowed one are each named "builds or signs".
    let text = text_of("release.yml");
    let elsewhere = in_job(
        &text,
        "formula",
        "      - name: Render Formula",
        &format!("      - run: {MAC_CHECK_BUILD}\n      - name: Render Formula"),
    );
    let in_check = |with: &str| in_job(&text, "check-mac", MAC_CHECK_BUILD, with);
    for (what, spoiled) in [
        ("the build in formula", elsewhere),
        (
            "another package",
            in_check("cargo build --locked -p tierstore --bin tierstore-mac-check"),
        ),
        (
            "another binary",
            in_check("cargo build --locked -p tierstore-blackbox --bin tierstore"),
        ),
        (
            "a release build",
            in_check(&format!("{MAC_CHECK_BUILD} --release")),
        ),
        (
            "a second build after it",
            in_check(&format!("{MAC_CHECK_BUILD} && cargo build -p tierstore")),
        ),
        (
            "without the lock",
            in_check("cargo build -p tierstore-blackbox --bin tierstore-mac-check"),
        ),
    ] {
        let problems = build_problems(&spoiled);
        assert_eq!(problems.len(), 1, "{what}: {problems:?}");
        assert!(
            problems[0].ends_with(": release.yml builds or signs"),
            "{what}: {problems:?}"
        );
        assert!(
            release_problems(&spoiled)
                .iter()
                .any(|p| p.ends_with(": release.yml builds or signs")),
            "{what}"
        );
    }
}

#[test]
fn a_job_is_known_only_below_jobs_and_by_a_name_at_its_indent() {
    // Asserts: a `check-mac:` key outside `jobs:` (below a top-level key before or after it, or a
    // key deeper in a job) does not open the job, so the build line after it is still refused; and
    // a comment line that reads like a build is not a build.
    let build = format!("        run: {MAC_CHECK_BUILD}\n");
    let before_jobs = format!("env:\n  check-mac:\n{build}jobs:\n  red:\n    runs-on: x\n");
    assert_eq!(
        build_problems(&before_jobs),
        vec!["line 3: release.yml builds or signs".to_owned()]
    );
    let deeper = format!("jobs:\n  red:\n    check-mac:\n{build}");
    assert_eq!(
        build_problems(&deeper),
        vec!["line 4: release.yml builds or signs".to_owned()]
    );
    let opened = format!("jobs:\n  check-mac:\n{build}  red:\n{build}");
    assert_eq!(
        build_problems(&opened),
        vec!["line 5: release.yml builds or signs".to_owned()]
    );
    let after_jobs = format!("jobs:\n  check-mac:\n{build}env:\n  check-mac:\n{build}");
    assert_eq!(
        build_problems(&after_jobs),
        vec!["line 6: release.yml builds or signs".to_owned()]
    );
    let names = format!("jobs:\n  Check_Mac:\n{build}  :\n{build}");
    assert_eq!(
        build_problems(&names),
        vec![
            "line 3: release.yml builds or signs".to_owned(),
            "line 5: release.yml builds or signs".to_owned()
        ]
    );
    assert_eq!(
        build_problems(&format!("jobs:\n  red:\n    # {MAC_CHECK_BUILD}\n")),
        Vec::<String>::new()
    );
}
