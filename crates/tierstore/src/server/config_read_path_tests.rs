//! The read path of a build node's file: the root and the budget `[cache]` gives, the local
//! cache's without it, a refusal of a cold store not of kind `s3`, and each refusal, which names
//! its key.

use std::path::PathBuf;

use tierstore_testkit::dir::TestDir;

use super::{CacheTable, ReadPath};
use crate::server::boot_source::BootSource;
use crate::server::cache_cli_tests::QUICK;
use crate::server::config::settings_from_text;
use crate::server::config_unknown::{fields_of, unknown_key_warnings};
use crate::server::local_cache::large::testing::{build_node_file, cache_settings};

/// The message of the refusal of the file `text`.
fn refusal(text: &str) -> String {
    match settings_from_text(text, QUICK) {
        Ok(_) => panic!("the file loads"),
        Err(why) => why.to_string(),
    }
}

/// A build node's file under `dir` over an S3 cold store, with `cache` as its `[cache]` table.
fn file(dir: &TestDir, cache: &str) -> String {
    build_node_file(dir.path(), "http://192.0.2.1:9000", cache)
}

/// Asserts that `[cache]` gives its root and its budget, as a budget of its own (not shared with
/// the local cache), and the boot source of the machine.
#[test]
fn a_cache_table_gives_the_root_and_the_budget() {
    let dir = TestDir::under(std::env::temp_dir(), "tsreadpath-keys");
    let settings = cache_settings(&file(&dir, "root = \"/srv/cache\"\nbudget = \"185GiB\""));
    assert_eq!(
        settings.read_path,
        Some(ReadPath {
            root: PathBuf::from("/srv/cache"),
            budget: 185 << 30,
            shared: false,
            boot: BootSource::system(),
        })
    );
    let one = cache_settings(&file(&dir, "root = \"/srv/cache\"\nbudget = \"1B\""));
    assert_eq!(one.read_path.unwrap().budget, 1);
}

/// Asserts that a build node's file without `[cache]`, over an S3 cold store, has the read path of
/// its local cache: `packs-v2/` in `local_cache.path`, and `local_cache.budget` as the one budget
/// the two share.
#[test]
fn a_file_without_the_table_has_the_read_path_of_its_local_cache() {
    let dir = TestDir::under(std::env::temp_dir(), "tsreadpath-none");
    let settings = cache_settings(&file(&dir, ""));
    assert_eq!(
        settings.read_path,
        Some(ReadPath {
            root: dir.path().join("cache"),
            budget: 64 << 20,
            shared: true,
            boot: BootSource::system(),
        })
    );
    assert_eq!(settings.read_path.unwrap().root, settings.cache.path);
}

/// Asserts that a missing root, a relative root, a missing budget and a zero budget are each
/// refused, naming the key.
#[test]
fn a_missing_root_or_zero_budget_is_refused_naming_the_key() {
    let dir = TestDir::under(std::env::temp_dir(), "tsreadpath-refused");
    let cases = [
        ("budget = \"1GiB\"", "cache.root: it is needed"),
        (
            "root = \"srv/cache\"\nbudget = \"1GiB\"",
            "cache.root: must be an absolute path",
        ),
        ("root = \"/srv/cache\"", "cache.budget: it is needed"),
        (
            "root = \"/srv/cache\"\nbudget = \"0B\"",
            "cache.budget: 0 is not between 1 and 18446744073709551615",
        ),
    ];
    for (table, why) in cases {
        assert_eq!(refusal(&file(&dir, table)), why, "{table}");
    }
}

/// The file `text` with its `[cold_store]` table made `body`.
fn with_cold_store(text: &str, body: &str) -> String {
    let start = text.find("[cold_store]").unwrap();
    let end = start + text[start..].find("\n\n").unwrap();
    format!("{}[cold_store]\n{body}{}", &text[..start], &text[end..])
}

/// The refusal of a build node over a cold store of kind `kind`.
fn not_s3(kind: &str) -> String {
    format!(
        "cold_store.kind: a build node reads its cold store with ranged GETs that carry If-Match: \
         it needs kind = \"s3\", not \"{kind}\""
    )
}

/// Asserts that a build node over a cold store of kind `memory` and one of kind `dir` is each
/// refused at load, naming `cold_store.kind` and the kind given, with `[cache]` and without it.
#[test]
fn a_build_node_over_a_cold_store_not_s3_is_refused() {
    let dir = TestDir::under(std::env::temp_dir(), "tsreadpath-shape");
    let root = dir.path().join("cold");
    let dir_body = format!("kind = \"dir\"\npath = \"{}\"", root.display());
    let cases = [
        ("memory", "kind = \"memory\"".to_owned()),
        ("dir", dir_body),
    ];
    for (kind, body) in cases {
        for table in ["", "root = \"/srv/cache\"\nbudget = \"1GiB\""] {
            let text = with_cold_store(&file(&dir, table), &body);
            assert_eq!(
                refusal(&text),
                not_s3(kind),
                "{kind} with [cache] {table:?}"
            );
        }
    }
}

/// Asserts that a build node over a cold store of kind `s3` loads, with and without `[cache]`.
#[test]
fn a_build_node_over_a_cold_store_s3_loads() {
    let dir = TestDir::under(std::env::temp_dir(), "tsreadpath-s3");
    let with = cache_settings(&file(&dir, "root = \"/srv/cache\"\nbudget = \"1GiB\""));
    assert!(with.read_path.is_some());
    assert!(
        with.upstream.spec.starts_with("s3:"),
        "{}",
        with.upstream.spec
    );
    let without = cache_settings(&file(&dir, ""));
    assert!(without.read_path.is_some_and(|read| read.shared));
}

/// Asserts that the table is refused, naming `cache`, in a file that is not a build node's (a
/// storage node's).
#[test]
fn the_table_is_refused_outside_a_build_node() {
    let dir = TestDir::under(std::env::temp_dir(), "tsreadpath-storage");
    let table = "root = \"/srv/cache\"\nbudget = \"1GiB\"";
    let memory = with_cold_store(&file(&dir, table), "kind = \"memory\"");
    let storage = memory.replacen(
        "[local_cache]",
        "[hot_store]\nkind = \"memory\"\n\n[local_cache]",
        1,
    );
    let why = refusal(&storage);
    assert!(
        why.starts_with("cache: the new cache is a build node's"),
        "{why}"
    );
}

/// Asserts that a key of `[cache]` that this release does not know is one warning naming it,
/// and that `root` and `budget` are known.
#[test]
fn an_unknown_key_of_the_table_is_one_warning() {
    let dir = TestDir::under(std::env::temp_dir(), "tsreadpath-unknown");
    let text = file(
        &dir,
        "root = \"/srv/cache\"\nbudget = \"1GiB\"\nshared_socket = \"/s\"",
    );
    let warnings = unknown_key_warnings(&toml::from_str(&text).unwrap());
    assert_eq!(
        warnings,
        ["tierstore: config key cache.shared_socket is not known to this release and is ignored"]
    );
    assert_eq!(cache_settings(&text).read_path.unwrap().budget, 1 << 30);
}

/// Asserts that the page of the configuration names every key of `[cache]` as `cache.<key>`, the
/// keys read from the table's struct, so a key added to it is a key the page must name too.
#[test]
fn the_configuration_page_names_every_key_of_the_table() {
    let page = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/configuration.md"),
    )
    .unwrap();
    let keys = fields_of::<CacheTable>();
    assert_eq!(keys, ["root", "budget"]);
    for key in keys {
        assert!(page.contains(&format!("`cache.{key}`")), "cache.{key}");
    }
}
