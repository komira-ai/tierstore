//! The program's exit status and report, the runtime it runs on and the header's scratch words.

use super::*;

/// Asserts that a run that passed exits 0 and prints nothing, and that one that failed exits 1
/// after a `FAIL` line with its reason.
#[test]
fn a_run_that_passed_exits_0_and_one_that_failed_exits_1_with_its_reason() {
    let mut out = Vec::new();
    assert_eq!(finish(Ok(()), &mut out), 0);
    assert!(out.is_empty());
    assert_eq!(finish(Err("GET k: wrong".to_owned()), &mut out), 1);
    assert_eq!(String::from_utf8(out).unwrap(), "FAIL GET k: wrong\n");
}

/// Asserts that work runs to its end on a runtime that was built and gives its result, and that a
/// runtime that could not be built is reported by that and its cause without running the work.
#[test]
fn work_runs_on_the_runtime_or_the_missing_runtime_is_named() {
    let runtime = tokio::runtime::Builder::new_current_thread().build();
    assert_eq!(in_runtime(runtime, async { Ok(()) }), Ok(()));
    let runtime = tokio::runtime::Builder::new_current_thread().build();
    assert_eq!(
        in_runtime(runtime, async { Err("the work failed".to_owned()) }),
        Err("the work failed".to_owned())
    );
    let missing = in_runtime(
        Err(std::io::Error::other("no threads")),
        std::future::ready(Err("the work ran".to_owned())),
    );
    assert_eq!(missing, Err("the runtime: no threads".to_owned()));
}

/// Asserts the words of the header's scratch line: the device as `major:minor` and the free bytes
/// as a number when they were read, and `unavailable` for each that was not.
#[test]
fn the_scratch_words_name_the_device_and_free_bytes_or_say_unavailable() {
    assert_eq!(
        scratch_words(Some((8, 1)), Some(4096)),
        ("8:1".to_owned(), "4096".to_owned())
    );
    assert_eq!(
        scratch_words(None, None),
        ("unavailable".to_owned(), "unavailable".to_owned())
    );
    assert_eq!(
        scratch_words(None, Some(7)),
        ("unavailable".to_owned(), "7".to_owned())
    );
}
