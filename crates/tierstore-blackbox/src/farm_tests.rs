//! The farm's node files, and the Linux build node's file moved onto a case's directory.

use std::os::unix::fs::PermissionsExt as _;

use tierstore_testkit::dir::TestDir;

use super::*;

/// The files of `crates/tierstore/tests/live_configs` that copy a farm file, by `sha256sum`.
const SOURCES: &str = include_str!("../../tierstore/tests/live_configs/sources.sha256");

/// What runs a node file of the farm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Runs {
    /// This driver, on Linux: the cases that start a node on the farm's file.
    Here,
    /// The Mac check on a farm Mac (`tierstore-mac-check`).
    MacCheck,
    /// No release since the switch to one process starts on it: refused at its load.
    Refused,
    /// It is no node's file.
    NoNode,
}

/// Every file of `live_configs` and what runs it (module docs).
const FILES: [(&str, Runs); 4] = [
    ("linux-build-node.toml", Runs::Here),
    ("mac-build-node-before-switch.toml", Runs::Refused),
    ("mac-build-node.toml", Runs::MacCheck),
    ("mac-fs.toml", Runs::NoNode),
];

/// The names of the files `sources.sha256` names, in its order.
fn sources() -> Vec<&'static str> {
    SOURCES
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .collect()
}

fn place(dir: &Path) -> Place {
    Place {
        dir: dir.to_owned(),
        upstream: "127.0.0.1:4242".to_owned(),
        uid: 7,
        gid: 8,
        budget_mib: 300,
    }
}

/// Asserts that every file `sources.sha256` names is in `FILES`, and nothing else, with the
/// Linux build node's file the one this driver runs. Catches a node file the farm adds to
/// `live_configs` that no black-box test runs (the Linux build nodes of an S3 cold store were
/// such a file, and their update check failed on every roll).
#[test]
fn every_farm_file_is_run_by_a_black_box_test_or_said_not_to_be_a_node() {
    let mut named = sources();
    named.sort_unstable();
    let mut listed: Vec<&str> = FILES.iter().map(|(name, _)| *name).collect();
    listed.sort_unstable();
    assert_eq!(named, listed);
    let here: Vec<&str> = (FILES.iter())
        .filter(|(_, runs)| *runs == Runs::Here)
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(here, ["linux-build-node.toml"]);
}

/// Asserts the move of the Linux build node's file: every absolute path below the case's
/// directory, the sockets and the mount point at the rig's own paths, the S3 front on a free
/// loopback port, the cold store at the rig's upstream, the accounts the rig's ids, the budget the
/// case's, the put directory's floor lowered, a runtime directory of the case's own, and every
/// other key as the farm has it.
#[test]
fn the_linux_build_node_file_is_moved_onto_the_case_and_nothing_else() {
    let dir = Path::new("/s/node-file");
    let text = linux_build_node(LINUX_BUILD_NODE, &place(dir)).unwrap();
    let paths = Paths::of(dir);
    for (at, _) in text.match_indices("\"/") {
        assert!(
            text[at..].starts_with("\"/s/node-file/"),
            "a path outside the case: {}",
            text[at..].lines().next().unwrap()
        );
    }
    for want in [
        "params = { addresses = [\"127.0.0.1:0\"] }".to_owned(),
        format!(
            "params = {{ socket = \"{}\", mountpoint = \"{}\" }}",
            paths.socket.display(),
            paths.mountpoint.display()
        ),
        format!("mountpoint   = \"{}\"", paths.mountpoint.display()),
        "runtime_dir = \"/s/node-file/fsrun\"".to_owned(),
        format!("handoff_socket = \"{}\"", paths.handoff.display()),
        "client_group = \"8\"".to_owned(),
        "owner        = \"7:8\"".to_owned(),
        "endpoint = \"http://127.0.0.1:4242\"".to_owned(),
        "path = \"/s/node-file/cache/build-cas\"".to_owned(),
        "stage_dir            = \"/s/node-file/cache/build-cas/put-stage\"".to_owned(),
        "budget = \"300MiB\"".to_owned(),
        "min_free_bytes       = 1048576".to_owned(),
        "access_key_file = \"/s/node-file/etc/access.key\"".to_owned(),
        "credentials_file = \"/s/node-file/etc/swfs.credentials\"".to_owned(),
        "proxy_id_from_facts = { path = \"/s/node-file/facts.json\", prefix = \"tierstore-\" }"
            .to_owned(),
        format!("bucket = \"{BUCKET}\""),
        "prefixes             = [\"cas/b/\"]".to_owned(),
        "high_water = 90".to_owned(),
    ] {
        assert!(text.contains(&want), "{want} is not in:\n{text}");
    }
    assert!(text.ends_with("[[policy]]\nprefix = \"\"\ncache = false\n"));
}

/// Asserts that a file that lacks a literal the move replaces, or has it more often than the
/// farm's, is refused naming the literal and both counts, so no node starts on a file that is not
/// the farm's.
#[test]
fn a_file_the_move_does_not_fit_is_refused() {
    let at = place(Path::new("/s/x"));
    let without = LINUX_BUILD_NODE.replace("budget = \"185GiB\"", "budget = \"1GiB\"");
    assert_eq!(
        linux_build_node(&without, &at),
        Err("the farm's linux-build-node.toml names \"budget = \\\"185GiB\\\"\" 0 times, not 1: move it again".to_owned())
    );
    let twice = format!("{LINUX_BUILD_NODE}\n# \"/etc/tierstore/x\"\n");
    let said = linux_build_node(&twice, &at).unwrap_err();
    assert!(said.contains("5 times, not 4"), "{said}");
}

/// Asserts what `write` leaves in the case's directory: the moved file at the rig's node file, the
/// four key files of the file (mode 0600, each a key of its own, the scoped one JSON), the facts
/// file, and the log and cache directories; and that a socket path too long to bind, or a
/// directory that is there already, is refused with its reason.
#[test]
fn the_moved_file_is_written_with_its_keys_and_facts() {
    let scratch = TestDir::under(std::env::temp_dir(), "blackbox-farm-file");
    let dir = scratch.path().join("c");
    let paths = Paths::of(&dir);
    let file = write(&paths, &place(&dir)).unwrap();
    assert_eq!(file, paths.file);
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(
        text,
        linux_build_node(LINUX_BUILD_NODE, &place(&dir)).unwrap()
    );
    let mut secrets = Vec::new();
    for key in KEYS {
        let path = dir.join("etc").join(key);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{key}");
        secrets.push(std::fs::read_to_string(&path).unwrap());
    }
    assert!(secrets[2].starts_with("{\"access_key_id\": \"BLACKBOX2\""));
    assert!(secrets[3].starts_with("BLACKBOX3\n"));
    secrets.sort();
    secrets.dedup();
    assert_eq!(secrets.len(), 4);
    assert!(dir.join("facts.json").is_file());
    assert!(paths.logs.is_dir() && dir.join("cache").is_dir());

    let again = write(&paths, &place(&dir)).unwrap_err();
    assert!(again.contains("access.key: "), "{again}");

    let long = scratch.path().join("x".repeat(120));
    let said = write(&Paths::of(&long), &place(&long)).unwrap_err();
    assert!(said.ends_with("give a shorter scratch directory"), "{said}");
}
