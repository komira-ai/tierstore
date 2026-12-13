//! The node's id (`docs/design/write-behind-ownership.md` 4.4 and 13; slice C2): generated at the
//! first start of a node whose outbox has a `state_prefix`, kept in `<outbox.path>/node`, and read
//! from there at every start after. It is the `node` of the claim objects the node writes, the name
//! `earlier` lists it by, and the directory of its report under `<state_prefix>nodes/`. It is
//! never read from the configuration: `outbox.node` is not a key.
//!
//! The file holds the id, 32 lowercase hexadecimal digits (128 bits drawn from the operating
//! system's randomness), and a newline. It is written once, whole and durably
//! ([`super::files::LaneFiles::write_node`]): a crash leaves no file or the whole one. A file that
//! is there and does not hold an id refuses the start, naming it: a new id would orphan the
//! node's claims and its report, so the operator decides.

use std::fmt;
use std::io;

use super::files::LaneFiles;

/// The digits of an id.
const DIGITS: usize = 32;

/// A node's id: [`DIGITS`] lowercase hexadecimal digits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NodeId(String);

/// Why the node's id cannot be read or made.
#[derive(Debug, thiserror::Error)]
pub(crate) enum NodeIdError {
    /// The file system failed a read or a write of the file.
    #[error("the node's id, the file node in the outbox directory: {0}")]
    Io(#[from] io::Error),
    /// The file is there and does not hold an id.
    #[error(
        "the node's id, the file node in the outbox directory, does not read: it holds {0:?}, not 32 lowercase hexadecimal digits and a newline; the node's claims and report are named by it, so it is not made again"
    )]
    Unreadable(String),
}

impl NodeId {
    /// The id the bytes of the file hold.
    fn parse(bytes: &[u8]) -> Result<Self, NodeIdError> {
        let text = String::from_utf8_lossy(bytes);
        let id = text.strip_suffix('\n').unwrap_or(&text);
        let digits = id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if id.len() != DIGITS || !digits {
            return Err(NodeIdError::Unreadable(text.chars().take(64).collect()));
        }
        Ok(Self(id.to_owned()))
    }

    /// The id kept in the outbox directory of `files`, made there if there is none.
    ///
    /// # Errors
    /// [`NodeIdError::Io`] when the file cannot be read or written; [`NodeIdError::Unreadable`]
    /// when it is there and holds no id.
    pub(crate) fn kept_in(files: &dyn LaneFiles) -> Result<Self, NodeIdError> {
        if let Some(id) = Self::read_in(files)? {
            return Ok(id);
        }
        let id = Self(crate::lease::new_nonce());
        files.write_node(format!("{id}\n").as_bytes())?;
        tracing::info!("tierstore: outbox: this node's id is {id}, kept in its outbox directory");
        Ok(id)
    }

    /// The id kept in the outbox directory of `files`, if there is one; nothing is made.
    ///
    /// # Errors
    /// As [`NodeId::kept_in`].
    pub(crate) fn read_in(files: &dyn LaneFiles) -> Result<Option<Self>, NodeIdError> {
        files
            .read_node()?
            .map(|bytes| Self::parse(&bytes))
            .transpose()
    }

    /// The id, as the claim objects and the report name it.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
#[path = "node_id_tests.rs"]
mod tests;
