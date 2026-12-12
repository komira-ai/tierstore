//! The claim object (`docs/design/write-behind-ownership.md` 4.4; `docs/stored-formats.md`): one
//! per claimable prefix, `<state_prefix>claims/<sha256 of the prefix>` in the upstream, written
//! only when the generation changes.
//!
//! It is JSON, `format` 1: `prefix`, `generation`, `node` (the name of the node that holds the
//! claim), `peer` (its peer address: empty until slice C4 of the design adds the peer channel) and
//! `earlier` (the earlier claimants: slice C2 fills it; this release writes it empty and carries
//! the list it read forward unchanged). A reader keeps every field it does not know and writes it
//! again, at the top level and inside `earlier`, so a later release's fields live through a write
//! of this one. A field is added without a new `format`; an object of another `format` does not
//! read, and is never written over.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

/// The format this release writes and reads.
pub(crate) const FORMAT: u64 = 1;

/// The key of the claim object of `prefix` under `state_prefix`.
pub(crate) fn claim_key(state_prefix: &str, prefix: &str) -> String {
    let digest = Sha256::digest(prefix.as_bytes());
    format!("{state_prefix}claims/{}", hex::encode(digest))
}

/// A claim object, as it is written and read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ClaimObject {
    /// The format of the object.
    pub(crate) format: u64,
    /// The claimable prefix it is the claim of.
    pub(crate) prefix: String,
    /// The generation of the claim: at least 1.
    pub(crate) generation: u64,
    /// The name of the node that holds it.
    pub(crate) node: String,
    /// The peer address of that node: empty in this release.
    #[serde(default)]
    pub(crate) peer: String,
    /// The earlier claimants, as read: carried forward unchanged.
    #[serde(default)]
    pub(crate) earlier: Vec<Value>,
    /// The fields of a later release, which this one keeps and writes again.
    #[serde(flatten)]
    pub(crate) extra: Map<String, Value>,
}

/// Why the bytes of a claim object are not a claim this release judges.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Unreadable {
    /// They are not the JSON of a claim object.
    #[error("it is not the JSON of a claim object: {0}")]
    Json(String),
    /// It is of another format.
    #[error("it is of format {0}, and this release reads format 1")]
    Format(u64),
    /// It is the claim of another prefix.
    #[error("it is the claim of {0:?}")]
    Prefix(String),
}

impl ClaimObject {
    /// The claim object `bytes` hold, checked to be the claim of `prefix` in this release's
    /// format.
    pub(crate) fn read(bytes: &[u8], prefix: &str) -> Result<Self, Unreadable> {
        if !super::CLAIMS {
            return Err(Unreadable::Prefix(prefix.to_owned()));
        }
        let object: Self =
            serde_json::from_slice(bytes).map_err(|why| Unreadable::Json(why.to_string()))?;
        if object.format != FORMAT {
            return Err(Unreadable::Format(object.format));
        }
        if object.prefix != prefix {
            return Err(Unreadable::Prefix(object.prefix));
        }
        Ok(object)
    }

    /// The claim of `prefix` at `generation` by the node `node`, over the object `stored` it
    /// replaces, if one is: its earlier claimants and the fields this release does not know are
    /// kept.
    pub(crate) fn next(stored: Option<Self>, prefix: &str, generation: u64, node: &str) -> Self {
        let (earlier, extra) = stored.map_or_else(Default::default, |s| (s.earlier, s.extra));
        Self {
            format: FORMAT,
            prefix: prefix.to_owned(),
            generation,
            node: node.to_owned(),
            peer: String::new(),
            earlier,
            extra,
        }
    }

    /// The bytes of the object.
    pub(crate) fn bytes(&self) -> Vec<u8> {
        // A struct of strings, numbers and JSON values always serialises.
        serde_json::to_vec(self).unwrap_or_default()
    }
}
