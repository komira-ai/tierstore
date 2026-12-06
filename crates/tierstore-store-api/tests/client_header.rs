//! Proves the header that keys a GET's fair share (deficit round robin across clients, 4.5 and
//! 10.7): `x-ts-client`, and the older `x-ts-job` that deployed peers send, decode to the same
//! client; a GET sends both, so a peer that reads only `x-ts-job` keeps the share; and a GET whose
//! two headers name different clients is refused rather than charged to either.
//!
//! Catches:
//! - `x-ts-client` ignored, so its GET lands in the share of client 0;
//! - `x-ts-job` no longer read, so a deployed peer's GET lands in the share of client 0;
//! - a GET that stops sending `x-ts-job`, which a deployed peer would charge to client 0;
//! - one of two disagreeing headers silently winning;
//! - a malformed `x-ts-client` accepted as client 0, or reported as another header.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use tierstore_store_api::proto::{GetHeaders, ProtoError};

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
        .collect()
}

fn decode(list: &[(&str, &str)]) -> Result<GetHeaders, ProtoError> {
    GetHeaders::decode(&pairs(list))
}

#[test]
fn a_get_with_x_ts_client_is_charged_to_that_client() {
    let client = decode(&[("x-ts-client", "42")]).unwrap();
    let older = decode(&[("x-ts-job", "42")]).unwrap();
    let nobody = decode(&[]).unwrap();
    assert_eq!(client, older);
    assert_ne!(client, nobody);
}

#[test]
fn a_get_with_only_x_ts_job_gets_the_same_share_as_one_with_x_ts_client() {
    for n in ["0", "1", "42", "18446744073709551615"] {
        assert_eq!(
            decode(&[("x-ts-job", n)]).unwrap(),
            decode(&[("x-ts-client", n)]).unwrap(),
            "{n}"
        );
    }
}

#[test]
fn a_get_with_both_headers_naming_one_client_is_that_client() {
    let both = decode(&[("x-ts-client", "42"), ("x-ts-job", "42")]).unwrap();
    assert_eq!(both, decode(&[("x-ts-client", "42")]).unwrap());
    // The same number spelled differently is the same client.
    let spelled = decode(&[("x-ts-client", "42"), ("x-ts-job", "042")]).unwrap();
    assert_eq!(spelled, both);
}

#[test]
fn a_get_whose_two_headers_name_different_clients_is_refused() {
    for list in [
        [("x-ts-client", "1"), ("x-ts-job", "2")],
        [("x-ts-job", "2"), ("x-ts-client", "1")],
        [("x-ts-client", "0"), ("x-ts-job", "1")],
    ] {
        let why = decode(&list).unwrap_err();
        assert_eq!(
            why.to_string(),
            "headers x-ts-client and x-ts-job name different clients",
            "{list:?}"
        );
    }
}

#[test]
fn a_malformed_x_ts_client_is_named() {
    for value in ["-1", "x", "", "18446744073709551616"] {
        assert_eq!(
            decode(&[("x-ts-client", value)]),
            Err(ProtoError::BadHeader("x-ts-client")),
            "{value:?}"
        );
        // Malformed is reported before any disagreement with the older header.
        assert_eq!(
            decode(&[("x-ts-client", value), ("x-ts-job", "3")]),
            Err(ProtoError::BadHeader("x-ts-client")),
            "{value:?}"
        );
    }
}

#[test]
fn a_get_sends_its_client_in_both_headers() {
    let list = decode(&[("x-ts-client", "42")]).unwrap().encode();
    assert!(
        list.contains(&("x-ts-client".to_owned(), "42".to_owned())),
        "{list:?}"
    );
    assert!(
        list.contains(&("x-ts-job".to_owned(), "42".to_owned())),
        "{list:?}"
    );
}
