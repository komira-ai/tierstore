//! The hostkeeper manifest as the update check reads it.

use super::*;

use crate::mac::update::model::{V0_3_203, V0_3_212, V0_3_224, V0_3_244};

fn text(value: &str) -> Param {
    Param::Text(value.to_owned())
}

/// The manifest of 0.3.244 with `from` written as `to`.
fn changed(from: &str, to: &str) -> Result<Manifest, String> {
    assert!(V0_3_244.contains(from), "{from}");
    Manifest::parse(&V0_3_244.replace(from, to))
}

/// Asserts that the manifest of each release the red runs name is read: the hook's command, the
/// bound of each of its steps, the deadline, the ceiling, the retries and every param, and that
/// only 0.3.203's names `fs_launchd_label`, the job of the two-process layout that the update
/// of a switched Mac must not touch.
#[test]
fn the_manifest_of_each_release_is_read() {
    for (version, json) in [
        ("0.3.203", V0_3_203),
        ("0.3.212", V0_3_212),
        ("0.3.224", V0_3_224),
        ("0.3.244", V0_3_244),
    ] {
        let manifest = Manifest::parse(json).unwrap();
        assert_eq!(
            manifest.command,
            [
                "/Library/Application Support/tierstore/bin/tierstore",
                "update-hook"
            ],
            "{version}"
        );
        let bounds = [
            (Step::Prepare, 0),
            (Step::Cutover, 4000),
            (Step::Verify, 1000),
            (Step::Rollback, 1500),
            (Step::Cleanup, 1300),
        ];
        for (step, secs) in bounds {
            assert_eq!(manifest.timeout_secs(step), secs, "{version} {step:?}");
        }
        assert_eq!(manifest.verify_deadline_secs, 2500, "{version}");
        assert_eq!(manifest.promotion_ceiling_secs, 3600, "{version}");
        assert_eq!(manifest.cleanup_retries, 3, "{version}");
        let mut params = BTreeMap::from([
            (
                "config_file".to_owned(),
                text("/usr/local/tierstore/etc/tierstore.toml"),
            ),
            ("service_manager".to_owned(), text("launchd")),
            ("launchd_label".to_owned(), text("tierstore")),
        ]);
        if version == "0.3.203" {
            params.insert("fs_launchd_label".to_owned(), text("tierstore-fs"));
        }
        assert_eq!(manifest.params, params, "{version}");
    }
}

/// Asserts that the name of each step is its word on the hook's command line.
#[test]
fn a_step_is_named_by_its_word_on_the_command_line() {
    let names: Vec<&str> = [
        Step::Prepare,
        Step::Cutover,
        Step::Verify,
        Step::Rollback,
        Step::Cleanup,
    ]
    .into_iter()
    .map(Step::name)
    .collect();
    assert_eq!(
        names,
        ["prepare", "cutover", "verify", "rollback", "cleanup"]
    );
}

/// Asserts that a member the check needs, missing or of the wrong kind, is refused naming it: the
/// command (missing, empty, or holding what is not text), the bound of a step, the verify deadline
/// and the promotion ceiling; that a manifest with no retries has the default 3 and one with
/// retries that are not a whole number of `u32` is refused; and that a text that is not JSON is
/// refused as the reader says.
#[test]
fn a_member_that_is_missing_is_refused_naming_it() {
    assert_eq!(
        changed("\"command\": [", "\"commandx\": [").unwrap_err(),
        "hook.command is missing"
    );
    let from = "[\n      \"/Library/Application Support/tierstore/bin/tierstore\",\n      \"update-hook\"\n    ]";
    for command in ["[]", "[1]"] {
        assert_eq!(
            changed(from, command).unwrap_err(),
            "hook.command is empty or holds what is not text",
            "{command}"
        );
    }
    assert_eq!(changed(from, "{}").unwrap_err(), "hook.command is missing");
    for step in ["prepare", "cutover", "verify", "rollback", "cleanup"] {
        let key = format!("\"{step}\": \"");
        assert_eq!(
            changed(&key, &format!("\"{step}x\": \"")).unwrap_err(),
            format!("hook.timeoutSecs.{step} is missing or not a whole number"),
            "{step}"
        );
    }
    assert_eq!(
        changed("\"cutover\": \"4000\"", "\"cutover\": \"soon\"").unwrap_err(),
        "hook.timeoutSecs.cutover is missing or not a whole number"
    );
    assert_eq!(
        changed("\"verifyDeadlineSecs\"", "\"verifyDeadline\"").unwrap_err(),
        "hook.verifyDeadlineSecs is missing or not a whole number"
    );
    assert_eq!(
        changed("\"promotionCeilingSecs\"", "\"promotionCeiling\"").unwrap_err(),
        "hook.promotionCeilingSecs is missing or not a whole number"
    );
    assert_eq!(
        changed(
            "\"promotionCeilingSecs\": \"3600\"",
            "\"promotionCeilingSecs\": \"4294967296\""
        )
        .unwrap_err(),
        "hook.promotionCeilingSecs is too large"
    );
    assert_eq!(
        changed("\"cleanupRetries\": 3", "\"cleanupRetriesx\": 3")
            .unwrap()
            .cleanup_retries,
        3
    );
    assert_eq!(
        changed("\"cleanupRetries\": 3", "\"cleanupRetries\": \"7\"")
            .unwrap()
            .cleanup_retries,
        7
    );
    for retries in ["\"x\"", "4294967296", "-1"] {
        assert_eq!(
            changed(
                "\"cleanupRetries\": 3",
                &format!("\"cleanupRetries\": {retries}")
            )
            .unwrap_err(),
            "hook.cleanupRetries is not a whole number",
            "{retries}"
        );
    }
    assert_eq!(Manifest::parse("{").unwrap_err(), "expected '\"' at byte 1");
}

/// Asserts that a param is written to the params file as the TOML value of its own kind: text as a
/// string, an integer as an integer, a flag as a boolean.
#[test]
fn a_param_is_written_as_the_toml_value_of_its_kind() {
    assert_eq!(text("x").to_toml(), toml::Value::String("x".to_owned()));
    assert_eq!(Param::Integer(7).to_toml(), toml::Value::Integer(7));
    assert_eq!(Param::Flag(true).to_toml(), toml::Value::Boolean(true));
}

/// Asserts that a param is text, an integer written as a number or as a string, or a flag, that a
/// manifest with no params has none, and that a param of another kind is refused naming it.
#[test]
fn a_param_is_text_an_integer_or_a_flag() {
    let from = "\"launchd_label\": {\n      \"text\": \"tierstore\"\n    }";
    let label = |to: &str| {
        changed(from, &format!("\"launchd_label\": {to}")).map(|manifest| manifest.params)
    };
    assert_eq!(
        label("{\"integer\": 7}").unwrap()["launchd_label"],
        Param::Integer(7)
    );
    assert_eq!(
        label("{\"integer\": \"8\"}").unwrap()["launchd_label"],
        Param::Integer(8)
    );
    assert_eq!(
        label("{\"flag\": true}").unwrap()["launchd_label"],
        Param::Flag(true)
    );
    for refused in [
        "{\"float\": 1.5}",
        "{\"integer\": true}",
        "{\"integer\": \"18446744073709551615\"}",
        "{}",
    ] {
        assert_eq!(
            label(refused).unwrap_err(),
            "params.launchd_label is not {\"text\": ...}, {\"integer\": ...} or {\"flag\": ...}",
            "{refused}"
        );
    }
    let none = V0_3_244.replace("\"params\"", "\"paramz\"");
    assert!(Manifest::parse(&none).unwrap().params.is_empty());
}
