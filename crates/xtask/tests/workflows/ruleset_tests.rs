//! The rules of the ruleset of `main` ([`super::ruleset`]): the committed
//! `.github/rulesets/main.json` names exactly the merge queue's required checks, and each rule is
//! shown to refuse its defect by putting it into the committed file and reading the exact problems
//! reported.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::ruleset::{ACTIONS_APP, MAIN, required_checks, ruleset_problems};

/// The text of the committed ruleset.
fn committed() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.github/rulesets/main.json");
    std::fs::read_to_string(path).expect("read .github/rulesets/main.json")
}

/// The committed ruleset with `change` applied to its JSON.
fn changed(change: impl FnOnce(&mut Value)) -> Vec<String> {
    let mut doc: Value = serde_json::from_str(&committed()).expect("JSON");
    change(&mut doc);
    ruleset_problems(&doc.to_string())
}

/// The list of required checks of the committed ruleset's one required status checks rule.
fn checks(doc: &mut Value) -> &mut Vec<Value> {
    doc["rules"]
        .as_array_mut()
        .expect("rules")
        .iter_mut()
        .find(|r| r["type"] == "required_status_checks")
        .expect("the required status checks rule")["parameters"]["required_status_checks"]
        .as_array_mut()
        .expect("its checks")
}

#[test]
fn the_committed_ruleset_names_every_required_check_of_the_merge_queue() {
    // Catches: a required job of ci.yml or beta.yml that the ruleset of main leaves out, or a
    // check the ruleset names that no queue run reports.
    assert_eq!(ruleset_problems(&committed()), Vec::<String>::new());
    assert_eq!(required_checks(), ["beta-linux-arm64", "lint", "test"]);
}

#[test]
fn a_ruleset_that_requires_only_lint_and_test_is_refused() {
    // Catches: a ruleset that names ci.yml's two jobs and not beta.yml's, which would let a pull
    // request whose queue run failed beta-linux-arm64 land on main.
    let problems =
        changed(|doc| checks(doc).retain(|c| c["context"] == "lint" || c["context"] == "test"));
    assert_eq!(
        problems,
        [
            "check \"beta-linux-arm64\" is a required check of the merge queue (merge_queue::REQUIRED) and the ruleset does not name it, so the queue lands a pull request whose run of it failed",
        ]
    );
}

#[test]
fn a_check_no_queue_run_reports_is_refused() {
    // Catches: artifacts.yml's macOS build named as a required check; no queue run runs it, so
    // every queued pull request would wait for it until the queue gives up.
    let problems = changed(|doc| {
        checks(doc).push(json!({"context": "macos-arm64", "integration_id": ACTIONS_APP}));
    });
    assert_eq!(
        problems,
        [
            "check \"macos-arm64\" is not a job of merge_queue::REQUIRED, so no queue run reports it and the queue waits for it until it gives up"
        ]
    );
}

#[test]
fn the_macos_beta_test_named_as_a_required_check_is_refused() {
    // Catches: beta.yml's macOS tests named again as a check of the queue. They run after the
    // merge, on a push to main, and no check of a pull request or of the queue runs on macOS.
    let problems = changed(|doc| {
        checks(doc).push(json!({"context": "beta-macos-arm64", "integration_id": ACTIONS_APP}));
    });
    assert_eq!(
        problems,
        [
            "check \"beta-macos-arm64\" is not a job of merge_queue::REQUIRED, so no queue run reports it and the queue waits for it until it gives up"
        ]
    );
}

#[test]
fn a_check_named_twice_or_of_another_app_is_refused() {
    // Catches: a duplicated check, and a check of another app than GitHub Actions, which a job
    // of a workflow never reports.
    let problems = changed(|doc| {
        checks(doc).push(json!({"context": "lint", "integration_id": ACTIONS_APP}));
    });
    assert_eq!(problems, ["check \"lint\" is named twice"]);
    let problems = changed(|doc| {
        let list = checks(doc);
        for check in list.iter_mut() {
            if check["context"] == "test" {
                check["integration_id"] = json!(1);
            }
        }
    });
    assert_eq!(
        problems,
        ["check \"test\": integration_id is 1, not 15368 (GitHub Actions)"]
    );
    let problems = changed(|doc| {
        let list = checks(doc);
        for check in list.iter_mut() {
            if check["context"] == "lint" {
                check
                    .as_object_mut()
                    .expect("a check")
                    .remove("integration_id");
            }
        }
    });
    assert_eq!(
        problems,
        ["check \"lint\": integration_id is null, not 15368 (GitHub Actions)"]
    );
}

#[test]
fn a_ruleset_that_does_not_hold_main_is_refused() {
    // Catches: a ruleset left in evaluate or disabled, on a tag or on another branch, which
    // requires nothing of a merge into main.
    assert_eq!(
        changed(|doc| doc["enforcement"] = json!("evaluate")),
        [
            "enforcement is \"evaluate\", not \"active\": a ruleset that is not active requires nothing"
        ]
    );
    assert_eq!(
        changed(|doc| doc["target"] = json!("tag")),
        ["target is \"tag\", not \"branch\""]
    );
    assert_eq!(
        changed(|doc| doc["conditions"]["ref_name"]["include"] = json!(["~DEFAULT_BRANCH", MAIN])),
        [
            "conditions.ref_name.include is [\"~DEFAULT_BRANCH\",\"refs/heads/main\"], not [\"refs/heads/main\"]"
        ]
    );
}

#[test]
fn a_ruleset_without_its_merge_queue_or_its_checks_rule_is_refused() {
    // Catches: the merge queue rule dropped, and the required status checks rule dropped or split
    // in two.
    let without = |t: &'static str| {
        changed(move |doc| {
            doc["rules"]
                .as_array_mut()
                .expect("rules")
                .retain(|r| r["type"] != t);
        })
    };
    assert_eq!(without("merge_queue"), ["no merge_queue rule"]);
    assert_eq!(
        without("required_status_checks"),
        [
            "no required_status_checks rule, so the merge queue waits for none of [\"beta-linux-arm64\", \"lint\", \"test\"]"
        ]
    );
    let problems = changed(|doc| {
        let rules = doc["rules"].as_array_mut().expect("rules");
        let again = rules
            .iter()
            .find(|r| r["type"] == "required_status_checks")
            .expect("the rule")
            .clone();
        rules.push(again);
    });
    assert_eq!(problems, ["more than one required_status_checks rule"]);
}

#[test]
fn a_ruleset_with_no_rules_or_that_is_not_json_is_refused() {
    // Catches: a file emptied or broken by a merge, which would set a ruleset that holds nothing:
    // no rules, an empty or absent list of checks, a check with no name, text that is not JSON.
    assert_eq!(
        changed(|doc| doc["rules"] = json!(null)),
        [
            "no merge_queue rule",
            "no required_status_checks rule, so the merge queue waits for none of [\"beta-linux-arm64\", \"lint\", \"test\"]",
        ]
    );
    assert_eq!(
        changed(|doc| {
            let list = checks(doc);
            list.clear();
            list.push(json!({"integration_id": ACTIONS_APP}));
        }),
        [
            "check \"beta-linux-arm64\" is a required check of the merge queue (merge_queue::REQUIRED) and the ruleset does not name it, so the queue lands a pull request whose run of it failed",
            "check \"lint\" is a required check of the merge queue (merge_queue::REQUIRED) and the ruleset does not name it, so the queue lands a pull request whose run of it failed",
            "check \"test\" is a required check of the merge queue (merge_queue::REQUIRED) and the ruleset does not name it, so the queue lands a pull request whose run of it failed",
            "check \"\" is not a job of merge_queue::REQUIRED, so no queue run reports it and the queue waits for it until it gives up",
        ]
    );
    let none_named: Vec<String> = required_checks()
        .iter()
        .map(|c| format!("check {c:?} is a required check of the merge queue (merge_queue::REQUIRED) and the ruleset does not name it, so the queue lands a pull request whose run of it failed"))
        .collect();
    assert_eq!(changed(|doc| checks(doc).clear()), none_named);
    assert_eq!(
        changed(|doc| {
            doc["rules"]
                .as_array_mut()
                .expect("rules")
                .iter_mut()
                .find(|r| r["type"] == "required_status_checks")
                .expect("the rule")
                .as_object_mut()
                .expect("an object")
                .remove("parameters");
        }),
        none_named
    );
    assert_eq!(
        ruleset_problems("{"),
        ["not JSON: EOF while parsing an object at line 1 column 1"]
    );
}
