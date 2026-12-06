//! `local_cache.put_ingest` and `local_cache.put_ingest_prefixes`: left out the root is none, given
//! it is the root (normalised), with the prefixes the file names or, left out, `cas/b/`; and what
//! they are refused for: a relative path, a node that does not take writes, a root that is the
//! cache directory, inside it or around it, a relative cache directory, prefixes the put directory
//! would refuse, prefixes with no root, and either key in a storage node with a cache.

use std::path::PathBuf;

use super::PutIngestConfig;
use crate::server::config::settings_from_text;
use crate::server::config_testing::DEFAULTS;

/// A cache node's file with `more` lines in `[local_cache]`, whose cache is `cache`.
fn file(cache: &str, more: &str) -> String {
    format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "c1"
bucket          = "tier-bucket"
access_key_file = "key"

[local_cache]
path   = "{cache}"
budget = 1000
{more}

[cold_store]
kind             = "s3"
bucket           = "tier-cold"
endpoint         = "http://127.0.0.1:9"
credentials_file = "/k"

[[policy]]
prefix = "cas/"
cache  = true
"#
    )
}

/// The put ingest of a cache node's file with `more`.
fn ingest_of(more: &str) -> Option<PutIngestConfig> {
    let text = file("/var/lib/tierstore-cache", more);
    let settings = settings_from_text(&text, DEFAULTS).unwrap();
    settings.into_cache().unwrap().put_ingest
}

/// The root a cache node's file with `more` ingests.
fn root_of(more: &str) -> Option<PathBuf> {
    ingest_of(more).map(|ingest| ingest.root)
}

/// The refusal of a cache node's file whose cache is `cache` and with `more`.
fn refusal(cache: &str, more: &str) -> String {
    settings_from_text(&file(cache, more), DEFAULTS)
        .unwrap_err()
        .to_string()
}

/// Asserts that a node whose file leaves the key out ingests nothing, and that one that gives it
/// ingests the root it names, normalised.
#[test]
fn the_key_names_the_root_and_its_absence_none() {
    assert_eq!(root_of("write_through = true"), None);
    let root = root_of("write_through = true\nput_ingest = \"/usr/local/tierstore/./put/\"");
    assert_eq!(root, Some(PathBuf::from("/usr/local/tierstore/put")));
}

/// Asserts the refusals, each by the key and its reason: a relative root, a node that does not
/// take writes (the key left out or false), and a root that is the cache directory, inside it or
/// around it.
#[test]
fn a_root_the_ingest_cannot_use_is_refused_by_name() {
    let cache = "/var/lib/tierstore-cache";
    let given = |root: &str, writes: &str| format!("{writes}\nput_ingest = \"{root}\"");
    assert_eq!(
        refusal(cache, &given("put", "write_through = true")),
        "local_cache.put_ingest: \"put\" is not an absolute path"
    );
    let needs = "local_cache.put_ingest: each object the ingest stores is a put to the upstream: it needs local_cache.write_through = true, and a key of the upstream that may write";
    assert_eq!(refusal(cache, &given("/srv/put", "")), needs);
    assert_eq!(
        refusal(cache, &given("/srv/put", "write_through = false")),
        needs
    );
    for root in [cache, "/var/lib/tierstore-cache/put", "/var/lib"] {
        assert_eq!(
            refusal(cache, &given(root, "write_through = true")),
            format!(
                "local_cache.put_ingest: {root:?} is the cache directory, inside it or around it: the jobs' files are not the cache's"
            )
        );
    }
}

/// Asserts that a relative cache directory, which cannot be compared with the root, is refused by
/// the key of the cache's path when the root is given.
#[test]
fn a_relative_cache_directory_is_refused_with_a_root() {
    let why = refusal("cache", "write_through = true\nput_ingest = \"/srv/put\"");
    assert_eq!(
        why,
        "local_cache.path: must be an absolute path to be compared with local_cache.put_ingest"
    );
}

/// Asserts that a storage node with a cache in front of its proxy refuses either key by name, and
/// takes the file without them.
#[test]
fn a_storage_node_with_a_cache_refuses_the_key() {
    let node = r#"
[[interface]]
type   = "s3"
params = { addresses = ["192.0.2.10:9400"] }

[server]
proxy_id        = "tierstore-1"
bucket          = "tierstore"
access_key_file = "/etc/tierstore/access.key"

[hot_store]
kind   = "dir"
path   = "/srv/hot"
budget = "500GiB"

[cold_store]
kind = "dir"
path = "/srv/cold"

[local_cache]
path   = "/var/lib/tierstore-cache"
budget = "40GiB"
KEY

[[policy]]
prefix = "cas/b/"
cache  = true
"#;
    let text = node.replace("KEY", "put_ingest = \"/srv/put\"");
    let why = settings_from_text(&text, DEFAULTS).unwrap_err().to_string();
    assert_eq!(
        why,
        "local_cache.put_ingest: only a cache node ingests put directories"
    );
    let text = node.replace("KEY", "put_ingest_prefixes = [\"cas/b/\"]");
    let why = settings_from_text(&text, DEFAULTS).unwrap_err().to_string();
    assert_eq!(
        why,
        "local_cache.put_ingest_prefixes: only a cache node ingests put directories"
    );
    let plain = node.replace("KEY", "");
    assert!(
        settings_from_text(&plain, DEFAULTS)
            .unwrap()
            .into_combined()
            .is_some()
    );
}

/// The lines of a cache node's file that ingest the root `/srv/put` with `prefixes`.
fn prefixed(prefixes: &str) -> String {
    format!("write_through = true\nput_ingest = \"/srv/put\"\nput_ingest_prefixes = {prefixes}")
}

/// Asserts that a file that names a root and no prefixes ingests under `cas/b/`, the one layout of
/// the files written before the key, and that one that names prefixes ingests under those, in
/// their order.
#[test]
fn the_prefixes_are_the_files_or_cas_b() {
    let ingest = ingest_of("write_through = true\nput_ingest = \"/srv/put\"").unwrap();
    assert_eq!(
        ingest,
        PutIngestConfig {
            root: PathBuf::from("/srv/put"),
            prefixes: vec!["cas/b/".to_owned()],
        }
    );
    let ingest = ingest_of(&prefixed("[\"data/in/\", \"cas/b/\", \"a/\"]")).unwrap();
    assert_eq!(ingest.prefixes, ["data/in/", "cas/b/", "a/"]);
}

/// Asserts that prefixes the put directory would refuse as `fs.put.prefixes` are refused by the
/// key, with the reason it gives: an empty list, a prefix without its last `/`, with an empty
/// component, with white space, or under a prefix the proxy keeps for itself.
#[test]
fn prefixes_the_put_directory_would_refuse_are_refused_by_name() {
    let cache = "/var/lib/tierstore-cache";
    let key = "local_cache.put_ingest_prefixes";
    for (prefixes, why) in [
        ("[]", "is empty: no key could be written".to_owned()),
        (
            "[\"cas/b\"]",
            "\"cas/b\" is not a key prefix of names joined by `/` and ending in `/`".to_owned(),
        ),
        (
            "[\"data/in/\", \"cas//\"]",
            "\"cas//\" is not a key prefix of names joined by `/` and ending in `/`".to_owned(),
        ),
        (
            "[\"cas b/\"]",
            "\"cas b/\" is not a key prefix of names joined by `/` and ending in `/`".to_owned(),
        ),
        (
            "[\"cas/b/\", \"_tiering/x/\"]",
            "\"_tiering/x/\" is under a prefix the proxy keeps for itself".to_owned(),
        ),
    ] {
        assert_eq!(
            refusal(cache, &prefixed(prefixes)),
            format!("{key}: {why}"),
            "{prefixes}"
        );
    }
}

/// Asserts that prefixes named with no root are refused by the key of the prefixes: they would
/// ingest nothing.
#[test]
fn prefixes_without_a_root_are_refused() {
    assert_eq!(
        refusal(
            "/var/lib/tierstore-cache",
            "write_through = true\nput_ingest_prefixes = [\"cas/b/\"]"
        ),
        "local_cache.put_ingest_prefixes: names the prefixes of a put ingest, and local_cache.put_ingest names no root"
    );
}

/// Asserts that a value of the prefixes that is not a list (one prefix as a string) is refused
/// naming the key and the kind of value it takes, without the value.
#[test]
fn prefixes_that_are_not_a_list_are_refused_naming_the_key() {
    let why = refusal("/var/lib/tierstore-cache", &prefixed("\"data/in/\""));
    assert!(
        why.contains("put_ingest_prefixes: not a value this key takes (it is not shown)"),
        "{why}"
    );
    assert!(!why.contains("data/in/"), "{why}");
}
