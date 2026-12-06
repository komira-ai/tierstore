//! The node file of the update check: the farm's file at the farm's paths, with only what names
//! the farm or needs root changed.

use super::*;
use crate::mac::FARM;

const UPSTREAM: &str = "127.0.0.1:9999";

fn derived(farm: &str, shape: Shape) -> Result<(String, Layout), String> {
    derive(farm, UPSTREAM, shape)
}

/// The types of the interfaces of the file `text`, in order.
fn interfaces(text: &str) -> Vec<String> {
    let file: Table = text.parse().unwrap();
    file["interface"]
        .as_array()
        .unwrap()
        .iter()
        .map(|interface| interface["type"].as_str().unwrap().to_owned())
        .collect()
}

/// Asserts what the check reads of the file it writes: the node file's place, every key file, the
/// provider's socket, the mount point, the bucket and the cache, all at the farm's own paths, and
/// that the file has an `fs` interface.
#[test]
fn the_layout_is_the_farms_own() {
    let (_, layout) = derived(FARM, Shape::WithFs).unwrap();
    assert_eq!(
        layout,
        Layout {
            config: PathBuf::from("/usr/local/tierstore/etc/tierstore.toml"),
            keys: vec![
                PathBuf::from("/usr/local/tierstore/etc/access.key"),
                PathBuf::from("/usr/local/tierstore/etc/daemons.key"),
                PathBuf::from("/usr/local/tierstore/etc/upstream.key"),
            ],
            socket: PathBuf::from("/usr/local/tierstore/run/provider.sock"),
            mountpoint: PathBuf::from("/private/var/tierstore/fs"),
            bucket: "build-cas".to_owned(),
            cache: PathBuf::from("/usr/local/tierstore/cache/build-cas"),
            fs: true,
        }
    );
}

/// Asserts that the file is the farm's with exactly three keys changed, each to its value: the
/// cold store's endpoints, the proxy id (in place of the one from the host's facts) and the cache
/// budget; every other table and key is the farm's, value for value.
#[test]
fn only_the_upstream_the_proxy_id_and_the_budget_change() {
    let (text, _) = derived(FARM, Shape::WithFs).unwrap();
    let started: Table = text.parse().unwrap();
    let mut expected: Table = FARM.parse().unwrap();
    expected
        .get_mut("cold_store")
        .and_then(Value::as_table_mut)
        .unwrap()
        .insert(
            "endpoints".to_owned(),
            Value::Array(vec![Value::String("http://127.0.0.1:9999".to_owned())]),
        );
    let server = expected
        .get_mut("server")
        .and_then(Value::as_table_mut)
        .unwrap();
    server.remove("proxy_id_from_facts");
    server.insert("proxy_id".to_owned(), Value::String(PROXY_ID.to_owned()));
    expected
        .get_mut("local_cache")
        .and_then(Value::as_table_mut)
        .unwrap()
        .insert("budget".to_owned(), Value::String(BUDGET.to_owned()));
    assert_eq!(started, expected);
}

/// Asserts that the file of the two-process layout is the farm's without its `fs` interface: it
/// has the S3 front and the mount provider and nothing that mounts, and its layout says so.
#[test]
fn the_two_process_file_has_no_fs_interface() {
    let (text, layout) = derived(FARM, Shape::WithFs).unwrap();
    assert_eq!(interfaces(&text), ["s3", "mount-provider", "fs"]);
    assert!(layout.fs);
    let (text, layout) = derived(FARM, Shape::TwoProcess).unwrap();
    assert_eq!(interfaces(&text), ["s3", "mount-provider"]);
    assert!(!layout.fs);
    assert_eq!(
        layout.mountpoint,
        PathBuf::from("/private/var/tierstore/fs")
    );
}

/// Asserts that a file that is not TOML, or lacks what the check reads or changes, is refused
/// naming it, each with its whole message.
#[test]
fn a_file_that_lacks_a_key_is_refused_naming_it() {
    assert_eq!(
        derived("[[x", Shape::WithFs).unwrap_err(),
        "the farm's node file is not TOML: unclosed array table, expected `]]`"
    );
    let cases = [
        (
            FARM.replace("[cold_store]", "[cold_stores]"),
            "the farm's node file has no [cold_store] table",
        ),
        (
            FARM.replace("[server]", "[servers]"),
            "the farm's node file has no [server] table",
        ),
        (
            FARM.replace("[local_cache]", "[local_caches]"),
            "the farm's node file has no [local_cache] table",
        ),
        (
            FARM.replace("type   = \"mount-provider\"", "type   = \"provider\""),
            "the farm's node file has no [[interface]] of type \"mount-provider\" with params",
        ),
        (
            FARM.replace("socket = \"/usr/local/tierstore/run/provider.sock\", ", ""),
            "the farm's node file has no socket",
        ),
        (
            FARM.replace(", mountpoint = \"/private/var/tierstore/fs\" }", " }"),
            "the farm's node file has no mountpoint",
        ),
        (
            FARM.replace("access_key_file      =", "key_file ="),
            "the farm's node file has no server.access_key_file",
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
        (
            FARM.replace(
                "path             = \"/usr/local/tierstore/cache/build-cas\"",
                "",
            ),
            "the farm's node file has no local_cache.path",
        ),
    ];
    for (farm, said) in cases {
        assert_ne!(farm, FARM, "the case changes nothing: {said}");
        assert_eq!(derived(&farm, Shape::WithFs).unwrap_err(), said);
    }
}
