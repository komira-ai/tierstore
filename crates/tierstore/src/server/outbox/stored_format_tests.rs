//! The stored format the report adds, read from the bytes a release wrote
//! (`docs/stored-formats.md`): the report object.

use serde_json::Value;

use super::report::Report;

const REPORT: &[u8] =
    include_bytes!("../../../tests/stored_formats/fixtures/outbox_report_v1.json");
const REPORT_NEWER: &[u8] =
    include_bytes!("../../../tests/stored_formats/fixtures/outbox_report_v1_newer.json");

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
