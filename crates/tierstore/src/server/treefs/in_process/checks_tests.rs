//! The refusals of the checks of a put and a placement id, each by its words.

use std::path::Path;

use super::{Refusal, check_put};

/// Asserts that a put is refused for a key that is not usable (empty, or of more than 1024 bytes)
/// or is reserved, and for a path that is not absolute, with the words of each; and that an
/// absolute path under a usable key, of 1024 bytes included, passes.
#[test]
fn a_put_is_refused_for_its_key_and_for_a_relative_path() {
    let staged = Path::new("/stage/one");
    assert_eq!(check_put("", staged), Err(Refusal::Key));
    assert_eq!(check_put(&"k".repeat(1025), staged), Err(Refusal::Key));
    assert_eq!(check_put(&"k".repeat(1024), staged), Ok(()));
    assert_eq!(check_put("_journal/x", staged), Err(Refusal::Reserved));
    assert_eq!(check_put("cas/b/k", Path::new("rel")), Err(Refusal::Path));
    assert_eq!(check_put("cas/b/k", staged), Ok(()));
    let words: Vec<String> = [
        Refusal::Digest,
        Refusal::Key,
        Refusal::Reserved,
        Refusal::Path,
        Refusal::Placement,
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    assert_eq!(
        words,
        [
            "not a sha256 digest",
            "not a usable key",
            "reserved key",
            "not an absolute path",
            "not a placement id",
        ]
    );
}
