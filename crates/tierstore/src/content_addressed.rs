//! Where tierstore keeps the objects it names by the hash of their bytes, and which hash that is:
//! the `[content_addressed]` table of a node's file (`docs/configuration.md`).
//!
//! The folder is a prefix of keys, `cas/` unless the file names another. Below it:
//!
//! ```text
//! <prefix>l/<hex>    an object whose bytes hash to <hex>: a manifest, or a file's bytes
//! <prefix>l2/<hex>   the cell index of the manifest <prefix>l/<hex>
//! (tierstore_list::sidecar_from_v2)
//! ```
//!
//! `<hex>` is the 64 lowercase hex digits of the hash, which is SHA-256 ([`ContentHash`]; no other
//! hash is taken). A key `<prefix>l/<hex>` is the only kind of key tierstore treats as named by its
//! bytes: the cache checks the bytes it fills against the name, keeps them under the name, and does
//! not ask the store again whether they changed. Every other key, under the folder or not, is an
//! ordinary object, which can change. The ref of a tree a client hands the mount provider is the
//! key of its manifest, `<prefix>l/<hex>`.
//!
//! [`ContentAddressed::default`] is the folder and hash of a file without the table, and the values
//! of [`TREE_LIST_PREFIX`](crate::TREE_LIST_PREFIX), [`tree_list_key`](crate::tree_list_key),
//! [`tree_list_digest`](crate::tree_list_digest) and `tierstore_list::sidecar_key`.

use std::fmt;

use crate::journal::RESERVED_PREFIXES;
use crate::tree_manifest::TreeDigest;

/// The folder of a file without the table.
pub const DEFAULT_CONTENT_PREFIX: &str = "cas/";

/// The folder below the prefix of the objects named by their hash.
const OBJECTS: &str = "l/";

/// The hash that names the objects of the folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContentHash {
    /// SHA-256, written as 64 lowercase hex digits: `sha256` in the file.
    #[default]
    Sha256,
}

impl ContentHash {
    /// The hash a file names `name`; `None` for a name that is not one this release takes.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        (name == "sha256").then_some(Self::Sha256)
    }

    /// The name of the hash in a file.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
        }
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Why a folder is refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ContentPrefixError {
    /// The prefix is empty: the objects named by their hash would be mixed with every other key.
    #[error("the prefix is empty; give a folder such as \"cas/\"")]
    Empty,
    /// The prefix does not end in `/`.
    #[error("the prefix {prefix:?} does not end in \"/\"")]
    NoSlash {
        /// The prefix given.
        prefix: String,
    },
    /// The prefix starts with `/` or has an empty name between two `/`.
    #[error("the prefix {prefix:?} has an empty name: it starts with \"/\" or has \"//\"")]
    EmptyName {
        /// The prefix given.
        prefix: String,
    },
    /// The prefix is under a prefix tierstore keeps for its own objects.
    #[error("the prefix {prefix:?} is under {reserved:?}, which tierstore keeps for itself")]
    Reserved {
        /// The prefix given.
        prefix: String,
        /// The reserved prefix it is under.
        reserved: &'static str,
    },
}

/// The folder of the objects named by their hash, and the hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentAddressed {
    /// The prefix, ending in `/`.
    prefix: String,
    /// `<prefix>l/`: the first part of the key of an object named by its hash.
    objects: String,
    /// The hash.
    hash: ContentHash,
}

impl Default for ContentAddressed {
    /// The folder `cas/` and SHA-256: what a file without the table means.
    fn default() -> Self {
        Self::with_prefix(DEFAULT_CONTENT_PREFIX, ContentHash::Sha256)
    }
}

impl ContentAddressed {
    /// The folder `prefix` and the hash `hash`.
    ///
    /// # Errors
    /// `prefix` is empty, does not end in `/`, starts with `/`, has `//`, or is under a prefix
    /// tierstore keeps for its own objects (`_journal/`, `_tiering/`, `_entries/`).
    pub fn new(prefix: &str, hash: ContentHash) -> Result<Self, ContentPrefixError> {
        if prefix.is_empty() {
            return Err(ContentPrefixError::Empty);
        }
        if !prefix.ends_with('/') {
            return Err(ContentPrefixError::NoSlash {
                prefix: prefix.to_owned(),
            });
        }
        if prefix.starts_with('/') || prefix.contains("//") {
            return Err(ContentPrefixError::EmptyName {
                prefix: prefix.to_owned(),
            });
        }
        if let Some(reserved) = RESERVED_PREFIXES
            .iter()
            .copied()
            .find(|reserved| prefix.starts_with(reserved))
        {
            return Err(ContentPrefixError::Reserved {
                prefix: prefix.to_owned(),
                reserved,
            });
        }
        Ok(Self::with_prefix(prefix, hash))
    }

    /// The value of a prefix already judged.
    fn with_prefix(prefix: &str, hash: ContentHash) -> Self {
        Self {
            prefix: prefix.to_owned(),
            objects: format!("{prefix}{OBJECTS}"),
            hash,
        }
    }

    /// The folder: a prefix of keys ending in `/`.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// The hash.
    #[must_use]
    pub fn hash(&self) -> ContentHash {
        self.hash
    }

    /// The first part of the key of every object named by its hash: `<prefix>l/`.
    #[must_use]
    pub fn objects(&self) -> &str {
        &self.objects
    }

    /// The key of the object whose bytes hash to `hex`: `<prefix>l/<hex>`.
    #[must_use]
    pub fn object_key(&self, hex: &str) -> String {
        format!("{}{hex}", self.objects)
    }

    /// The hex of the hash `key` names when it is `<prefix>l/` and 64 lowercase hex digits; `None`
    /// for every other key, which is an ordinary object.
    #[must_use]
    pub fn named_hash<'a>(&self, key: &'a str) -> Option<&'a str> {
        key.strip_prefix(self.objects.as_str())
            .filter(|hex| TreeDigest::from_hex(hex).is_some())
    }

    /// The key a manifest of these bytes is stored under: `<prefix>l/<hash of the bytes>`.
    #[must_use]
    pub fn manifest_key(&self, bytes: &[u8]) -> String {
        self.object_key(&TreeDigest::of(bytes).to_string())
    }

    /// The digest the key `key` names when it is the key of an object named by its hash; `None`
    /// for any other key.
    #[must_use]
    pub fn digest_of(&self, key: &str) -> Option<TreeDigest> {
        self.named_hash(key).and_then(TreeDigest::from_hex)
    }

    /// The key of the cell index of the manifest whose digest is `digest`: `<prefix>l2/<hex>`.
    #[cfg(feature = "server")]
    #[must_use]
    pub fn cell_index_key(&self, digest: &TreeDigest) -> String {
        tierstore_list::sidecar_key_under(&self.prefix, digest.as_bytes())
    }
}
