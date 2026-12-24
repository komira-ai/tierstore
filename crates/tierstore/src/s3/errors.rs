//! What a failed call of the client means in the terms of this crate: the error of the call on a
//! key, by the client's error and the store's HTTP status, and the error of a call on an upload.

use objstore_s3::ObjectStoreError;

use crate::Error;

/// The code with which MinIO refuses a write for want of room (with the status 507).
const STORAGE_FULL: &str = "XMinioStorageFull";

/// The codes with which a store refuses a completion for the parts it names.
const INVALID_PART_CODES: [&str; 3] = ["InvalidPart", "InvalidPartOrder", "EntityTooSmall"];

/// What a failed call of the client means in the terms of this crate, for the call on `key`.
pub(super) fn map_error(error: ObjectStoreError, key: &str) -> Error {
    let key = key.to_owned();
    let message = error.to_string();
    match error {
        ObjectStoreError::NotFound(_) => Error::NotFound(key),
        ObjectStoreError::AlreadyExists(_) => Error::AlreadyExists(key),
        ObjectStoreError::Transport(_) => Error::Unavailable(message),
        // No credentials to sign with: nothing was sent, and a later call may find the source
        // answering again. Or an answer past its cap (`objstore-s3`'s `s3/answer.rs`).
        ObjectStoreError::Credentials(_) | ObjectStoreError::AnswerTooLarge { .. } => {
            Error::Unavailable(message)
        }
        // 409 `ConditionalRequestConflict`: another write of the key was in flight when this
        // conditional write arrived (S3 and MinIO both answer it for two writers racing a
        // create-only put). Neither the store's documentation nor its answer says which writer
        // won, so the outcome is unknown (this write may have landed), and the answer is the one
        // the documentation gives for it: try again. A retry gets a 412 if the other writer won,
        // and also if this one did, so a caller reads the key before it believes a 412.
        ObjectStoreError::Service { ref code, .. } if code == "ConditionalRequestConflict" => {
            Error::Unavailable(message)
        }
        // MinIO's code for a drive below its free-space floor. MinIO sends it with 507, which
        // `by_status` reads as full; the code says the same in an answer of another status, such
        // as the 200 of a copy whose error comes in the body after the copy began.
        ObjectStoreError::Service { ref code, .. } if code == STORAGE_FULL => Error::Full(message),
        ObjectStoreError::Service { status, .. } => by_status(status, key, message),
        _ => Error::Other(message),
    }
}

/// What an answer of the store with this HTTP status means.
fn by_status(status: u16, key: String, message: String) -> Error {
    match status {
        412 => Error::PreconditionFailed(key),
        403 => Error::Denied(message),
        507 => Error::Full(message),
        501 => Error::Other(message),
        408 | 429 | 500..=599 => Error::Unavailable(message),
        _ => Error::Other(message),
    }
}

/// What a failed call on the upload `id` of `key` means: an upload the store does not hold is
/// [`Error::NotFound`] with the id, a completion it refuses for its parts is
/// [`Error::InvalidPart`], and anything else is what it is for any call on `key`.
pub(super) fn upload_error(error: ObjectStoreError, key: &str, id: &str) -> Error {
    let code = service_code(&error);
    if code == "NoSuchUpload" {
        return Error::NotFound(id.to_owned());
    }
    if INVALID_PART_CODES.contains(&code) {
        return Error::InvalidPart(error.to_string());
    }
    map_error(error, key)
}

/// The S3 code of an answer of the store that refused, or the empty text for any other error.
pub(super) fn service_code(error: &ObjectStoreError) -> &str {
    match error {
        ObjectStoreError::Service { code, .. } => code.as_str(),
        _ => "",
    }
}
