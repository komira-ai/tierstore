//! The stored formats the outbox adds, read from the bytes a release wrote
//! (`docs/stored-formats.md`): the report object and the claim object.

use serde_json::Value;

use super::claims::ClaimObject;
use super::report::Report;

const REPORT: &[u8] =
    include_bytes!("../../../tests/stored_formats/fixtures/outbox_report_v1.json");
const REPORT_NEWER: &[u8] =
    include_bytes!("../../../tests/stored_formats/fixtures/outbox_report_v1_newer.json");
const CLAIM: &[u8] = include_bytes!("../../../tests/stored_formats/fixtures/claim_v1.json");
const CLAIM_EARLIER: &[u8] =
    include_bytes!("../../../tests/stored_formats/fixtures/claim_v1_earlier.json");
const CLAIM_NEWER: &[u8] =
    include_bytes!("../../../tests/stored_formats/fixtures/claim_v1_newer.json");

/// The fixture of the report is a report of format 1 that this release reads, and writes again as
/// exactly the bytes of the fixture.
#[test]
fn an_outbox_report_v1_fixture_reads_and_is_what_this_release_writes() {
    let report: Report = serde_json::from_slice(REPORT).unwrap();
    assert_eq!(serde_json::to_vec(&report).unwrap(), REPORT);
    let value: Value = serde_json::from_slice(REPORT).unwrap();
    assert_eq!(value["format"], 1);
    assert_eq!(value["oldest"][1]["key"], "spill/part-0002");
    assert_eq!(value["lost"][0]["why"], "dropped");
}

/// A report written by a later release, with fields this release does not know (at the top level,
/// among them the `node` a later release adds, and inside an entry of `oldest`, and a reason of loss it has no word for), reads as the report
/// it is: this release keeps the fields of the top level and writes them again, and what it knows
/// of the rest is what it read.
#[test]
fn a_report_with_fields_of_a_later_release_reads() {
    let report: Report = serde_json::from_slice(REPORT_NEWER).unwrap();
    let mut expected: Value = serde_json::from_slice(REPORT_NEWER).unwrap();
    expected["oldest"][0].as_object_mut().unwrap().remove("gen");
    assert_eq!(serde_json::to_value(&report).unwrap(), expected);
    assert_eq!(expected["zz_later"]["claims"], serde_json::json!([1, 2]));
    assert_eq!(expected["lost"][1]["why"], "a_reason_of_a_later_release");
    assert_eq!(
        serde_json::to_value(&report).unwrap()["node"],
        "9f3c1a5e7b2d4086a1c2e3f405162738"
    );
}

/// The fixture of the claim object is a claim of format 1 that this release reads, and writes
/// again as exactly the bytes of the fixture: what `ClaimObject::next` writes over no object.
#[test]
fn a_claim_v1_fixture_reads_and_is_what_this_release_writes() {
    let claim = ClaimObject::read(CLAIM, "tables/t1/").unwrap();
    assert_eq!(claim.bytes(), CLAIM);
    assert_eq!(
        ClaimObject::next(None, "tables/t1/", 3, "node-a", ""),
        claim
    );
}

/// The fixture of a claim over another node's claim is what this release writes over the fixture
/// of the claim: the node it replaces is listed in `earlier` at its generation and peer (slice C2),
/// and it reads and writes again as exactly its bytes.
#[test]
fn a_claim_v1_over_another_nodes_claim_lists_it_in_earlier() {
    let first = ClaimObject::read(CLAIM, "tables/t1/").unwrap();
    let next = ClaimObject::next(Some(first), "tables/t1/", 4, "node-b", "");
    assert_eq!(next.bytes(), CLAIM_EARLIER);
    let read = ClaimObject::read(CLAIM_EARLIER, "tables/t1/").unwrap();
    assert_eq!(read.bytes(), CLAIM_EARLIER);
    assert_eq!(read.earlier_generation("node-a"), Some(3));
}

/// A claim object written by a later release, with a peer address, an earlier claimant and fields
/// this release does not know, reads; a claim this release writes over it keeps every field it
/// does not know, in the object and in the entry of `earlier`, lists the claimant it replaces in
/// `earlier` (slice C2), and writes its own `node`, `generation` and an empty `peer`.
#[test]
fn a_claim_with_fields_of_a_later_release_reads_and_its_fields_live_through_a_write() {
    let claim = ClaimObject::read(CLAIM_NEWER, "tables/t1/").unwrap();
    assert_eq!(serde_json::to_vec(&claim).unwrap(), CLAIM_NEWER);
    let next = ClaimObject::next(Some(claim), "tables/t1/", 5, "node-c", "");
    let mut expected: Value = serde_json::from_slice(CLAIM_NEWER).unwrap();
    expected["generation"] = 5.into();
    expected["node"] = "node-c".into();
    expected["peer"] = "".into();
    expected["earlier"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"generation": 4, "node": "node-b", "peer": "peer-of-node-b"}));
    assert_eq!(
        serde_json::from_slice::<Value>(&next.bytes()).unwrap(),
        expected
    );
}
