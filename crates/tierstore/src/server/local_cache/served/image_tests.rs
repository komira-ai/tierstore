//! Why the image of a tree's list could not be opened (`image_error`): a file that could not be
//! read or mapped may pass, a list that is not an image of the tree is read again.

use std::io;

use tierstore_list::{OpenError, TreeListL2};
use tierstore_tree::TreeError;

use super::ServeError;
use super::image::image_error;

/// Asserts that an image file that could not be read is [`ServeError::Image`], with the tree's
/// words.
#[test]
fn an_image_that_could_not_be_read_is_an_image_error_that_may_pass() {
    let error = TreeError::Io {
        what: "read",
        source: io::Error::other("short read"),
    };
    let error = image_error(error);
    assert!(matches!(error, ServeError::Image(_)), "{error:?}");
    assert_eq!(error.to_string(), "the image of the tree: tree image: read");
}

/// Asserts that a list that breaks the format is [`ServeError::List`], naming its fault.
#[test]
fn a_list_that_breaks_the_format_is_a_list_error() {
    let Err(OpenError::Malformed(fault)) = TreeListL2::open_sidecar(Some(vec![0; 8]), &[0; 32])
    else {
        panic!("eight zero bytes are not a list");
    };
    let words = format!("the list of the tree is not its image: tree image: {fault}");
    let error = image_error(TreeError::Malformed(fault));
    assert!(matches!(error, ServeError::List(_)), "{error:?}");
    assert_eq!(error.to_string(), words);
}
