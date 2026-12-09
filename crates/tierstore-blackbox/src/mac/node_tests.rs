//! The farm's Mac node file as the check starts the node with it.

use std::path::PathBuf;

use super::*;
use crate::mac::FARM;

const DIR: &str = "/job/blackbox-root/n";

fn place(dir: &Path) -> Place<'_> {
    Place {
        dir,
        upstream: "127.0.0.1:9999",
        ids: (502, 20),
    }
}

fn derived(farm: &str) -> Result<(String, Layout), String> {
    derive(farm, &place(Path::new(DIR)), BUDGET)
}

/// Asserts what the check reads from the file it writes: the node file's place, the logs', the
/// provider's socket, the mount point, the runtime directory, every key file and the bucket, and
/// the directories it makes, all below its directory.
#[test]
fn the_layout_is_below_the_checks_directory() {
    let (_, layout) = derived(FARM).unwrap();
    assert_eq!(
        layout,
        Layout {
            config: PathBuf::from(format!("{DIR}/etc/tierstore.toml")),
            logs: PathBuf::from(format!("{DIR}/log")),
            socket: PathBuf::from(format!("{DIR}/p.sock")),
            mountpoint: PathBuf::from(format!("{DIR}/mnt")),
            runtime: PathBuf::from(format!("{DIR}/f")),
            keys: vec![
                PathBuf::from(format!("{DIR}/etc/access.key")),
                PathBuf::from(format!("{DIR}/etc/daemons.key")),
                PathBuf::from(format!("{DIR}/etc/upstream.key")),
            ],
            bucket: "build-cas".to_owned(),
            dirs: vec![
                PathBuf::from(format!("{DIR}/mnt")),
                PathBuf::from(format!("{DIR}/f")),
                PathBuf::from(format!("{DIR}/cache/build-cas")),
                PathBuf::from(format!("{DIR}/put")),
            ],
        }
    );
}

/// Asserts that the file is the farm's with exactly the listed keys changed, each to its value:
/// the paths moved below the directory, the sockets' places shortened, the fronts on ports of the
/// system's choosing, the upstream, the proxy id, the S3 front's bound of connections and their
/// idle wait, the account and the budget; every other table and key is the farm's, value for
/// value.
#[test]
fn only_the_paths_ports_upstream_proxy_id_connections_account_and_budget_change() {
    let (text, _) = derive(FARM, &place(Path::new(DIR)), "3GiB").unwrap();
    let mut started: Table = text.parse().unwrap();
    let mut farm: Table = FARM.parse().unwrap();
    let s3 = &started["interface"][0]["params"];
    assert_eq!(s3["addresses"], strings(&["127.0.0.1:0"]));
    let provider = &started["interface"][1]["params"];
    assert_eq!(provider["socket"].as_str(), Some(&*format!("{DIR}/p.sock")));
    assert_eq!(
        provider["mountpoint"].as_str(),
        Some(&*format!("{DIR}/mnt"))
    );
    let fs = &started["interface"][2]["params"];
    assert_eq!(fs["mountpoint"].as_str(), Some(&*format!("{DIR}/mnt")));
    assert_eq!(fs["runtime_dir"].as_str(), Some(&*format!("{DIR}/f")));
    assert_eq!(fs["owner"].as_str(), Some("502:20"));
    assert_eq!(fs["client_group"].as_str(), Some("20"));
    assert_eq!(fs["nfs"]["listen"].as_str(), Some("127.0.0.1:0"));
    let server = &started["server"];
    assert_eq!(server["proxy_id"].as_str(), Some(PROXY_ID));
    assert!(server.get("proxy_id_from_facts").is_none());
    assert_eq!(server["max_connections"].as_integer(), Some(16384));
    assert_eq!(server["header_timeout"].as_str(), Some("1h"));
    assert_eq!(
        server["access_key_file"].as_str(),
        Some(&*format!("{DIR}/etc/access.key"))
    );
    assert_eq!(
        server["read_only_key_files"],
        strings(&[&format!("{DIR}/etc/daemons.key")])
    );
    let cache = &started["local_cache"];
    assert_eq!(cache["budget"].as_str(), Some("3GiB"));
    assert_eq!(
        cache["path"].as_str(),
        Some(&*format!("{DIR}/cache/build-cas"))
    );
    assert_eq!(cache["put_ingest"].as_str(), Some(&*format!("{DIR}/put")));
    let cold = &started["cold_store"];
    assert_eq!(cold["endpoints"], strings(&["http://127.0.0.1:9999"]));
    assert_eq!(
        cold["credentials_file"].as_str(),
        Some(&*format!("{DIR}/etc/upstream.key"))
    );
    let changed = [
        (0, "addresses"),
        (1, "socket"),
        (1, "mountpoint"),
        (2, "mountpoint"),
        (2, "runtime_dir"),
        (2, "owner"),
        (2, "client_group"),
    ];
    for table in [&mut started, &mut farm] {
        for (n, key) in changed {
            table["interface"][n]["params"]
                .as_table_mut()
                .unwrap()
                .remove(key);
        }
        table["interface"][2]["params"]["nfs"]
            .as_table_mut()
            .unwrap()
            .remove("listen");
        for (name, key) in [
            ("cold_store", "endpoints"),
            ("cold_store", "credentials_file"),
            ("server", "proxy_id"),
            ("server", "proxy_id_from_facts"),
            ("server", "max_connections"),
            ("server", "header_timeout"),
            ("server", "access_key_file"),
            ("server", "read_only_key_files"),
            ("local_cache", "budget"),
            ("local_cache", "path"),
            ("local_cache", "put_ingest"),
        ] {
            table[name].as_table_mut().unwrap().remove(key);
        }
    }
    assert_eq!(started, farm);
}

/// Asserts that a file with no read-only keys and no put ingest has none to write or make, and
/// that the two budgets differ, so the config update changes the file.
#[test]
fn a_file_without_read_only_keys_or_put_ingest_has_none() {
    let farm = FARM
        .replace(
            "read_only_key_files  = [\"/usr/local/tierstore/etc/daemons.key\"]\n",
            "",
        )
        .replace("put_ingest       = \"/usr/local/tierstore/put\"\n", "");
    let (_, layout) = derived(&farm).unwrap();
    assert_eq!(
        layout.keys,
        [
            PathBuf::from(format!("{DIR}/etc/access.key")),
            PathBuf::from(format!("{DIR}/etc/upstream.key")),
        ]
    );
    assert_eq!(layout.dirs.len(), 3);
    assert_ne!(BUDGET, UPDATED_BUDGET);
}

/// Asserts that a file that names a path the check does not move is refused naming the key and
/// the path, at the top of the file and inside an array of a table; and that a relative path or
/// a word is no path.
#[test]
fn a_path_the_check_does_not_move_is_refused_naming_it() {
    let farm = FARM.replace(
        "bucket               = \"build-cas\"",
        "bucket               = \"build-cas\"\nhandoff_socket = \"/var/run/tierstore.sock\"",
    );
    assert_ne!(farm, FARM);
    assert_eq!(
        derived(&farm).unwrap_err(),
        format!(
            "the farm's node file names /var/run/tierstore.sock at server.handoff_socket, which the check does not move below {DIR}"
        )
    );
    let farm = FARM.replace(
        "read_only_key_files  = [\"/usr/local/tierstore/etc/daemons.key\"]",
        "read_only_key_files  = [\"/usr/local/tierstore/etc/daemons.key\", \"/etc/other.key\"]",
    );
    assert_eq!(
        derived(&farm).unwrap_err(),
        format!(
            "the farm's node file names /etc/other.key at server.read_only_key_files[1], which the check does not move below {DIR}"
        )
    );
    let farm = FARM.replace(
        "bucket               = \"build-cas\"",
        "bucket               = \"build-cas\"\nnote = \"relative/path\"",
    );
    assert!(derived(&farm).is_ok());
}

/// Asserts that a directory so long that a socket's path would pass the most a Unix socket's path
/// may be is refused naming the socket and its length, and that a directory one byte shorter is
/// taken.
#[test]
fn a_directory_too_long_for_a_socket_is_refused() {
    // `<dir>/f/control.sock` is the longer socket: 15 bytes after the directory.
    let longest = format!("/{}", "d".repeat(MOST_SOCKET_PATH - 16));
    assert!(derive(FARM, &place(Path::new(&longest)), BUDGET).is_ok());
    let over = format!("{longest}d");
    let socket = format!("{over}/f/control.sock");
    assert_eq!(
        derive(FARM, &place(Path::new(&over)), BUDGET).unwrap_err(),
        format!(
            "the socket {socket} is {} bytes, more than the {MOST_SOCKET_PATH} of a Unix socket's path: the job's directory is too long",
            MOST_SOCKET_PATH + 1
        )
    );
}

/// Asserts that a file that lacks what the check reads or changes is refused naming it, each
/// with its whole message.
#[test]
fn a_file_that_lacks_a_key_is_refused_naming_it() {
    assert_eq!(
        derived("[[x").unwrap_err(),
        "the farm's node file is not TOML: unclosed array table, expected `]]`"
    );
    let cases = [
        (
            FARM.replace("type   = \"s3\"", "type   = \"s4\""),
            "the farm's node file has no [[interface]] of type \"s3\" with params",
        ),
        (
            FARM.replace("type   = \"mount-provider\"", "type   = \"provider\""),
            "the farm's node file has no [[interface]] of type \"mount-provider\" with params",
        ),
        (
            FARM.replace("mountpoint   = \"/private/var/tierstore/fs\"\n", ""),
            "the farm's node file has no mountpoint",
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
        assert_eq!(derived(&farm).unwrap_err(), said);
    }
}

/// Asserts that a file whose table the check changes is not a table (or is not there) is
/// refused naming the table; that an interface without params, or of a type the check does not
/// change, is left as it is; and that an `fs` interface with no NFS front is given none.
#[test]
fn a_file_whose_changed_table_is_not_a_table_is_refused() {
    let mut farm: Table = FARM.parse().unwrap();
    let cold = farm["cold_store"].clone();
    farm.insert("cold_store".to_owned(), Value::Array(vec![cold]));
    assert_eq!(
        derived(&farm.to_string()).unwrap_err(),
        "the farm's node file has no [cold_store] table"
    );
    let mut farm: Table = FARM.parse().unwrap();
    farm.remove("server");
    assert_eq!(
        derived(&farm.to_string()).unwrap_err(),
        "the farm's node file has no [server] table"
    );
    let mut farm: Table = FARM.parse().unwrap();
    farm.insert("local_cache".to_owned(), Value::Integer(1));
    assert_eq!(
        derived(&farm.to_string()).unwrap_err(),
        "the farm's node file has no [local_cache] table"
    );
    let extra = format!(
        "{FARM}\n[[interface]]\ntype = \"oci\"\nparams = {{ addresses = [\"127.0.0.1:5000\"] }}\n\n[[interface]]\ntype = \"none\"\n"
    );
    let (text, _) = derived(&extra).unwrap();
    let started: Table = text.parse().unwrap();
    assert_eq!(
        started["interface"][3]["params"]["addresses"],
        strings(&["127.0.0.1:5000"])
    );
    assert!(started["interface"][4].get("params").is_none());
    let nfs = "[interface.params.nfs]\nlisten = \"127.0.0.1:12049\"\n";
    let without = FARM.replace(nfs, "");
    assert_ne!(without, FARM);
    let (text, _) = derived(&without).unwrap();
    let started: Table = text.parse().unwrap();
    assert!(started["interface"][2]["params"].get("nfs").is_none());
}

/// Asserts that the node file with another mount point has it at both the `fs` interface and the
/// mount provider, every other key as it was, and a layout with that mount point and without the
/// old one among the directories the check makes; and that a file that is not TOML, or has not
/// both interfaces, is refused naming it.
#[test]
fn a_file_with_another_mount_point_moves_both_interfaces() {
    let (text, layout) = derived(FARM).unwrap();
    let point = Path::new("/private/var/empty");
    let (moved, moved_layout) = with_mount_point(&text, &layout, point).unwrap();
    let mut file: Table = moved.parse().unwrap();
    let mut was: Table = text.parse().unwrap();
    for n in 1..3 {
        assert_eq!(
            file["interface"][n]["params"]["mountpoint"].as_str(),
            Some("/private/var/empty")
        );
        let params = |table: &mut Table| {
            table["interface"][n]["params"]
                .as_table_mut()
                .unwrap()
                .remove("mountpoint")
        };
        params(&mut file);
        params(&mut was);
    }
    assert_eq!(file, was);
    assert_eq!(
        moved_layout,
        Layout {
            mountpoint: point.to_owned(),
            dirs: layout.dirs[1..].to_vec(),
            ..layout.clone()
        }
    );

    assert_eq!(
        with_mount_point("[[x", &layout, point).unwrap_err(),
        "the node file is not TOML: unclosed array table, expected `]]`"
    );
    let without = "[[interface]]\ntype = \"fs\"\n[interface.params]\nmountpoint = \"/m\"\n[[interface]]\ntype = \"s3\"\n";
    assert_eq!(
        with_mount_point(without, &layout, point).unwrap_err(),
        "the node file has no [[interface]] of type \"fs\" and \"mount-provider\" with params"
    );
    // A mount provider with no params is not moved, so the file has one interface moved.
    let bare = "[[interface]]\ntype = \"fs\"\n[interface.params]\nmountpoint = \"/m\"\n[[interface]]\ntype = \"mount-provider\"\n";
    assert_eq!(
        with_mount_point(bare, &layout, point).unwrap_err(),
        "the node file has no [[interface]] of type \"fs\" and \"mount-provider\" with params"
    );
}
