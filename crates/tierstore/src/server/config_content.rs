//! `[content_addressed]`: the folder of the objects tierstore names by the hash of their bytes, and
//! the hash (`crate::ContentAddressed`). Every shape of node takes the table: the S3 front checks a
//! pin index entry against the object `<prefix>l/<hex>`, and a build node's cache, mount provider
//! and file system read manifests and files from the folder.
//!
//! ```toml
//! [content_addressed]
//! prefix = "cas/"
//! hash   = "sha256"
//! ```
//!
//! Both keys may be left out, and the table too: a file without it means `cas/` and `sha256`, what
//! every release before the table did, and a start from such a file says so once on stderr, after
//! its start line ([`say_default_note`]); `--check-config` and a start refused before it serves do
//! not, since they say nothing of a file that is fine. A
//! release before the table warns of it as a table it does not know and ignores it, so a file
//! that gives the default starts there as here.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;

use crate::server::config::{ConfigError, Settings, invalid};
use crate::{ContentAddressed, ContentHash, DEFAULT_CONTENT_PREFIX};

/// The name of the table.
const TABLE: &str = "content_addressed";

/// The line a start from a file without the table says on stderr.
pub(in crate::server) const DEFAULT_NOTE: &str = "tierstore: the file has no [content_addressed] table: the objects named by their hash are under \"cas/l/\" and the hash is sha256, the defaults";

/// `[content_addressed]`.
#[derive(Debug, Default, Deserialize)]
pub(in crate::server) struct ContentAddressedTable {
    /// The folder, ending in `/` (default `cas/`).
    #[serde(default)]
    pub prefix: Option<String>,
    /// The hash that names the objects (default and only value `sha256`).
    #[serde(default)]
    pub hash: Option<String>,
}

/// What the table `table` stands for: the defaults for each key it leaves out, and for no table.
///
/// # Errors
/// A prefix [`ContentAddressed::new`] refuses, or a hash other than `sha256`.
pub(in crate::server) fn check_content_addressed(
    table: Option<&ContentAddressedTable>,
) -> Result<ContentAddressed, ConfigError> {
    let Some(table) = table else {
        return Ok(ContentAddressed::default());
    };
    let hash = match table.hash.as_deref() {
        None => ContentHash::Sha256,
        Some(name) => ContentHash::from_name(name).ok_or_else(|| {
            let why = "not a value this key takes (it is not shown); expected \"sha256\"";
            invalid(&format!("{TABLE}.hash"), why)
        })?,
    };
    let prefix = table.prefix.as_deref().unwrap_or(DEFAULT_CONTENT_PREFIX);
    ContentAddressed::new(prefix, hash)
        .map_err(|why| invalid(&format!("{TABLE}.prefix"), why.to_string()))
}

/// The folder and hash the text of a file names, as a start of it reads them: for a part of the
/// binary that reads a node's file for a few of its keys (the update hook's mount check).
///
/// # Errors
/// What [`check_content_addressed`] refuses, or text that is not TOML, or a table or key of the
/// wrong type, as text.
pub(in crate::server) fn content_addressed_of(text: &str) -> Result<ContentAddressed, String> {
    #[derive(Deserialize)]
    struct Part {
        #[serde(default)]
        content_addressed: Option<ContentAddressedTable>,
    }
    let part: Part = toml::from_str(text).map_err(|why| {
        let why = why.message().to_owned();
        format!("{TABLE}: {why}")
    })?;
    check_content_addressed(part.content_addressed.as_ref()).map_err(|why| why.to_string())
}

/// Whether the text of a file has the table: a start from a file without it says so once
/// ([`hold_default_note`]).
pub(in crate::server) fn has_table(text: &str) -> bool {
    toml::from_str::<toml::Table>(text).is_ok_and(|table| table.contains_key(TABLE))
}

/// Whether a start from a file without the table has not said so yet: held when the start reads
/// the file ([`DefaultNote::hold`]), said by its first start line ([`DefaultNote::say`]).
#[derive(Debug, Default)]
pub(in crate::server) struct DefaultNote(AtomicBool);

impl DefaultNote {
    /// Keeps, for the start line, that the file of this start has no table (`has_table` false).
    /// A start that is refused, or waits, before it serves says nothing of it: its stderr is the
    /// refusal alone, as `--check-config` says it.
    pub(in crate::server) fn hold(&self, has_table: bool) {
        self.0.store(!has_table, Ordering::SeqCst);
    }

    /// Says on stderr, once, after the start line of a start from a file without the table, that
    /// the defaults are taken; nothing for a file with it, and nothing the second time.
    pub(in crate::server) fn say(&self) {
        if self.0.swap(false, Ordering::SeqCst) {
            tracing::warn!("{DEFAULT_NOTE}");
        }
    }
}

/// The note of this process: one start a process.
static PROCESS_NOTE: DefaultNote = DefaultNote(AtomicBool::new(false));

/// [`DefaultNote::hold`] of this process's start.
pub(in crate::server) fn hold_default_note(has_table: bool) {
    PROCESS_NOTE.hold(has_table);
}

/// [`DefaultNote::say`] of this process's start, at its start line.
pub(in crate::server) fn say_default_note() {
    PROCESS_NOTE.say();
}

impl Settings {
    /// These settings with `content` as the folder and hash of every part that reads or checks
    /// objects named by their hash: the S3 front, and a build node's cache.
    pub(in crate::server) fn with_content_addressed(mut self, content: ContentAddressed) -> Self {
        match &mut self {
            Settings::Storage(cli) => cli.content_addressed = content,
            Settings::Cache(cache) => {
                cache.cache.content_addressed = content.clone();
                cache.front.content_addressed = content;
            }
            Settings::Combined(node) => {
                node.cache.config.content_addressed = content.clone();
                node.node.content_addressed = content;
            }
            Settings::Cold(cold) => cold.front.content_addressed = content,
        }
        self
    }
}
