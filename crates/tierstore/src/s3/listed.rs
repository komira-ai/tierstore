//! The entries of the client's listings (objects, uploads, parts) as this crate's.

use objstore_s3::s3::StampedObject;

use super::unquoted;
use crate::{Listed, OpenUpload, UploadedPart};

/// An object of a listing of the client as one of this crate.
pub(super) fn listed_of(object: StampedObject) -> Listed {
    Listed {
        key: object.key.as_str().to_owned(),
        size: object.size,
        modified: object.modified_millis,
        tag: unquoted(&object.etag),
    }
}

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
