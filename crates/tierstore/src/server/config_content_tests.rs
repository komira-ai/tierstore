//! `[content_addressed]` in a whole file: the folder and hash a file gives reach the cache, a hash
//! other than `sha256` is refused at load, and the build farm's files, which have no such table,
//! keep the folder `cas/` and SHA-256.

use tierstore_testkit::dir::TestDir;

use crate::server::config::{PerRun, settings_from_text};
use crate::server::config_cache::CacheSettings;
use crate::server::config_testing::DEFAULTS;
use crate::server::config_testing::live_configs::{self, HOST};
use crate::{ContentAddressed, ContentHash};

/// The knobs of a run on the farm's accounts.
const RUN: PerRun = PerRun {
    host: HOST,
    ..DEFAULTS
};

/// A build node's file with nothing but what one needs.
const BUILD_NODE: &str = r#"
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:0"] }

[server]
proxy_id        = "p1"
bucket          = "tier-bucket"
access_key_file = "key"

[local_cache]
path   = "/var/lib/tierstore-cache"
layout = "digest-v1"
budget = "1GiB"

[cold_store]
kind = "memory"

[[policy]]
prefix = "cas/"
cache  = true
"#;

/// [`BUILD_NODE`] with `more` after it.
fn build_node(more: &str) -> String {
    format!("{BUILD_NODE}{more}")
}

/// The build node `text` makes.
fn cache_of(text: &str, run: PerRun) -> CacheSettings {
    settings_from_text(text, run)
        .expect("a file that loads")
        .into_cache()
        .expect("a build node")
}

/// The refusal of `text`, as text.
fn refusal(text: &str) -> String {
    settings_from_text(text, DEFAULTS)
        .expect_err("a refused file")
        .to_string()
}

/// Asserts that a file whose table names the folder `objs/` gives the cache that folder and
/// SHA-256, and that a table that leaves out the hash means SHA-256. Catches a table the loader
/// reads and does not hand to the cache, which would go on naming `cas/l/` keys by their hash.
#[test]
fn a_file_that_names_the_folder_objs_gives_the_cache_that_folder() {
    let objs = ContentAddressed::new("objs/", ContentHash::Sha256).expect("a folder");
    for table in [
        "\n[content_addressed]\nprefix = \"objs/\"\nhash = \"sha256\"\n",
        "\n[content_addressed]\nprefix = \"objs/\"\n",
    ] {
        let node = cache_of(&build_node(table), DEFAULTS);
        assert_eq!(node.cache.content_addressed, objs, "{table}");
    }
}

/// Asserts that a hash other than `sha256` is refused at load, naming the key and not the value,
/// whatever the spelling, and so is a folder the table cannot take. Catches a loader that ignores
/// the hash and goes on checking SHA-256 of objects a client named by another hash.
#[test]
fn a_file_that_names_the_hash_md5_is_refused_at_load() {
    let why = "content_addressed.hash: not a value this key takes (it is not shown); expected \
               \"sha256\"";
    for hash in ["md5", "SHA256", "sha1", ""] {
        let table = format!("\n[content_addressed]\nhash = \"{hash}\"\n");
        assert_eq!(refusal(&build_node(&table)), why, "{hash}");
    }
    let table = "\n[content_addressed]\nprefix = \"objs\"\n";
    assert_eq!(
        refusal(&build_node(table)),
        "content_addressed.prefix: the prefix \"objs\" does not end in \"/\""
    );
}

/// Asserts that each of the build farm's files, none of which has the table, loads with the folder
/// `cas/` and SHA-256: the keys its clients wrote are read as before.
#[test]
fn the_farms_files_without_the_table_keep_the_folder_cas_and_sha256() {
    let dir = TestDir::under(std::env::temp_dir(), "cas-live-mac");
    live_configs::write_keys(dir.path(), &live_configs::MAC_KEYS);
    let node = cache_of(&live_configs::mac_on(dir.path()), RUN);
    assert_eq!(node.cache.content_addressed, ContentAddressed::default());
    assert_eq!(node.cache.content_addressed.objects(), "cas/l/");
    let node = cache_of(&build_node(""), DEFAULTS);
    assert_eq!(node.cache.content_addressed, ContentAddressed::default());
}

/// The same of the Linux node's file, which loads only where its FUSE front is built.
#[cfg(target_os = "linux")]
#[test]
fn the_linux_farm_file_without_the_table_keeps_the_folder_cas_and_sha256() {
    let dir = TestDir::under(std::env::temp_dir(), "cas-live-linux");
    live_configs::write_keys(dir.path(), &live_configs::LINUX_KEYS);
    let node = cache_of(&live_configs::linux_on(dir.path()), RUN);
    assert_eq!(node.cache.content_addressed, ContentAddressed::default());
}
