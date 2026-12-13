//! The names under the put root: which directories are put directories, which lead to one, where a
//! file is, and what a file's name says (a `.part` name, a `.part` name that declares the SHA-256
//! its committed name must have, or a committed name).
//!
//! A put directory is what the put directory of Linux takes as one ([`PutDir`]): a directory whose
//! path under the root, with a `/` after it, is at or under one of the configured prefixes, of at
//! most 32 components, each a name of the put directory ([`check_component`]). A file directly in
//! one, whose key (its path under the root) fits a key, is ingested; nothing else is.

use std::path::{Component, Path};

use crate::TreeDigest;
use crate::server::treefs::{PutDir, check_component};

/// The ending of a name that is not committed.
const PART: &str = ".part";

/// What comes before the hex of a declared digest in a `.part` name.
const DIGEST_MARK: &str = ".sha256-";

/// A file of a put directory: the directory and the file's name.
pub(super) type FileId = (PutDir, String);

/// Whether `name` may be one component of a key: a name of the put directory (1 to 255 bytes, not
/// `.` or `..`, and no `/`, NUL, white space or control character).
pub(super) fn is_component(name: &str) -> bool {
    check_component(name).is_ok()
}

/// The key of the file `name` of `dir`: its path under the root.
pub(super) fn key_of((dir, name): &FileId) -> String {
    format!("{}/{name}", dir.as_str())
}

/// The prefixes the put directories under a root are at or under: what the file of the node names,
/// each names joined by `/` and ending in `/` (checked at its load).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Layout {
    prefixes: Vec<String>,
}

impl Layout {
    /// The layout of `prefixes`.
    pub(super) fn new(prefixes: &[String]) -> Self {
        Self {
            prefixes: prefixes.to_vec(),
        }
    }

    /// The text of the path `rel` under the root, its components joined by `/` (empty for the root
    /// itself); none when a component is `..`, the root of the file system, or not a name.
    fn text(rel: &Path) -> Option<String> {
        let mut parts = Vec::new();
        for component in rel.components() {
            let Component::Normal(name) = component else {
                return None;
            };
            parts.push(name.to_str().filter(|name| is_component(name))?);
        }
        Some(parts.join("/"))
    }

    /// Whether some prefix is under the directory of the text `text`: `text` leads to a prefix.
    fn leads_to_prefix(&self, text: &str) -> bool {
        let below = format!("{text}/");
        self.prefixes
            .iter()
            .any(|prefix| prefix.len() > below.len() && prefix.starts_with(&below))
    }

    /// The put directory at `rel` under the root, if it is one.
    pub(super) fn dir(&self, rel: &Path) -> Option<PutDir> {
        let text = Self::text(rel)?;
        PutDir::new(&text, &self.prefixes).ok()
    }

    /// Whether the directory `rel` is watched and walked: the root, a directory that leads to a
    /// prefix, or a put directory.
    pub(super) fn watched(&self, rel: &Path) -> bool {
        let Some(text) = Self::text(rel) else {
            return false;
        };
        text.is_empty() || self.leads_to_prefix(&text) || PutDir::new(&text, &self.prefixes).is_ok()
    }

    /// The file at `rel` under the root, if it is a name directly in a put directory whose key
    /// fits a key.
    pub(super) fn file(&self, rel: &Path) -> Option<FileId> {
        let dir = self.dir(rel.parent()?)?;
        let name = rel.file_name()?.to_str()?;
        (is_component(name) && dir.key(name).is_ok()).then(|| (dir, name.to_owned()))
    }

    /// Whether the put directory `dir` is the directory of a prefix, or leads to one: the ingest
    /// never removes it.
    pub(super) fn holds_prefix(&self, dir: &PutDir) -> bool {
        let below = format!("{}/", dir.as_str());
        self.prefixes
            .iter()
            .any(|prefix| prefix.starts_with(&below))
    }
}

/// What a file's name says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Name {
    /// A `.part` name that declares no digest: never stored.
    Part,
    /// `<name>.sha256-<64 lower-case hex>.part`: the committed `name` must hash to `sha256`.
    Declares {
        /// The committed name the declaration is for.
        name: String,
        /// The SHA-256 its bytes must have.
        sha256: TreeDigest,
    },
    /// A name without `.part`: committed, and stored once its digest is declared.
    Committed,
}

/// The `.part` name that declares that the committed `name` must hash to `sha256`:
/// `<name>.sha256-<64 lower-case hex>.part`, which [`name_of`] reads as [`Name::Declares`].
pub(super) fn marker_of(name: &str, sha256: TreeDigest) -> String {
    format!("{name}{DIGEST_MARK}{sha256}{PART}")
}

/// What the file name `name` says.
pub(super) fn name_of(name: &str) -> Name {
    let Some(stem) = name.strip_suffix(PART) else {
        return Name::Committed;
    };
    let declared = stem.rsplit_once(DIGEST_MARK).and_then(|(base, hex)| {
        let sha256 = TreeDigest::from_hex(hex)?;
        is_component(base).then(|| (base.to_owned(), sha256))
    });
    match declared {
        Some((name, sha256)) if !name.ends_with(PART) => Name::Declares { name, sha256 },
        _ => Name::Part,
    }
}
