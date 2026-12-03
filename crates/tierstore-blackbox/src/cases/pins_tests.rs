//! The case of the pin index against the model of a node (`model.rs`): it passes against a node
//! whose front verifies an entry, and fails, saying what failed, against one that does not.

use super::super::model::Model;
use super::super::{Case, Outcome, Params, run};
use super::{BLOB_SHA256, BLOB_SHA512, MISSING_SHA256, MISSING_SHA512, WRONG_SHA512};

async fn against(model: &mut Model) -> Outcome {
    run(Case::PinIndex, model, &Params::defaults()).await
}

/// Asserts that the case passes against a node whose front verifies an entry, noting each answer.
#[tokio::test]
async fn the_pin_index_case_passes_against_a_node_that_verifies() {
    let out = against(&mut Model::healthy()).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert_eq!(
        out.notes,
        [
            "a wrong pin was refused 409 PinNotVerified",
            "an entry for a missing blob was refused 409 PinNotVerified",
            "the entry of the right pin was stored",
            "the same entry again was stored",
            "the entry reads back its value",
        ]
    );
}

/// Catches a front that stores an entry without hashing its blob (the release before the check):
/// the wrong pin and the entry for a missing blob are each stored, and each leaves an entry.
#[tokio::test]
async fn the_pin_index_case_fails_a_front_that_stores_entries_unverified() {
    let mut model = Model::healthy();
    model.pins_unchecked = true;
    let out = against(&mut model).await;
    let wrong = format!("pins/sha512/{WRONG_SHA512}");
    let missing = format!("pins/sha512/{MISSING_SHA512}");
    assert_eq!(
        out.failures,
        [
            "a wrong pin was stored unverified".to_owned(),
            format!("a wrong pin left an entry {wrong} that reads {BLOB_SHA256:?}"),
            "an entry for a missing blob was stored unverified".to_owned(),
            format!(
                "an entry for a missing blob left an entry {missing} that reads {MISSING_SHA256:?}"
            ),
        ]
    );
}

/// Catches a front that refuses every entry, the right one included: the two wrong entries are
/// refused with another code than the check's, the right pin is refused twice, and nothing reads
/// back.
#[tokio::test]
async fn the_pin_index_case_fails_a_front_that_refuses_the_right_pin() {
    let mut model = Model::healthy();
    model.front_refuses = Some("pins/");
    let out = against(&mut model).await;
    let right = format!("pins/sha512/{BLOB_SHA512}");
    assert_eq!(
        out.failures,
        [
            "a wrong pin was refused 403 AccessDenied, not 409 PinNotVerified".to_owned(),
            "an entry for a missing blob was refused 403 AccessDenied, not 409 PinNotVerified"
                .to_owned(),
            "the entry of the right pin was refused: 403 AccessDenied".to_owned(),
            "the same entry again was refused: 403 AccessDenied".to_owned(),
            format!("the entry of the right pin does not read back: 404 NoSuchKey: {right}"),
        ]
    );
}

/// Asserts that a case whose blob the front does not take ends there, naming the refusal, and
/// that a rig that cannot write ends the case with its reason.
#[tokio::test]
async fn the_pin_index_case_ends_when_the_blob_is_not_stored() {
    let mut model = Model::healthy();
    model.front_refuses = Some("cas/l/");
    let out = against(&mut model).await;
    assert_eq!(
        out.failures,
        [format!(
            "the rig: the S3 front refused the blob cas/l/{BLOB_SHA256}: 403 AccessDenied"
        )]
    );
    let mut broken = Model::healthy();
    broken.rig_fails = Some("front_put");
    let out = against(&mut broken).await;
    assert_eq!(out.failures, ["the rig: front_put failed"]);
}
