//! The case of the pin index against the model of a node (`model.rs`): it passes against a node
//! whose front verifies an entry, and fails, saying what failed, against one that does not.

use super::super::model::Model;
use super::super::{Case, Outcome, Params, run};
use super::{BLOB, BLOB_SHA256, BLOB_SHA512, MISSING_SHA256, MISSING_SHA512, WRONG_SHA512};
use crate::rig::{FrontPut, Rig as _};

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
    model.front_refuses = Some(("pins/", 403, "AccessDenied"));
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
    model.front_refuses = Some(("cas/l/", 403, "AccessDenied"));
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

/// Catches a front that refuses every entry 409 with a code other than the check's: only 409
/// `PinNotVerified` is the check's refusal, so the wrong entries are failures too.
#[tokio::test]
async fn the_pin_index_case_fails_a_front_that_refuses_with_another_conflict() {
    let mut model = Model::healthy();
    model.front_refuses = Some(("pins/", 409, "Conflict"));
    let out = against(&mut model).await;
    let right = format!("pins/sha512/{BLOB_SHA512}");
    assert_eq!(
        out.failures,
        [
            "a wrong pin was refused 409 Conflict, not 409 PinNotVerified".to_owned(),
            "an entry for a missing blob was refused 409 Conflict, not 409 PinNotVerified"
                .to_owned(),
            "the entry of the right pin was refused: 409 Conflict".to_owned(),
            "the same entry again was refused: 409 Conflict".to_owned(),
            format!("the entry of the right pin does not read back: 404 NoSuchKey: {right}"),
        ]
    );
}

/// Catches a node whose entry of the right pin holds another value: both writes of the right
/// value are refused 412, and the entry reads back the value it held, which the case names.
#[tokio::test]
async fn the_pin_index_case_fails_an_entry_that_reads_back_another_value() {
    let mut model = Model::healthy();
    model.pins_unchecked = true;
    let right = format!("pins/sha512/{BLOB_SHA512}");
    let held = model
        .front_put(&right, MISSING_SHA256.as_bytes().to_vec())
        .await;
    assert_eq!(held, Ok(FrontPut::Stored));
    model.pins_unchecked = false;
    let out = against(&mut model).await;
    assert_eq!(
        out.failures,
        [
            "the entry of the right pin was refused: 412 PreconditionFailed".to_owned(),
            "the same entry again was refused: 412 PreconditionFailed".to_owned(),
            format!("the entry reads back {MISSING_SHA256:?}, not the blob's SHA-256"),
        ]
    );
}

/// Asserts the model's front: the entry of the right pin is refused 409 when its value is not the
/// blob's SHA-256, a key outside `pins/` is create-only (a second write is 412), and a repeat of
/// an entry's own value is stored.
#[tokio::test]
async fn the_model_front_verifies_the_value_and_keeps_other_keys_create_only() {
    let mut model = Model::healthy();
    let blob = format!("cas/l/{BLOB_SHA256}");
    let right = format!("pins/sha512/{BLOB_SHA512}");
    let refused = |status: u16, code: &str| {
        Ok(FrontPut::Refused {
            status,
            code: code.to_owned(),
        })
    };
    assert_eq!(
        model.front_put(&blob, BLOB.to_vec()).await,
        Ok(FrontPut::Stored)
    );
    assert_eq!(
        model.front_put(&blob, BLOB.to_vec()).await,
        refused(412, "PreconditionFailed")
    );
    assert_eq!(
        model
            .front_put(&right, MISSING_SHA256.as_bytes().to_vec())
            .await,
        refused(409, "PinNotVerified")
    );
    for _ in 0..2 {
        assert_eq!(
            model
                .front_put(&right, BLOB_SHA256.as_bytes().to_vec())
                .await,
            Ok(FrontPut::Stored)
        );
    }
}
