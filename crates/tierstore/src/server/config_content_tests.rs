//! `[content_addressed]` in a whole file: the folder and hash a file gives reach the cache, a hash
//! other than `sha256` is refused at load, and the build farm's files, which have no such table,
//! keep the folder `cas/` and SHA-256.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use tierstore_testkit::dir::TestDir;
use tracing::Level;
use tracing::subscriber::with_default;

use crate::server::build_info::stderr_log::LineLog;
use crate::server::config::{PerRun, Settings, settings_from_text};
use crate::server::config_cache::CacheSettings;
use crate::server::config_load::content::{
    DEFAULT_NOTE, DefaultNote, content_addressed_of, has_table,
};
use crate::server::config_testing::live_configs::{self, HOST};
use crate::server::config_testing::{DEFAULTS, MINIMAL};
use crate::server::config_unknown::unknown_key_warnings;
use crate::{ContentAddressed, ContentHash};

/// The knobs of a run on the farm's accounts.
const RUN: PerRun = PerRun {
    host: HOST,
    ..DEFAULTS
};

/// A build node's file with nothing but what one needs (its cold store is an S3 store: a build
/// node reads it with ranged GETs).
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
kind             = "s3"
bucket           = "tier-cold"
endpoint         = "http://127.0.0.1:9"
credentials_file = "/k"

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

/// The folder `objs/`.
fn objs() -> ContentAddressed {
    ContentAddressed::new("objs/", ContentHash::Sha256).expect("a folder")
}

/// The table that names the folder `objs/`.
const OBJS_TABLE: &str = "\n[content_addressed]\nprefix = \"objs/\"\n";

/// The settings of `text`.
fn settings_of(text: &str) -> Settings {
    settings_from_text(text, DEFAULTS).expect("a file that loads")
}

/// Asserts that every node with a cache hands the folder of its file to its cache, the part that
/// reads and checks objects named by their hash: a build node's and a storage node with a cache's,
/// and the default folder to the latter when its file has no table; and that a storage node and a
/// node over the cold tier, which have no such part, load a file with the table. Catches a shape
/// whose cache keeps the default folder, and a shape that refuses the table.
#[test]
fn every_node_with_a_cache_takes_the_folder_of_its_file_and_the_others_accept_it() {
    let build = cache_of(&build_node(OBJS_TABLE), DEFAULTS);
    assert_eq!(build.cache.content_addressed, objs());

    let cache = "\n[local_cache]\npath = \"/c\"\nbudget = 1000\n\n[[policy]]\nprefix = \"cas/\"\ncache = true\n";
    let combined = settings_of(&format!("{MINIMAL}{cache}{OBJS_TABLE}"))
        .into_combined()
        .expect("a storage node with a cache");
    assert_eq!(combined.cache.config.content_addressed, objs());
    let plain = settings_of(&format!("{MINIMAL}{cache}"))
        .into_combined()
        .expect("a storage node with a cache");
    assert_eq!(
        plain.cache.config.content_addressed,
        ContentAddressed::default()
    );

    let storage = settings_of(&format!("{MINIMAL}{OBJS_TABLE}")).into_storage();
    assert!(storage.is_some(), "a storage node");
    let cold_only = MINIMAL.replacen("[hot_store]\nkind   = \"memory\"\nbudget = 1000\n", "", 1);
    let cold = settings_of(&format!("{cold_only}{OBJS_TABLE}")).into_cold();
    assert!(cold.is_some(), "a node over the cold tier");
}

/// Asserts what the update hook reads of a node's file: the folder of its table, the default for a
/// file without it, and for a hash other than `sha256`, a table of the wrong type or text that is
/// not TOML, a refusal naming the table.
#[test]
fn the_hook_reads_the_folder_of_a_file_and_refuses_what_a_start_refuses() {
    assert_eq!(content_addressed_of(&build_node(OBJS_TABLE)), Ok(objs()));
    assert_eq!(
        content_addressed_of(&build_node("")),
        Ok(ContentAddressed::default())
    );
    assert_eq!(
        content_addressed_of("[content_addressed]\nhash = \"md5\"\n"),
        Err(
            "content_addressed.hash: not a value this key takes (it is not shown); expected \
             \"sha256\""
                .to_owned()
        )
    );
    assert_eq!(
        content_addressed_of("[content_addressed]\nprefix = \"/\"\n"),
        Err(
            "content_addressed.prefix: the prefix \"/\" has an empty name: it starts with \"/\" \
             or has \"//\""
                .to_owned()
        )
    );
    let wrong = content_addressed_of("content_addressed = 3\n").expect_err("a refusal");
    assert!(wrong.starts_with("content_addressed: "), "{wrong}");
    let broken = content_addressed_of("[content_addressed\n").expect_err("a refusal");
    assert!(broken.starts_with("content_addressed: "), "{broken}");
}

/// A writer whose bytes the test reads back: the operator's stderr.
#[derive(Clone, Default)]
struct Stderr(Arc<Mutex<Vec<u8>>>);

impl Stderr {
    fn text(&self) -> String {
        let bytes = self.0.lock().expect("the buffer is not poisoned").clone();
        String::from_utf8(bytes).expect("the lines are text")
    }
}

impl Write for Stderr {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut held = self.0.lock().expect("the buffer is not poisoned");
        held.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Asserts that a start from a file without the table says, in one line, at its start line, that
/// the defaults are taken, word for word, and only once; that nothing is said before the start
/// line, nor by a start from a file with the table; and that only a file with the table, as TOML,
/// counts as having it.
#[test]
fn a_file_without_the_table_is_said_once_and_a_file_with_it_is_not() {
    assert!(has_table(&build_node(OBJS_TABLE)));
    assert!(has_table("[content_addressed]\n"));
    assert!(!has_table(&build_node("")));
    assert!(!has_table("[content_addressed\n"));
    assert_eq!(
        DEFAULT_NOTE,
        "tierstore: the file has no [content_addressed] table: the objects named by their hash are \
         under \"cas/l/\" and the hash is sha256, the defaults"
    );

    let note = DefaultNote::default();
    let held = Stderr::default();
    with_default(LineLog::new(held.clone(), Level::INFO), || {
        note.hold(false);
    });
    assert_eq!(held.text(), "");
    let without = Stderr::default();
    with_default(LineLog::new(without.clone(), Level::INFO), || {
        note.say();
        note.say();
    });
    assert_eq!(without.text(), format!("{DEFAULT_NOTE}\n"));
    let with = Stderr::default();
    with_default(LineLog::new(with.clone(), Level::INFO), || {
        note.hold(true);
        note.say();
    });
    assert_eq!(with.text(), "");
}

/// Asserts that this release warns of no key of the table it reads, and does warn of a key of the
/// table it does not have, as of any unknown key. Catches a table the loader reads while the start
/// says its keys are ignored.
#[test]
fn the_keys_of_the_table_are_known_and_another_key_of_it_is_not() {
    let file: toml::Table = toml::from_str(&build_node(
        "\n[content_addressed]\nprefix = \"objs/\"\nhash = \"sha256\"\nfolder = \"x/\"\n",
    ))
    .expect("TOML");
    assert_eq!(
        unknown_key_warnings(&file),
        [
            "tierstore: config key content_addressed.folder is not known to this release and is \
          ignored"
        ]
    );
}
