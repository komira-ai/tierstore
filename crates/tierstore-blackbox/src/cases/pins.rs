//! The pin index through the node's S3 front: the node holds a blob, and the front stores an entry
//! `pins/sha512/<hex>` only once it has hashed the blob the entry names to the pin. A wrong pin and
//! an entry for a blob the store does not hold are refused 409 `PinNotVerified` and leave no entry;
//! the right pin is stored and read back; writing it again is answered as stored.
//!
//! The hashes are constants of the blob below, not computed here: the node computes them, so a
//! constant that was wrong would fail the case at the entry that must be stored.

use super::{Outcome, Params};
use crate::rig::{FrontPut, Rig};

/// The blob the case stores, and the hashes of it.
pub(crate) const BLOB: &[u8] = b"the blob of the black-box pin-index case\n";
pub(crate) const BLOB_SHA256: &str =
    "d61a058a16f7c2400d4e1441eb414c50353a3d185e113089e1c26e02064e2907";
pub(crate) const BLOB_SHA512: &str = "0cc1333109f1cfe4bae303274e135f7744ca2ead541d1a6ef17ef8c1554f8dc5a6f99eb11b444fecbe71e93c2536419f88d60bc71238b85e4db963365dbb0c0d";

/// The SHA-512 of other bytes: a pin that is not the blob's.
pub(crate) const WRONG_SHA512: &str = "5035710d035ba13313d304c6ff6ad92d40488d8445d77011207a890babb972eb1e6af80bcbb21fa22042b5a20fce9c167c0513392a73aaa2b7aa8d0b1d8bfd0a";

/// The SHA-256 and SHA-512 of a blob the case never stores.
pub(crate) const MISSING_SHA256: &str =
    "09374834290be47386517b89c5a8ca656de4f2cd7bcd7e9711daa884b9034620";
pub(crate) const MISSING_SHA512: &str = "581c7f9f81ec93b43196d4c009be01dfff119a36535d39c4aad28ce9b56fab052a3eb483c8f535ad11eb8c5f7ac2705c932efe5441b198e6648b2768c4371bcb";

/// The code of the front's refusal of an entry it could not verify.
pub(crate) const NOT_VERIFIED: &str = "PinNotVerified";

pub(super) async fn run<R: Rig>(rig: &mut R, _: &Params, out: &mut Outcome) -> Result<(), String> {
    let blob = format!("cas/l/{BLOB_SHA256}");
    if let FrontPut::Refused { status, code } = rig.front_put(&blob, BLOB.to_vec()).await? {
        return Err(format!(
            "the S3 front refused the blob {blob}: {status} {code}"
        ));
    }
    refused(
        rig,
        out,
        &format!("pins/sha512/{WRONG_SHA512}"),
        BLOB_SHA256,
        "a wrong pin",
    )
    .await?;
    let missing = format!("pins/sha512/{MISSING_SHA512}");
    refused(
        rig,
        out,
        &missing,
        MISSING_SHA256,
        "an entry for a missing blob",
    )
    .await?;
    let right = format!("pins/sha512/{BLOB_SHA512}");
    for write in ["the entry of the right pin", "the same entry again"] {
        match rig
            .front_put(&right, BLOB_SHA256.as_bytes().to_vec())
            .await?
        {
            FrontPut::Stored => out.note(format!("{write} was stored")),
            FrontPut::Refused { status, code } => {
                out.fail(format!("{write} was refused: {status} {code}"));
            }
        }
    }
    match rig.front_read(&right, BLOB_SHA256.len() as u64).await {
        Ok(read) if read == BLOB_SHA256.as_bytes() => out.note("the entry reads back its value"),
        Ok(read) => out.fail(format!(
            "the entry reads back {:?}, not the blob's SHA-256",
            String::from_utf8_lossy(&read)
        )),
        Err(why) => out.fail(format!(
            "the entry of the right pin does not read back: {why}"
        )),
    }
    Ok(())
}

/// Writes the entry `key` with `value`, which the front must refuse as `what`, and reads it back,
/// which must find nothing.
async fn refused<R: Rig>(
    rig: &mut R,
    out: &mut Outcome,
    key: &str,
    value: &str,
    what: &str,
) -> Result<(), String> {
    match rig.front_put(key, value.as_bytes().to_vec()).await? {
        FrontPut::Refused { status: 409, code } if code == NOT_VERIFIED => {
            out.note(format!("{what} was refused 409 {NOT_VERIFIED}"));
        }
        FrontPut::Refused { status, code } => out.fail(format!(
            "{what} was refused {status} {code}, not 409 {NOT_VERIFIED}"
        )),
        FrontPut::Stored => out.fail(format!("{what} was stored unverified")),
    }
    if let Ok(read) = rig.front_read(key, value.len() as u64).await {
        let read = String::from_utf8_lossy(&read).into_owned();
        out.fail(format!("{what} left an entry {key} that reads {read:?}"));
    }
    Ok(())
}

/// Whether the model's front verifies the entry `key` with `value` over the objects it holds: the
/// model knows the one blob of the case and its two hashes, so only the entry of [`BLOB`]'s
/// SHA-512, naming it, verifies, and only while the blob is held.
#[cfg(test)]
#[cfg(test)]
pub(crate) fn verifies(
    key: &str,
    value: &[u8],
    objects: &std::collections::BTreeMap<String, Vec<u8>>,
) -> bool {
    let held = objects.get(&format!("cas/l/{BLOB_SHA256}"));
    key == format!("pins/sha512/{BLOB_SHA512}")
        && value == BLOB_SHA256.as_bytes()
        && held.is_some_and(|bytes| bytes == BLOB)
}

#[cfg(test)]
#[path = "pins_tests.rs"]
mod tests;
