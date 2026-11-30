//! The params of a hook and its steps as hostkeeper runs them, against the model Mac of the
//! check's tests.

use std::path::Path;
use std::time::Duration;

use super::*;
use crate::mac::model::Model;

/// Asserts the params file of an update: hostkeeper's two keys and the manifest's three, each a
/// quoted TOML string, which `tierstore update-hook` parses back.
#[test]
fn the_params_are_hostkeepers_and_the_manifests() {
    let text = params(Path::new("/scratch/release"), "0.3.230");
    assert_eq!(
        text,
        "\"updater.staged_release\" = \"/scratch/release\"\n\
         \"updater.target_version\" = \"0.3.230\"\n\
         config_file = \"/usr/local/tierstore/etc/tierstore.toml\"\n\
         service_manager = \"launchd\"\n\
         launchd_label = \"tierstore\"\n"
    );
    let table: toml::Table = text.parse().unwrap();
    assert_eq!(table.len(), 5);
}

/// Asserts that a path with a quote or a backslash is escaped, so the file still parses to it.
#[test]
fn a_path_that_needs_escaping_is_escaped() {
    let text = params(Path::new("/scratch/a \"b\" \\c"), "1.2.3");
    let table: toml::Table = text.parse().unwrap();
    assert_eq!(
        table["updater.staged_release"].as_str(),
        Some("/scratch/a \"b\" \\c")
    );
}

fn step<'a>(staged: Option<&'a Path>) -> Step<'a> {
    Step {
        program: "/x/tierstore",
        verb: "update-hook",
        step: "verify",
        staged,
        params: Path::new("/scratch/p"),
    }
}

/// Asserts the command line of a step (the staged release after the step for `prepare`, then
/// `--params`) and that a step that exits 0 gives the last line of its output that is not blank.
#[test]
fn a_step_that_exits_0_gives_its_report() {
    let mut mac = Model::healthy();
    mac.script(
        "update-hook verify",
        0,
        "a line\n{\"class\":\"release\"}\n\n",
    );
    assert_eq!(
        run(&mut mac, &step(None)).unwrap(),
        "{\"class\":\"release\"}"
    );
    mac.script("update-hook verify", 0, "");
    assert_eq!(run(&mut mac, &step(Some(Path::new("/s")))).unwrap(), "");
    assert_eq!(
        mac.ran_of("/x/tierstore"),
        [
            "/x/tierstore update-hook verify --params /scratch/p",
            "/x/tierstore update-hook verify /s --params /scratch/p",
        ]
    );
}

/// Asserts that a deferred step is run again after the wait its report names, or 5 s when it
/// names none or is not JSON, and that the deferrals end at the bound with the last report.
#[test]
fn a_deferred_step_is_run_again_until_the_bound() {
    let mut mac = Model::healthy();
    mac.script("update-hook verify", 75, "{\"retry_after_secs\":7}");
    mac.script("update-hook verify", 75, "not json");
    mac.script("update-hook verify", 0, "{\"done\":true}");
    let began = mac.now();
    assert_eq!(run(&mut mac, &step(None)).unwrap(), "{\"done\":true}");
    assert_eq!(mac.now() - began, Duration::from_secs(12));

    let mut mac = Model::healthy();
    mac.defer_forever("update-hook verify", "{\"retry_after_secs\":100}");
    assert_eq!(
        run(&mut mac, &step(None)).unwrap_err(),
        "update-hook verify still deferred after 2500s: {\"retry_after_secs\":100}"
    );
    assert!(mac.now() <= DEFER_WITHIN);
}

/// Asserts that a step that fails is named with its exit status, its report and the last five
/// lines of its standard error, and one a signal ended says so.
#[test]
fn a_failed_step_says_its_status_report_and_errors() {
    let mut mac = Model::healthy();
    mac.script_err(
        "update-hook verify",
        Some(1),
        "{\"reason\":\"not_ready\"}",
        "1\n2\n3\n4\n5\n6\n",
    );
    assert_eq!(
        run(&mut mac, &step(None)).unwrap_err(),
        "update-hook verify exited 1: {\"reason\":\"not_ready\"} (standard error: 2 | 3 | 4 | 5 | 6)"
    );
    mac.script_err("update-hook verify", None, "", "");
    assert_eq!(
        run(&mut mac, &step(None)).unwrap_err(),
        "update-hook verify exited on a signal:  (standard error: )"
    );
}

/// Asserts that a step whose program cannot be started fails naming the step.
#[test]
fn a_step_that_cannot_start_fails() {
    let mut mac = Model::healthy();
    mac.unstartable("/x/tierstore");
    assert_eq!(
        run(&mut mac, &step(None)).unwrap_err(),
        "update-hook verify: /x/tierstore could not be started"
    );
}
