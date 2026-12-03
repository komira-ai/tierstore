//! The entries of the client's listings of uploads and parts as this crate's (those of objects
//! are in `list.rs`).

use super::unquoted;
use crate::{OpenUpload, UploadedPart};

/// An upload of a listing of the client as one of this crate.
pub(super) fn open_of(upload: objstore_s3::s3::OpenUpload) -> OpenUpload {
    OpenUpload {
        key: upload.key.as_str().to_owned(),
        id: upload.upload_id,
        initiated: upload.initiated_millis,
    }
}

/// A part of a listing of the client as one of this crate: its tag is the `ETag` without quotes,
/// as [`Backend::upload_part`](crate::Backend::upload_part) gives it.
pub(super) fn part_of(part: objstore_s3::s3::StoredPart) -> UploadedPart {
    UploadedPart {
        number: part.number,
        tag: unquoted(&part.etag),
        size: part.size,
        modified: part.modified_millis,
    }
}
