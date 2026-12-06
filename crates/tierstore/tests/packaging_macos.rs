//! The cache-node file of a Mac (`packaging/macos/tierstore.toml`) against the binary and the
//! launchd plist of hostkeeper's package (`packaging/hostkeeper/units/tierstore.plist`): the plist
//! names the file, the binary accepts that command line and that
//! file, and the file serves `[local_cache]` on loopback only, on the port the update hook probes.
//! And the same file as the one process of the Mac: its one `fs` interface serves the mount the mount
//! provider answers under, and no plist of the packaging runs `tierstore fs`, which serves nothing.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use tierstore_testkit::dir::TestDir;

/// The directory of the Mac's release links, configuration, cache and logs.
const LAUNCHD_LINKS_DIR: &str = "/usr/local/tierstore";
/// Where hostkeeper writes the facts file that the proxy id is read from.
const FACTS_PATH: &str = "/var/lib/hostkeeper/facts.json";
/// The words in the name of a flag or a key that say it holds a secret.
const SECRET_WORDS: [&str; 5] = ["key", "secret", "credential", "token", "password"];

/// A value of a property list.
#[derive(Clone, Debug, PartialEq)]
enum Value {
    Text(String),
    Integer(i64),
    Bool(bool),
    Array(Vec<Value>),
    Dict(BTreeMap<String, Value>),
}

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/macos")
}

fn read(file: &str) -> String {
    std::fs::read_to_string(dir().join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

/// The launchd plist of hostkeeper's package, which starts the job on a Mac.
fn plist_text() -> String {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packaging/hostkeeper/units/tierstore.plist");
    std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()))
}

/// The value an XML element of a property list stands for.
fn value(node: roxmltree::Node<'_, '_>) -> Value {
    let text = || node.text().unwrap_or_default().to_owned();
    match node.tag_name().name() {
        "string" => Value::Text(text()),
        "integer" => Value::Integer(text().parse().expect("an integer")),
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        "array" => Value::Array(
            node.children()
                .filter(|n| n.is_element())
                .map(value)
                .collect(),
        ),
        "dict" => {
            let items: Vec<_> = node.children().filter(|n| n.is_element()).collect();
            let mut dict = BTreeMap::new();
            for pair in items.chunks(2) {
                assert_eq!(pair[0].tag_name().name(), "key", "{pair:?}");
                let key = pair[0].text().unwrap_or_default().to_owned();
                assert!(
                    dict.insert(key.clone(), value(pair[1])).is_none(),
                    "{key} twice"
                );
            }
            Value::Dict(dict)
        }
        other => panic!("<{other}> is not a value of a property list"),
    }
}

/// The plist's top-level dictionary.
fn plist() -> BTreeMap<String, Value> {
    plist_in(&plist_text())
}

/// The launchd plist of the installer package (`cargo xtask release macos-pkg`).
fn package_plist_text() -> String {
    let file =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/macos-pkg/tierstore.plist");
    std::fs::read_to_string(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()))
}

/// The top-level dictionary of the property list `text`.
fn plist_in(text: &str) -> BTreeMap<String, Value> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..roxmltree::ParsingOptions::default()
    };
    let doc = roxmltree::Document::parse_with_options(text, options).expect("XML");
    let root = doc.root_element();
    assert_eq!(root.tag_name().name(), "plist");
    assert_eq!(root.attribute("version"), Some("1.0"));
    let mut top = root.children().filter(|n| n.is_element());
    let Some(Value::Dict(dict)) = top.next().map(value) else {
        panic!("the plist holds one dictionary");
    };
    assert!(top.next().is_none());
    dict
}

/// The plist's whole `ProgramArguments`: the install step, `--`, and the command that serves.
fn program_arguments() -> Vec<String> {
    words(&plist())
}

/// The command the plist serves with: the words of `ProgramArguments` after the `--` that ends the
/// install step, the program first (the copy the install step executes as `_tierstore`).
fn arguments() -> Vec<String> {
    let all = program_arguments();
    let at = all.iter().position(|word| word == "--").expect("a `--`");
    all[at + 1..].to_vec()
}

/// The word after `flag` in `words`, where the flag appears once.
fn flag_in(words: &[String], flag: &str) -> String {
    let at: Vec<usize> = (0..words.len()).filter(|i| words[*i] == flag).collect();
    assert_eq!(at.len(), 1, "{flag} appears once: {words:?}");
    words[at[0] + 1].clone()
}

/// The value the plist's serving command gives `flag`, which it gives once.
fn flag(flag: &str) -> String {
    flag_in(&arguments(), flag)
}

/// The cache-node file.
fn config() -> toml::Table {
    read("tierstore.toml").parse().expect("TOML")
}

/// The entries of the file's `[[interface]]` of type `kind`.
fn interfaces<'a>(file: &'a toml::Table, kind: &str) -> Vec<&'a toml::Value> {
    let entries = file["interface"].as_array().expect("[[interface]]");
    entries
        .iter()
        .filter(|entry| entry["type"].as_str() == Some(kind))
        .collect()
}

/// The addresses of the one `s3` interface of the file, which has, besides it, only its `fs`
/// interface and its mount provider, which listen on no address.
fn interface_addresses(file: &toml::Table) -> Vec<String> {
    let entries = file["interface"].as_array().expect("[[interface]]");
    assert_eq!(
        entries.len(),
        3,
        "the s3 interface, the fs interface and the mount provider"
    );
    let s3 = interfaces(file, "s3");
    assert_eq!(s3.len(), 1, "one s3 interface");
    let addresses = s3[0]["params"]["addresses"].as_array().expect("addresses");
    addresses
        .iter()
        .map(|address| address.as_str().expect("an address").to_owned())
        .collect()
}

fn table<'a>(table: &'a toml::Table, key: &str) -> &'a toml::Table {
    table[key].as_table().unwrap_or_else(|| panic!("[{key}]"))
}

/// Asserts that the plist's serving command line (after the install step's `--`) is `--config` with the file's place
/// of the drain, each once and nothing else (a start refuses any other flag beside a file; the
/// test below runs the binary on it), and that no key of the file holds a secret (each names a
/// file); and that the file is a cache node that serves on loopback only: `[local_cache]` and `[cold_store]` and no
/// `[hot_store]`, one `s3` interface at exactly `127.0.0.1:9300`, and `slot` the same port (the port the update hook probes; it does not read `slot`). It would catch a
/// Mac that serves the network, or that runs a storage node instead of a cache.
#[test]
fn the_plist_runs_a_local_cache_on_loopback_from_its_file() {
    let words = arguments();
    assert_eq!(words.len(), 3, "{words:?}");
    assert_eq!(words[0], "/usr/local/libexec/tierstore/tierstore");
    assert_eq!(
        Path::new(&flag("--config")),
        Path::new(LAUNCHD_LINKS_DIR).join("etc/tierstore.toml")
    );
    let flags: Vec<&String> = words.iter().filter(|w| w.starts_with("--")).collect();
    assert_eq!(flags, ["--config"]);
    let file = config();
    assert!(file.contains_key("local_cache"), "a cache node");
    assert!(file.contains_key("cold_store"));
    assert!(!file.contains_key("hot_store"), "not a storage node");
    let server = table(&file, "server");
    assert_eq!(interface_addresses(&file), ["127.0.0.1:9300"]);
    assert_eq!(server["slot"].as_integer(), Some(9300));
    for (name, section) in [
        ("server", server),
        ("cold_store", table(&file, "cold_store")),
    ] {
        for (key, value) in section {
            if SECRET_WORDS.iter().any(|word| key.contains(word)) {
                let paths: Vec<&str> = match value {
                    toml::Value::String(path) => vec![path.as_str()],
                    toml::Value::Array(paths) => {
                        paths.iter().filter_map(toml::Value::as_str).collect()
                    }
                    other => panic!("{name}.{key} is {other}"),
                };
                assert!(key.ends_with("_file") || key.ends_with("_files"), "{key}");
                for path in paths {
                    assert!(Path::new(path).is_absolute(), "{name}.{key}: {path}");
                }
            }
        }
    }
}

/// Asserts that the file is only a local read cache: the proxy id is made from the facts file
/// hostkeeper writes, with the prefix `tierstore-cache-` (and no literal `proxy_id`); there is no
/// hot tier, no `handoff_socket` and no `[oci]` or `[trees]` role; `[local_cache]` fills whole
/// objects up to 128MiB; `[cold_store]` is the `s3` store of the six storage nodes' S3 servers
/// (six distinct documentation addresses at port 9300, tried in turn); the folder of the objects
/// named by their hash is `.tierstore/`, a new install's, with SHA-256; and the two policies,
/// `cas/` (the put ingest's objects) and `.tierstore/`, are cached. It would catch a Mac that took
/// a storage node's role, a proxy id that two Macs share, a cache that reaches only one storage
/// node, or one that does not keep the trees of its folder.
#[test]
fn the_file_is_a_cache_of_the_storage_nodes_with_a_proxy_id_from_the_facts_file() {
    let file = config();
    assert!(!file.contains_key("hot_store"));
    assert!(!file.contains_key("oci"));
    assert!(!file.contains_key("trees"));
    let server = table(&file, "server");
    assert!(!server.contains_key("proxy_id"));
    assert!(!server.contains_key("handoff_socket"));
    let facts = table(server, "proxy_id_from_facts");
    assert_eq!(facts.len(), 2);
    assert_eq!(facts["path"].as_str(), Some(FACTS_PATH));
    assert_eq!(facts["prefix"].as_str(), Some("tierstore-cache-"));
    let cache = table(&file, "local_cache");
    assert_eq!(cache["whole_fill_limit"].as_str(), Some("128MiB"));
    assert!(
        cache["path"]
            .as_str()
            .is_some_and(|path| Path::new(path).starts_with(format!("{LAUNCHD_LINKS_DIR}/cache")))
    );
    let cold = table(&file, "cold_store");
    assert_eq!(cold["kind"].as_str(), Some("s3"));
    assert!(!cold.contains_key("endpoint"));
    let endpoints: Vec<&str> = cold["endpoints"]
        .as_array()
        .expect("endpoints")
        .iter()
        .map(|endpoint| endpoint.as_str().expect("an endpoint"))
        .collect();
    assert_eq!(endpoints.len(), 6, "{endpoints:?}");
    for (at, endpoint) in endpoints.iter().enumerate() {
        assert_eq!(*endpoint, format!("http://192.0.2.{}:9300", at + 1));
    }
    let content = table(&file, "content_addressed");
    assert_eq!(content["prefix"].as_str(), Some(".tierstore/"));
    assert_eq!(content["hash"].as_str(), Some("sha256"));
    let policies = file["policy"].as_array().expect("[[policy]]");
    let kept: Vec<(Option<&str>, Option<bool>)> = policies
        .iter()
        .map(|policy| (policy["prefix"].as_str(), policy["cache"].as_bool()))
        .collect();
    assert_eq!(
        kept,
        [
            (Some("cas/"), Some(true)),
            (Some(".tierstore/"), Some(true))
        ]
    );
}

/// Asserts that the Mac runs the mount provider jobscheduler's agent asks for a job's tree: one
/// `mount-provider` interface, on a socket in a directory of its own under the Mac's tierstore
/// directory, answering trees under the Mac's mount of its `fs` interface. It would catch a Mac whose
/// jobs cannot have their inputs made local before they start.
#[test]
fn the_mac_runs_the_mount_provider_on_its_socket() {
    let file = config();
    let providers = interfaces(&file, "mount-provider");
    assert_eq!(providers.len(), 1);
    let params = providers[0]["params"].as_table().expect("params");
    assert_eq!(params.len(), 2, "{params:?}");
    assert_eq!(
        params["socket"].as_str(),
        Some(format!("{LAUNCHD_LINKS_DIR}/run/provider.sock").as_str())
    );
    assert_eq!(
        params["mountpoint"].as_str(),
        Some("/private/var/tierstore/fs")
    );
}

/// Asserts that the Mac ingests the put directories of its jobs: `local_cache.put_ingest` is the
/// put root under the Mac's tierstore directory that the installer package makes, and the node takes
/// writes, which the ingest's puts need. It would catch a Mac whose jobs' outputs are never stored.
#[test]
fn the_mac_ingests_its_jobs_put_directories() {
    let file = config();
    let cache = table(&file, "local_cache");
    assert_eq!(
        cache["put_ingest"].as_str(),
        Some(format!("{LAUNCHD_LINKS_DIR}/put").as_str())
    );
    assert_eq!(cache["write_through"].as_bool(), Some(true));
}

/// Asserts that the Mac's file names the put ingest's prefixes, `cas/b/` alone: the node ingests
/// the put directories under the prefixes its file names, and jobscheduler's agent makes each job's
/// put directory `cas/b/<build>/<nonce>` under the root. It would catch a Mac whose jobs' outputs
/// under `cas/b/` are never stored.
#[test]
fn the_mac_ingests_put_directories_under_cas_b() {
    let file = config();
    let cache = table(&file, "local_cache");
    let prefixes = cache
        .get("put_ingest_prefixes")
        .and_then(toml::Value::as_array)
        .map(|prefixes| prefixes.iter().map(toml::Value::as_str).collect::<Vec<_>>());
    assert_eq!(prefixes, Some(vec![Some("cas/b/")]));
}

/// Whether any table of `value`, at any depth, has the key `key`.
fn has_key(value: &toml::Value, key: &str) -> bool {
    match value {
        toml::Value::Table(table) => table
            .iter()
            .any(|(name, inner)| name == key || has_key(inner, key)),
        toml::Value::Array(items) => items.iter().any(|item| has_key(item, key)),
        _ => false,
    }
}

/// Asserts that the Mac's file names no fill socket and no `cache_path` anywhere, in no table and
/// no interface's params: no process serves a fill socket (the `fs` interface calls the cache in the
/// process, and refuses both keys by name), so a key of them would only be read and ignored or
/// refused; and that neither plist sets an environment variable. It would catch the fill socket of
/// the two-process layout left in the file.
#[test]
fn the_mac_names_no_fill_socket_and_no_cache_path() {
    for dict in [plist(), plist_in(&package_plist_text())] {
        assert!(!dict.contains_key("EnvironmentVariables"), "{dict:?}");
    }
    let file = toml::Value::Table(config());
    for key in ["fill_socket", "cache_path"] {
        assert!(!has_key(&file, key), "{key}");
    }
}

/// Asserts that the Mac's file has exactly one `fs` interface, that it is served on loopback only
/// (`nfs.listen` is `127.0.0.1:12049`), that its mount point is the one the mount provider answers
/// under (the provider's `mountpoint`), that its runtime directory is under `run` beside the
/// sockets and outside the cache, that the account it names is `_tierstore`, the job's, that it
/// gives the waits of the hand-over to the next image (fetch timeout 60 s, drain 10 s, dead
/// timeout 120 s), and that no key of it holds a secret. It would catch a Mac whose provider makes trees where the mount is
/// not, a file with no process to serve the mount, and an NFS socket that leaves the Mac.
#[test]
fn the_mac_has_one_fs_interface_on_the_providers_mountpoint() {
    let node = config();
    let fs = interfaces(&node, "fs");
    assert_eq!(fs.len(), 1, "one fs interface");
    let params = fs[0]["params"].as_table().expect("params");
    let providers = interfaces(&node, "mount-provider");
    assert_eq!(params["mountpoint"], providers[0]["params"]["mountpoint"]);
    assert_eq!(
        params["mountpoint"].as_str(),
        Some("/private/var/tierstore/fs")
    );
    let runtime = params["runtime_dir"].as_str().expect("runtime_dir");
    assert_eq!(runtime, format!("{LAUNCHD_LINKS_DIR}/run/fs"));
    let cache = table(&node, "local_cache")["path"].as_str().expect("path");
    assert!(
        !Path::new(runtime).starts_with(cache),
        "{runtime} in {cache}"
    );
    assert_eq!(params["owner"].as_str(), Some("_tierstore:_tierstore"));
    assert_eq!(params["client_group"].as_str(), Some("_tierstore"));
    // The waits of the hand-over to the next image are given, so that the dead timeout the load
    // checks them against is the file's own: more than the drain and the fetch timeout together.
    assert_eq!(params["fetch_timeout"].as_str(), Some("60s"));
    let nfs = table(params, "nfs");
    assert_eq!(nfs.len(), 3, "{nfs:?}");
    assert_eq!(nfs["listen"].as_str(), Some("127.0.0.1:12049"));
    assert_eq!(nfs["drain_wait"].as_str(), Some("10s"));
    assert_eq!(nfs["dead_timeout"].as_str(), Some("120s"));
    for key in params.keys() {
        assert!(!SECRET_WORDS.iter().any(|word| key.contains(word)), "{key}");
    }
}

/// Asserts that the binary itself takes the plist's command line and the shipped file: the
/// file, copied into a scratch directory with its key files and its cache there (keys of the
/// form the process reads, mode 0600), is checked by the binary run with the plist's own
/// arguments and `--check-config`, which reads the file and the key files and binds nothing, and
/// it exits 0 and says nothing; the two account names of the `fs` interface are replaced by the
/// numbers of the user and group of this process (a unit test has no `_tierstore` to look up) and
/// its mount point and runtime directory by directories of the scratch directory. It would catch a
/// file or a flag the binary refuses, which would leave the job restarting for ever.
#[test]
fn the_binary_accepts_the_plists_command_line_and_file() {
    let scratch = TestDir::under(std::env::temp_dir(), "packaging-macos-check");
    let mut text = read("tierstore.toml");
    for name in ["access.key", "daemons.key", "upstream-write.key"] {
        let key = scratch.path().join(name);
        std::fs::write(
            &key,
            format!("ID{}\nsecret-{name}-0123456789\n", name.len()),
        )
        .unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        let shipped = format!("{LAUNCHD_LINKS_DIR}/etc/{name}");
        assert!(text.contains(&shipped), "{shipped}");
        text = text.replace(&shipped, &key.display().to_string());
    }
    let facts = scratch.path().join("facts.json");
    std::fs::write(&facts, r#"{"schema":1,"host_id":"mac-7","labels":{}}"#).unwrap();
    assert!(text.contains(FACTS_PATH), "{FACTS_PATH}");
    text = text.replace(FACTS_PATH, &facts.display().to_string());
    let (uid, gid) = (
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    );
    for (shipped, own) in [
        (
            "owner = \"_tierstore:_tierstore\"",
            format!("owner = \"{uid}:{gid}\""),
        ),
        (
            "client_group = \"_tierstore\"",
            format!("client_group = \"{gid}\""),
        ),
    ] {
        assert!(text.contains(shipped), "{shipped}");
        text = text.replace(shipped, &own);
    }
    for (shipped, name) in [
        (format!("{LAUNCHD_LINKS_DIR}/cache"), "cache"),
        ("/private/var/tierstore/fs".to_owned(), "mount"),
        (format!("{LAUNCHD_LINKS_DIR}/run/fs"), "runtime"),
    ] {
        let own = scratch.path().join(name);
        std::fs::create_dir(&own).unwrap();
        assert!(text.contains(&shipped), "{shipped}");
        text = text.replace(&shipped, &own.display().to_string());
    }
    let file = scratch.path().join("tierstore.toml");
    std::fs::write(&file, text).unwrap();
    let mut words = arguments();
    words[2] = file.display().to_string();
    words.push("--check-config".to_owned());
    let out = Command::new(env!("CARGO_BIN_EXE_tierstore"))
        .args(&words[1..])
        .output()
        .expect("the binary runs");
    assert_eq!(
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned()
        ),
        (Some(0), String::new(), String::new())
    );
}

/// The program of the installer package's plist: the binary the package lays down.
const PACKAGE_PROGRAM: &str = "/Library/Application Support/tierstore/bin/tierstore";

/// The `ProgramArguments` of the property list `dict`.
fn words(dict: &BTreeMap<String, Value>) -> Vec<String> {
    match dict.get("ProgramArguments") {
        Some(Value::Array(words)) => words
            .iter()
            .map(|w| match w {
                Value::Text(t) => t.clone(),
                other => panic!("an argument is {other:?}"),
            })
            .collect(),
        other => panic!("ProgramArguments is {other:?}"),
    }
}

/// Asserts that the plist of the installer package, and the plist of hostkeeper's archive package,
/// set the soft and the hard `NumberOfFiles` to exactly 1048576. It would catch either plist going
/// back to a smaller limit, with which the open files of a build's jobs would run the process out
/// of descriptors.
#[test]
fn both_plists_allow_1048576_open_files() {
    for (name, plist) in [
        ("archive", plist()),
        ("package", plist_in(&package_plist_text())),
    ] {
        for limits in ["SoftResourceLimits", "HardResourceLimits"] {
            let Some(Value::Dict(limit)) = plist.get(limits) else {
                panic!("{name}: {limits} is a dictionary");
            };
            assert_eq!(
                limit.get("NumberOfFiles"),
                Some(&Value::Integer(1_048_576)),
                "{name}: {limits}"
            );
        }
    }
}

/// Asserts that the plist of the installer package, and the plist of hostkeeper's archive package,
/// run the job as `ProcessType` `Interactive`, which launchd does not throttle, and with `Nice` -10,
/// below the 0 the Mac's jobs run at and inside the -20 to 20 that nice(3) takes. It would catch a
/// plist going back to `Standard` or to no `Nice`, with which the jobs of a busy Mac take the CPU
/// from their own mount and reads, and a positive `Nice`, which would put the process behind them.
#[test]
fn both_plists_run_the_process_ahead_of_the_jobs() {
    for (name, plist) in [
        ("archive", plist()),
        ("package", plist_in(&package_plist_text())),
    ] {
        assert_eq!(
            plist.get("ProcessType"),
            Some(&Value::Text("Interactive".to_owned())),
            "{name}"
        );
        let Some(&Value::Integer(nice)) = plist.get("Nice") else {
            panic!("{name}: Nice is an integer");
        };
        assert_eq!(nice, -10, "{name}");
    }
}

/// Asserts that the plist of the installer package is the plist of hostkeeper's archive package
/// but for how the program starts: every other key is the same, and the archive plist's
/// `ProgramArguments` is the install step (the release `current` names, `--run-as _tierstore`, `--`)
/// in front of the copy it executes as `_tierstore`, with no `UserName` and no `GroupName`, where
/// the package's is its own binary, with the account named by those two keys, the rest of the
/// command line unchanged. It would catch a change to one plist that the other does not follow,
/// which would run a Mac with another account, limit or drain than the archive's.
#[test]
fn the_package_plist_differs_from_the_archive_plist_only_in_how_the_program_starts() {
    let archive = plist();
    let package = plist_in(&package_plist_text());
    let mut changed = archive.clone();
    let serving = arguments();
    assert_eq!(
        serving[0],
        "/usr/local/libexec/tierstore/tierstore".to_owned()
    );
    let mut own = vec![PACKAGE_PROGRAM.to_owned()];
    own.extend_from_slice(&serving[1..]);
    changed.insert(
        "ProgramArguments".to_owned(),
        Value::Array(own.into_iter().map(Value::Text).collect()),
    );
    for key in ["UserName", "GroupName"] {
        assert_eq!(
            changed.insert(key.to_owned(), Value::Text("_tierstore".to_owned())),
            None
        );
    }
    assert_eq!(package, changed);
}

/// Asserts that the archive plist's job runs as root only for the install step: it names no
/// `UserName` or `GroupName`, and the account the copy is executed as is `_tierstore`, the one the
/// installer package's plist and the Mac's file (`owner`, `client_group`) name. It would catch a
/// `UserName` put back, which would run the install step as an account that cannot enter hostkeeper's
/// package directories, and a job that serves as root.
#[test]
fn the_archive_plist_serves_as_the_service_account_through_its_install_step() {
    let job = plist();
    for key in ["UserName", "GroupName"] {
        assert!(!job.contains_key(key), "{key}");
    }
    let words = program_arguments();
    assert_eq!(flag_in(&words, "--run-as"), "_tierstore");
    assert_eq!(
        flag_in(&words, "--release"),
        "/var/lib/hostkeeper/packages/tierstore/current"
    );
    assert_eq!(
        words[..3],
        [
            "/var/lib/hostkeeper/packages/tierstore/current/bin/tierstore",
            "update-hook",
            "install-binary"
        ]
    );
    let package = plist_in(&package_plist_text());
    assert_eq!(
        package.get("UserName"),
        Some(&Value::Text("_tierstore".to_owned()))
    );
}

/// Asserts that the binary accepts the command line of the installer package's plist: run with
/// the plist's flags and `--check-config`, it gets past the flags and refuses the one thing a
/// scratch machine lacks, the file `--config` names (it says so, and does not say it met an
/// argument it does not know). It would catch a flag the binary refuses, which would leave the job
/// restarting for ever.
#[test]
fn the_binary_accepts_the_package_plists_command_line() {
    let words = words(&plist_in(&package_plist_text()));
    assert_eq!(words[0], PACKAGE_PROGRAM);
    assert_eq!(words[1], "--config");
    let mut args = words[1..].to_vec();
    args.push("--check-config".to_owned());
    let out = Command::new(env!("CARGO_BIN_EXE_tierstore"))
        .args(&args)
        .output()
        .expect("the binary runs");
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success());
    assert!(!said.contains("unexpected argument"), "{said}");
    assert!(said.contains("tierstore.toml"), "{said}");
}

/// The path of the file `name` in the directory `packaging/<dir>`.
fn packaging_file(dir: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packaging")
        .join(dir)
        .join(name)
}

/// Asserts that no property list of the packaging (hostkeeper's units and the installer package's
/// jobs) runs the `fs` verb, which serves nothing and exits 2, that neither directory holds a
/// `tierstore-fs.plist`, and that `packaging/macos` holds no `fs.toml`: the file system of a Mac is
/// the `fs` interface of the one process. It would catch a job left that restarts a process that
/// exits at once every ten seconds, and a package that installs the plist of the process of the
/// two-process layout, which the update hook would then boot out and in around every update.
#[test]
fn no_plist_of_the_packaging_runs_the_fs_verb() {
    for dir in ["hostkeeper/units", "macos-pkg"] {
        assert!(
            !packaging_file(dir, "tierstore-fs.plist").exists(),
            "{dir} holds tierstore-fs.plist"
        );
        let listing = std::fs::read_dir(packaging_file(dir, "")).unwrap();
        let mut plists = 0;
        for entry in listing {
            let path = entry.unwrap().path();
            if path
                .extension()
                .is_none_or(|extension| extension != "plist")
            {
                continue;
            }
            plists += 1;
            let text = std::fs::read_to_string(&path).unwrap();
            let job = words(&plist_in(&text));
            assert!(!job.iter().any(|word| word == "fs"), "{}", path.display());
        }
        assert_eq!(plists, 1, "{dir} holds the one plist, tierstore.plist");
    }
    assert!(!dir().join("fs.toml").exists(), "packaging/macos/fs.toml");
}

/// The drain of a process on macOS that is given no part of it: the macOS defaults of
/// `server.drain_lb_wait` (1 s) and `server.drain_deadline` (60 s).
const MACOS_DRAIN_SECS: i64 = 1 + 60;

/// The longest unmount of the file system: four steps, each at most the largest
/// `fs.nfs.unmount_wait` (25 s) and 5 s to collect a killed command.
const LONGEST_UNMOUNT_SECS: i64 = 4 * (25 + 5);

/// Asserts that both plists of the main job (the archive package's and the installer package's)
/// give launchd 210 seconds after SIGTERM (`ExitTimeOut`), which is more than the drain and the
/// longest unmount of the file system after it, start the process again after 10 seconds
/// (`ThrottleInterval`: a hard mount waits for its server), and leave
/// `AbandonProcessGroup` out, so that the kill of the job takes a helper command the process left
/// with it (docs/design/one-service.md section 1.4). It would catch the 90 s and 30 s of the job of
/// the S3 process alone left in place, with which launchd kills the one process in the middle of
/// its unmount, and a job whose kill leaves a stray `umount` or `diskutil` running.
#[test]
fn the_plist_waits_210_seconds_on_exit() {
    for (name, job) in [
        ("archive", plist()),
        ("package", plist_in(&package_plist_text())),
    ] {
        let Some(&Value::Integer(exit)) = job.get("ExitTimeOut") else {
            panic!("{name}: ExitTimeOut is an integer");
        };
        assert_eq!(exit, 210, "{name}");
        assert!(exit > MACOS_DRAIN_SECS + LONGEST_UNMOUNT_SECS, "{name}");
        assert_eq!(
            job.get("ThrottleInterval"),
            Some(&Value::Integer(10)),
            "{name}"
        );
        assert!(!job.contains_key("AbandonProcessGroup"), "{name}");
    }
}
