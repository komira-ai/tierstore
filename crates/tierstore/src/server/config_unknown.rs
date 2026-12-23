//! The keys of the configuration file that this release does not know.
//!
//! A release that adds an optional key writes it into files that the release before reads on a
//! downgrade, so a key the reader does not know is not a fault: it is named in one warning and
//! left out, and the node starts. A key it knows, with a value of the wrong type, is still refused
//! (by the typed read of the file), and so is a key whose name says it holds a secret (see
//! `find_secret` in `config.rs`, which looks at every key, known or not).

use std::cell::Cell;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::de::{self, DeserializeOwned, Deserializer, Error as _, Visitor};

use super::config::{File, ServerTable, TierTable};
use super::config_cache::LocalCacheTable;
use super::config_cache::config_volume::VolumeTable;
use super::config_cache::read_path::CacheTable;
use super::config_interface::OciTable;
use super::config_load::content::ContentAddressedTable;
use super::config_policy::Policy;
use super::local_cache::trees::TreesTable;
use super::ops::ack::config_ack::OutboxTable;

/// A deserializer that is asked for a struct and answers with the names of its fields, which is
/// all the derive of `Deserialize` tells a deserializer about it.
struct Probe<'a>(&'a Cell<&'static [&'static str]>);

impl<'de> Deserializer<'de> for Probe<'_> {
    type Error = de::value::Error;

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0.set(fields);
        Err(Self::Error::custom("only the field names were asked for"))
    }

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
        Err(Self::Error::custom("only a struct is probed"))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier
        ignored_any
    }
}

/// The names of the keys that the struct `T` of a table reads, so that a key added to the struct
/// is known without anyone listing it a second time.
pub(super) fn fields_of<T: DeserializeOwned>() -> &'static [&'static str] {
    let fields = Cell::new(&[][..]);
    // The probe always ends in an error: what it found is in the cell.
    let _ = T::deserialize(Probe(&fields));
    fields.get()
}

/// A table read as `T` that refuses a key `T` does not read, as a table with
/// `#[serde(deny_unknown_fields)]` does, where `T` itself, which another file reads too, only
/// warns of one: the sub-tables of the params of an `fs` interface, which, being new, have no
/// older file to keep loading.
#[derive(Clone, Debug)]
pub(super) struct Strict<T>(pub T);

impl<'de, T: DeserializeOwned> Deserialize<'de> for Strict<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let table = toml::Table::deserialize(deserializer)?;
        let known = fields_of::<T>();
        if let Some(key) = table.keys().find(|key| !known.contains(&key.as_str())) {
            return Err(D::Error::unknown_field(key, known));
        }
        T::deserialize(toml::Value::Table(table))
            .map(Strict)
            .map_err(|error| D::Error::custom(error.message()))
    }
}

/// The `table.key` of every key of `value` (a table, or an array of tables) that is not in `known`.
fn unknown_in(path: &str, value: &toml::Value, known: &[&str], found: &mut BTreeSet<String>) {
    let tables: Vec<&toml::Table> = match value {
        toml::Value::Array(items) => items.iter().filter_map(toml::Value::as_table).collect(),
        other => other.as_table().into_iter().collect(),
    };
    for key in tables.iter().flat_map(|table| table.keys()) {
        if !known.contains(&key.as_str()) {
            found.insert(format!("{path}.{key}"));
        }
    }
}

/// The warning for each key of `file` that this release does not know, once for each key and in
/// the order of the names. A key is named by its table and its name (`server.new_knob`), a table
/// of the file's top level by its name; a table that is not known is one key, and what is in it
/// is not looked at. The keys of `[local_cache.outbox]` and `[local_cache.volume]` are named by
/// that table (`local_cache.outbox.new_knob`). The text of a warning never holds a value.
pub(super) fn unknown_key_warnings(file: &toml::Table) -> Vec<String> {
    let mut found = BTreeSet::new();
    let top = fields_of::<File>();
    for (name, value) in file {
        let known: &[&str] = match name.as_str() {
            "server" => fields_of::<ServerTable>(),
            "hot_store" | "cold_store" => fields_of::<TierTable>(),
            "oci" => fields_of::<OciTable>(),
            "local_cache" => {
                // The two tables inside a table whose keys are named too.
                if let Some(outbox) = value.get("outbox") {
                    let known = fields_of::<OutboxTable>();
                    unknown_in("local_cache.outbox", outbox, known, &mut found);
                }
                if let Some(volume) = value.get("volume") {
                    let known = fields_of::<VolumeTable>();
                    unknown_in("local_cache.volume", volume, known, &mut found);
                }
                fields_of::<LocalCacheTable>()
            }
            "trees" => fields_of::<TreesTable>(),
            "cache" => fields_of::<CacheTable>(),
            "content_addressed" => fields_of::<ContentAddressedTable>(),
            "policy" => fields_of::<Policy>(),
            // An `[[interface]]` entry keeps refusing a key it does not have: see `config_interface`.
            "interface" => continue,
            _ => &[],
        };
        if top.contains(&name.as_str()) {
            unknown_in(name, value, known, &mut found);
        } else {
            found.insert(name.clone());
        }
    }
    found
        .into_iter()
        .map(|key| {
            format!("tierstore: config key {key} is not known to this release and is ignored")
        })
        .collect()
}

/// Says on stderr, once for each key, which keys of the file `text` (a file that has been read
/// without a fault) this release does not know.
pub(super) fn announce_unknown_keys(text: &str) {
    let file = toml::from_str::<toml::Table>(text).unwrap_or_default();
    for warning in unknown_key_warnings(&file) {
        tracing::warn!("{warning}");
    }
}

#[cfg(test)]
#[path = "config_unknown_tests.rs"]
mod tests;
