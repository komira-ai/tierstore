//! The farm's Mac node file as the check installs it.

use std::path::PathBuf;

use super::*;

/// The farm's Mac node file, as the release job gives it.
const FARM: &str = include_str!("../../../tierstore/tests/live_configs/mac-build-node.toml");

/// Asserts what the check reads from the farm's file: its S3 front, provider socket, mount point,
/// key files, upstream key and bucket, and the directories it writes.
#[test]
fn the_layout_is_read_from_the_farms_file() {
    let (_, layout) = derive(FARM, "127.0.0.1:9999", BUDGET).unwrap();
    assert_eq!(
        layout,
        Layout {
            front: "127.0.0.1:9300".to_owned(),
            socket: PathBuf::from("/usr/local/tierstore/run/provider.sock"),
            mountpoint: PathBuf::from("/private/var/tierstore/fs"),
            keys: vec![
                PathBuf::from("/usr/local/tierstore/etc/access.key"),
                PathBuf::from("/usr/local/tierstore/etc/daemons.key"),
            ],
            upstream_key: PathBuf::from("/usr/local/tierstore/etc/upstream.key"),
            bucket: "build-cas".to_owned(),
            dirs: vec![
                PathBuf::from("/usr/local/tierstore/cache/build-cas"),
                PathBuf::from("/usr/local/tierstore/put"),
            ],
        }
    );
}

/// Asserts that the file installed is the farm's with exactly the upstream, the proxy id and the
/// budget changed: every other table and key is the farm's, value for value.
#[test]
fn only_the_upstream_the_proxy_id_and_the_budget_change() {
    let (text, _) = derive(FARM, "127.0.0.1:9999", "3GiB").unwrap();
    let mut installed: Table = text.parse().unwrap();
    let mut farm: Table = FARM.parse().unwrap();
    assert_eq!(
        installed["cold_store"]["endpoints"],
        Value::Array(vec![Value::String("http://127.0.0.1:9999".to_owned())])
    );
    assert_eq!(installed["server"]["proxy_id"].as_str(), Some(PROXY_ID));
    assert!(installed["server"].get("proxy_id_from_facts").is_none());
    assert_eq!(installed["local_cache"]["budget"].as_str(), Some("3GiB"));
    for table in [&mut installed, &mut farm] {
        for (name, key) in [
            ("cold_store", "endpoints"),
            ("server", "proxy_id"),
            ("server", "proxy_id_from_facts"),
            ("local_cache", "budget"),
        ] {
            table[name].as_table_mut().unwrap().remove(key);
        }
    }
    assert_eq!(installed, farm);
}

/// Asserts that a file with no read-only keys and no put ingest has none to write, and that the
/// two budgets differ, so the config update changes the file.
#[test]
fn a_file_without_read_only_keys_or_put_ingest_has_none() {
    let farm = FARM
        .replace(
            "read_only_key_files  = [\"/usr/local/tierstore/etc/daemons.key\"]\n",
            "",
        )
        .replace("put_ingest       = \"/usr/local/tierstore/put\"\n", "");
    let (_, layout) = derive(&farm, "127.0.0.1:1", BUDGET).unwrap();
    assert_eq!(
        layout.keys,
        [PathBuf::from("/usr/local/tierstore/etc/access.key")]
    );
    assert_eq!(
        layout.dirs,
        [PathBuf::from("/usr/local/tierstore/cache/build-cas")]
    );
    assert_ne!(BUDGET, UPDATED_BUDGET);
}

/// Asserts that a file that lacks what the check reads or changes is refused naming it, each
/// with its whole message.
#[test]
fn a_file_that_lacks_a_key_is_refused_naming_it() {
    let refused = |farm: &str| derive(farm, "127.0.0.1:1", BUDGET).unwrap_err();
    assert!(refused("[[x").starts_with("the farm's node file is not TOML: "));
    let cases = [
        (
            FARM.replace("type   = \"s3\"", "type   = \"s4\""),
            "the farm's node file has no [[interface]] of type \"s3\" with params",
        ),
        (
            FARM.replace("addresses = [\"127.0.0.1:9300\"]", "addresses = []"),
            "the farm's node file has no address of its s3 interface",
        ),
        (
            FARM.replace(
                "socket = \"/usr/local/tierstore/run/provider.sock\"",
                "sock = 1",
            ),
            "the farm's node file has no socket",
        ),
        (
            FARM.replace("access_key_file      =", "key_file ="),
            "the farm's node file has no server.access_key_file",
        ),
        (
            FARM.replace(
                "read_only_key_files  = [\"/usr/local/tierstore/etc/daemons.key\"]",
                "read_only_key_files  = [7]",
            ),
            "the farm's node file has a server.read_only_key_files entry that is not a path",
        ),
        (
            FARM.replace(
                "path             = \"/usr/local/tierstore/cache/build-cas\"",
                "",
            ),
            "the farm's node file has no local_cache.path",
        ),
        (
            FARM.replace(
                "credentials_file = \"/usr/local/tierstore/etc/upstream.key\"",
                "",
            ),
            "the farm's node file has no cold_store.credentials_file",
        ),
        (
            FARM.replace("bucket           = \"build-cas\"\nendpoints", "endpoints"),
            "the farm's node file has no cold_store.bucket",
        ),
    ];
    for (farm, said) in cases {
        assert_ne!(farm, FARM, "the case changes nothing: {said}");
        assert_eq!(refused(&farm), said);
    }
}

/// Asserts that a file whose table the check changes is not a table (or is not there) is
/// refused naming the table.
#[test]
fn a_file_whose_changed_table_is_not_a_table_is_refused() {
    let mut farm: Table = FARM.parse().unwrap();
    let cold = farm["cold_store"].clone();
    farm.insert("cold_store".to_owned(), Value::Array(vec![cold]));
    assert_eq!(
        derive(&farm.to_string(), "127.0.0.1:1", BUDGET).unwrap_err(),
        "the farm's node file has no [cold_store] table"
    );
    let mut farm: Table = FARM.parse().unwrap();
    farm.remove("server");
    assert_eq!(
        derive(&farm.to_string(), "127.0.0.1:1", BUDGET).unwrap_err(),
        "the farm's node file has no [server] table"
    );
    let mut farm: Table = FARM.parse().unwrap();
    farm.insert("local_cache".to_owned(), Value::Integer(1));
    assert_eq!(
        derive(&farm.to_string(), "127.0.0.1:1", BUDGET).unwrap_err(),
        "the farm's node file has no [local_cache] table"
    );
}
