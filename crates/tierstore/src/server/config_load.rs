//! Reading a file of settings: the text of a configuration file turned into [`Settings`]
//! ([`settings_from_text`], [`from_text`], [`load`]), the message for a flag that is no longer
//! one ([`removed`], [`keys_for_flags`]). Moved here from `server/config.rs` unchanged, which
//! re-exports the names, so that the file stays under the limit of AGENTS.md R12.

use std::path::Path;

#[path = "config_content.rs"]
pub(super) mod content;
#[path = "config_facts.rs"]
pub(super) mod facts;

use super::cli::Cli;
use super::config::{ConfigError, File, KEYS, PerRun, Settings, invalid, settings};
use super::config_syntax::{find_secret, syntax};
use super::config_unknown::{announce_unknown_keys, unknown_key_warnings};

/// The settings of the TOML `text`, with the knobs of this run.
///
/// # Errors
/// A [`ConfigError`]: text that is not a file of this format.
pub(super) fn settings_from_text(text: &str, per_run: PerRun) -> Result<Settings, ConfigError> {
    settings_with_host(text, per_run, None)
}

/// The settings of the TOML `text`, with the knobs of this run and the host id of the facts file
/// that `server.proxy_id_from_facts` names, if that was read.
fn settings_with_host(
    text: &str,
    per_run: PerRun,
    host: Option<&str>,
) -> Result<Settings, ConfigError> {
    let table: toml::Table = toml::from_str(text).map_err(|e| syntax(text, &e))?;
    find_secret("", &table)?;
    let file: File = toml::from_str(text).map_err(|e| syntax(text, &e))?;
    settings(file, per_run, host)
}

/// The settings of a storage-node file.
///
/// # Errors
/// A [`ConfigError`]: text that is not a file of this format, or is a cache node's.
pub(super) fn from_text(text: &str, per_run: PerRun) -> Result<Cli, ConfigError> {
    match settings_from_text(text, per_run)? {
        Settings::Storage(cli) => Ok(*cli),
        Settings::Cache(_) => {
            let why =
                "is the file of a cache node, which these settings of a storage node cannot hold";
            Err(invalid("local_cache", why))
        }
        Settings::Combined(_) => {
            let why = "is in a file with [hot_store] too, which these settings of a storage node cannot hold";
            Err(invalid("local_cache", why))
        }
        Settings::Cold(_) => {
            let why = "is needed: a file with [cold_store] alone is a node over the cold tier, which these settings of a storage node cannot hold";
            Err(invalid("hot_store", why))
        }
    }
}

impl Cli {
    /// The settings of a storage node's configuration file, given as its text, with the knobs of
    /// the run at their defaults. Nothing is read of the files it names.
    ///
    /// # Errors
    /// The refusal of a file that is not one of this format, or is the file of a cache node.
    pub fn from_config_text(text: &str) -> Result<Self, ConfigError> {
        from_text(text, PerRun::default())
    }

    /// What the loader says of a configuration file of any shape (a storage node's, a cache
    /// node's, ...), given as its text, with the knobs of the run at their defaults: the refusal a
    /// start makes of the file before it reads anything else, or else the warning a start prints
    /// for each key the file has that this release does not know, in the order a start prints
    /// them (`tierstore: config key server.new_knob is not known to this release and is ignored`),
    /// none for a file it knows all of. Nothing is read of the files it names, so the checks of
    /// `--check-config` that read them (the key files, the TLS files) and those of the relations
    /// between keys (the water marks, the heartbeat) are not made: the runner of the TOML blocks
    /// of the documentation (crates/tierstore-docs) calls it on files whose key files are not
    /// there.
    ///
    /// # Errors
    /// The refusal of a file that is not one of this format, as a start gives it.
    pub fn check_config_text(text: &str) -> Result<Vec<String>, ConfigError> {
        settings_from_text(text, PerRun::default())?;
        // The loader read the text as a table already, so this reading cannot fail.
        let table = toml::from_str::<toml::Table>(text).unwrap_or_default();
        Ok(unknown_key_warnings(&table))
    }
}

/// What a flag that is no longer one is refused with: the key of the file that holds what it
/// held, or none if `flag` (without `--`) was never one of the data path's.
pub(super) fn removed(flag: &str) -> Option<String> {
    let instead = match flag {
        "listen" => {
            "declare an [[interface]] with type = \"s3\" and params port or addresses".to_owned()
        }
        "oci-listen" => {
            "declare an [[interface]] with type = \"oci\" and params port or addresses".to_owned()
        }
        "print-config" => {
            return Some(
                "--print-config was removed: there are no flags to print a file for; write the file (docs/configuration.md)"
                    .to_owned(),
            );
        }
        other => {
            let (_, keys) = KEYS.iter().find(|(name, _)| *name == other)?;
            let of = if other.starts_with("oci-") {
                " of an oci interface"
            } else {
                ""
            };
            format!("set {}{of}", keys.join(", "))
        }
    };
    Some(format!(
        "--{flag} was removed: the file given with --config holds it; {instead}"
    ))
}

/// The settings of the file at `path`, with the knobs of this run. When the file gives
/// `server.proxy_id_from_facts`, the facts file it names is read here, once. The settings carry
/// the SHA-256 of the bytes read, which `/metricz` shows (`tierstore_config_info`).
///
/// # Errors
/// A [`ConfigError`] that names the file: it cannot be read, or is not a file of this format.
pub(super) fn load(path: &Path, per_run: PerRun) -> Result<Settings, ConfigError> {
    load_noting(path, per_run).map(|(settings, _)| settings)
}

/// What [`load`] gives, and whether the file has the `[content_addressed]` table, which a start
/// from a file without it says on stderr (`content::hold_default_note`).
///
/// # Errors
/// What [`load`] refuses.
pub(super) fn load_noting(path: &Path, per_run: PerRun) -> Result<(Settings, bool), ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(source) => {
            let path = path.to_owned();
            return Err(ConfigError::Read { path, source });
        }
    };
    let in_file = |source| ConfigError::In {
        path: path.to_owned(),
        source: Box::new(source),
    };
    let host = match facts::facts_path(&text) {
        Some(facts) => Some(facts::read_host_id(&facts).map_err(in_file)?),
        None => None,
    };
    let settings = settings_with_host(&text, per_run, host.as_deref()).map_err(in_file)?;
    announce_unknown_keys(&text);
    let settings = settings.read_from(super::build_info::config_sha256(&text));
    Ok((settings, content::has_table(&text)))
}

/// `message` with the name of each flag in it replaced by the key that stands for it in the
/// file, so that a refusal in a start from a file speaks of the keys the operator wrote.
pub(super) fn keys_for_flags(message: &str) -> String {
    let mut names: Vec<(&str, &str)> = KEYS
        .iter()
        .filter_map(|(flag, keys)| keys.first().map(|key| (*flag, *key)))
        .collect();
    names.sort_by_key(|(flag, _)| std::cmp::Reverse(flag.len()));
    let mut text = message.to_owned();
    for (flag, key) in names {
        text = text.replace(&format!("--{flag}"), key);
    }
    text
}

impl Settings {
    /// These settings, read from a file whose SHA-256 is `sha256`: the front of every shape shows
    /// it in `/metricz` (`tierstore_config_info`).
    pub(super) fn read_from(mut self, sha256: String) -> Settings {
        let slot = match &mut self {
            Settings::Storage(cli) => &mut cli.config_sha256,
            Settings::Cache(cache) => &mut cache.front.config_sha256,
            Settings::Combined(combined) => &mut combined.node.config_sha256,
            Settings::Cold(cold) => &mut cold.front.config_sha256,
        };
        *slot = Some(sha256);
        self
    }
}

#[cfg(test)]
#[path = "config_load_tests.rs"]
mod tests;
