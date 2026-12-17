//! The read of a node's `holders` answer.

use super::{Holds, holds_of};

/// An answer as tierstore writes it: a session holder whose tree two sources mount, and a holder of
/// a Prepare's.
const ANSWER: &str = concat!(
    r#"{"ok":true,"in_use":2097152,"holders":["#,
    r#"{"holder":4294967296,"kind":"session","tree":"ab","sources":["#,
    r#"{"path":"mount-provider/61/6a/0","agent":"a","run":"js.held-0","index":0,"attempt":0},"#,
    r#"{"path":"mount-provider/61/6b/0","agent":"a","run":"js.held-1","index":0,"attempt":0}],"#,
    r#""sources_omitted":0,"held_bytes":2097152,"shared_bytes":0,"groups":2,"age_ms":5},"#,
    r#"{"holder":4294967297,"kind":"other","tree":null,"sources":[],"sources_omitted":3,"#,
    r#""held_bytes":0,"shared_bytes":0,"groups":0,"age_ms":1}],"omitted":12,"omitted_bytes":7}"#
);

/// Asserts that the runs of every holder's sources are read, and the top-level count of the
/// holders left out, not a holder's count of its sources left out. Catches a read that stops at
/// the first holder or takes `sources_omitted` for `omitted`.
#[test]
fn the_runs_of_every_holder_and_the_holders_omitted_are_read() {
    assert_eq!(
        holds_of(ANSWER),
        Ok(Holds {
            runs: ["js.held-0", "js.held-1"].map(str::to_owned).into(),
            omitted: 12,
        })
    );
}

/// Asserts that a node that holds nothing has no run held.
#[test]
fn an_empty_list_holds_no_run() {
    let empty = r#"{"ok":true,"in_use":0,"holders":[],"omitted":0,"omitted_bytes":0}"#;
    assert_eq!(holds_of(empty), Ok(Holds::default()));
}

/// Asserts that a refusal, a list cut short and a list with no count of the omitted are errors
/// that quote the answer, not an empty list. Catches a node that answers no list (a release with
/// no `holders` verb, which refuses it) read as one that holds nothing.
#[test]
fn a_refusal_or_a_broken_list_is_an_error_naming_the_answer() {
    let refused = r#"{"ok":false,"error":"unknown request"}"#;
    assert_eq!(
        holds_of(refused),
        Err(format!("the holders answer: {refused}"))
    );
    let cut = r#"{"ok":true,"holders":[{"sources":[{"run":"js.held-0"#;
    assert_eq!(
        holds_of(cut),
        Err(format!("the holders answer has a run with no end: {cut}"))
    );
    let uncounted = r#"{"ok":true,"in_use":0,"holders":[]}"#;
    assert_eq!(
        holds_of(uncounted),
        Err(format!(
            "the holders answer has no count of the omitted: {uncounted}"
        ))
    );
    let wrong = r#"{"ok":true,"holders":[],"omitted":-1}"#;
    assert_eq!(
        holds_of(wrong),
        Err(format!(
            "the holders answer's count of the omitted is no number: {wrong}"
        ))
    );
}
