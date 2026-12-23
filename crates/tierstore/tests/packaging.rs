//! The example unit of the `tierstore` binary (`packaging`) against the binary: the command line
//! parses as the binary parses it and names an example file the binary's loader takes, no secret
//! is on it or in that file, the stop timeout covers the drain, nothing starts the unit by
//! itself, and it runs as the account that the sysusers.d entry makes; and the start check of the
//! deb and rpm template refuses a cache volume its unit cannot make, and the binary answers that
//! unit's command line, `tierstore cache-volume --config <file>`. The files of the update
//! hook (`packaging/hostkeeper/units`) are checked in `packaging_hostkeeper.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use clap::Parser;
use tierstore::server::cli::{Args, Cli};
use tierstore_testkit::dir::TestDir;

#[path = "packaging/secrets.rs"]
mod secrets;

use secrets::assert_no_secret_in_the_flags_or_the_file;

/// The directory of the example files.
fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging")
}

/// The text of a file of the directory.
fn read(file: &str) -> String {
    std::fs::read_to_string(dir().join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

/// The values of the `key=` lines of a unit, its `\` continuations joined.
fn values(unit: &str, key: &str) -> Vec<String> {
    let joined = unit.replace("\\\n", " ");
    let prefix = format!("{key}=");
    joined
        .lines()
        .filter_map(|line| line.strip_prefix(prefix.as_str()))
        .map(str::to_owned)
        .collect()
}

/// The value of the one `key=` line of a unit.
fn value(unit: &str, key: &str) -> String {
    let mut found = values(unit, key);
    assert_eq!(found.len(), 1, "{key} appears once: {found:?}");
    found.remove(0)
}

/// The words of the unit's `ExecStart=`.
fn exec_start(unit: &str) -> Vec<String> {
    value(unit, "ExecStart")
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// The example of the file the unit is placed with, `/etc/tierstore/config.toml` on the host: a
/// storage node's. The unit's hardening (`ProtectSystem=strict`, no capability) leaves no
/// writable cache directory and no FUSE mount, so the packages' example `config.toml`, a cache
/// node's with an `fs` interface, is the template's (`packaging_hostkeeper.rs` checks it).
const UNIT_FILE: &str = "storage-node.toml";

/// The settings a command line stands for (the program name first): its flags parsed as the
/// binary parses them, and the file `--config` names, `/etc/tierstore/config.toml`, read from its
/// example in `packaging`, [`UNIT_FILE`].
fn settings(words: Vec<String>) -> Cli {
    let args = Args::try_parse_from(&words).expect("the unit's flags");
    let on_host = args.config.expect("--config");
    assert_eq!(on_host, Path::new("/etc/tierstore/config.toml"));
    let text = read(UNIT_FILE);
    assert_eq!(args.drain_lb_wait, None, "the drain is the file's keys");
    assert_eq!(args.drain_deadline, None, "the drain is the file's keys");
    Cli::from_config_text(&text).expect("the unit's file")
}

/// The settings of the unit's command line.
fn parse(unit: &str) -> Cli {
    settings(exec_start(unit))
}

/// Asserts that the command line of the unit runs the binary of the release as `tierstore`, that
/// it parses with the flags the binary has, and that the file it names (its example,
/// [`UNIT_FILE`]) is one the binary's loader takes and describes two different S3 tiers, each with an endpoint, and
/// four key files of absolute paths that are not the same file: the full key, one read-only key
/// (the daemons') and the key of each tier.
#[test]
fn the_command_line_is_the_binarys_flags_for_two_s3_tiers() {
    let unit = read("tierstore.service");
    assert_eq!(exec_start(&unit)[0], "/usr/libexec/tierstore/tierstore");
    let cli = parse(&unit);
    assert!(cli.hot.starts_with("s3:"), "{}", cli.hot);
    assert!(cli.cold.starts_with("s3:"), "{}", cli.cold);
    assert_ne!(cli.hot, cli.cold);
    for endpoint in [&cli.hot_endpoint, &cli.cold_endpoint] {
        let endpoint = endpoint.as_deref().expect("an endpoint");
        assert!(endpoint.starts_with("http://"), "{endpoint}");
    }
    let hot_key = cli.hot_credentials_file.as_deref();
    let hot_key = hot_key.expect("hot_store.credentials_file");
    let cold_key = cli.cold_credentials_file.as_deref();
    let cold_key = cold_key.expect("cold_store.credentials_file");
    let readers = &cli.read_only_key_file;
    assert_eq!(readers.len(), 1, "{readers:?}");
    let read_only_key = readers[0].as_path();
    let files = [
        cli.access_key_file.as_path(),
        read_only_key,
        hot_key,
        cold_key,
    ];
    for file in files {
        assert!(file.is_absolute(), "{file:?}");
    }
    let distinct: BTreeSet<&Path> = files.into_iter().collect();
    assert_eq!(distinct.len(), 4);
}

/// Asserts that no secret is on the command line, in the file it names or in the environment of
/// the unit: no flag's name speaks of a key, a secret, a credential, a token or a password, the
/// keys of the file whose names do are the four that name a file (`_file` or `_files`), and the
/// unit sets no environment variable and reads no environment file. And that the packages'
/// example, `config.toml`, a cache node's, names its three keys by their files too, beside the
/// flags of the template that reads it.
#[test]
fn no_secret_is_on_the_command_line_or_in_the_environment() {
    let unit = read("tierstore.service");
    assert_no_secret_in_the_flags_or_the_file(&exec_start(&unit), &read(UNIT_FILE), 4);
    let template = exec_start(&read("tierstore@.service"));
    assert_no_secret_in_the_flags_or_the_file(&template, &read("config.toml"), 3);
    let lines = unit.lines();
    let environment = lines.filter(|line| line.starts_with("Environment"));
    assert_eq!(environment.count(), 0);
}

/// Asserts that systemd stops the unit with SIGTERM, which the binary drains on, after a timeout
/// that is no shorter than the wait of the load balancers plus the deadline of the drain plus the
/// 5 s the reconciler's lease release may take (`STOP_WAIT` in `cli_reconcile.rs`), so that a drain in
/// progress is not cut by SIGKILL; and that a start that fails is tried again, after 2 s and after
/// a wait that grows in ten steps to 60 s, with no start limit and so never left failed for good,
/// except when the file system of a cache directory answered the check of the cache wrongly (exit
/// status 3) or a directory hot tier is held by another instance (exit status 4), which a restart
/// cannot mend; a command line or a file the process refused (exit status 2) is tried again, so a
/// mended file is picked up.
#[test]
fn the_stop_timeout_covers_the_drain_and_a_start_that_cannot_be_mended_is_not_restarted() {
    let unit = read("tierstore.service");
    let cli = parse(&unit);
    assert_eq!(value(&unit, "KillSignal"), "SIGTERM");
    let seconds: u64 = value(&unit, "TimeoutStopSec").parse().expect("seconds");
    let drain = cli.drain_lb_wait + cli.drain_deadline + Duration::from_secs(5);
    let timeout = Duration::from_secs(seconds);
    assert!(timeout >= drain, "{timeout:?} is less than {drain:?}");
    assert_eq!(value(&unit, "Restart"), "on-failure");
    assert_eq!(value(&unit, "RestartPreventExitStatus"), "3 4");
    // A start that fails for ever (an address in use, a file that does not load) is never left
    // failed: no start limit, and a restart wait that grows from 2 s to 60 s.
    assert_eq!(value(&unit, "RestartSec"), "2");
    assert_eq!(value(&unit, "RestartSteps"), "10");
    assert_eq!(value(&unit, "RestartMaxDelaySec"), "60");
    assert_eq!(value(&unit, "StartLimitIntervalSec"), "0");
    assert_eq!(values(&unit, "StartLimitBurst"), Vec::<String>::new());
}

/// Asserts that the unit checks the file before it serves: its one `ExecStartPre=` is the words of
/// `ExecStart=` and `--check-config`, as the account of the unit (no `+` or other prefix of
/// privileges), so a file the process refuses fails the start before `ExecStart=` and is tried
/// again. It would catch a unit with no check, one that checks another file than it serves, and
/// one that runs the check as root.
#[test]
fn the_unit_checks_the_file_as_its_account_before_it_serves() {
    let unit = read("tierstore.service");
    let pre = values(&unit, "ExecStartPre");
    assert_eq!(pre.len(), 1, "{pre:?}");
    let words: Vec<String> = pre[0].split_whitespace().map(str::to_owned).collect();
    let mut checked = exec_start(&unit);
    checked.push("--check-config".to_owned());
    assert_eq!(words, checked);
    assert!(words[0].starts_with('/'), "{words:?}: no prefix");
    let text: Vec<&str> = unit.lines().collect();
    let at = |prefix: &str| {
        text.iter()
            .position(|line| line.starts_with(prefix))
            .unwrap()
    };
    assert!(at("ExecStartPre=") < at("ExecStart="));
}

/// Asserts that placing the unit starts nothing: it has no `[Install]` section, nothing in it
/// makes another unit want or require it, and it is skipped until the access key file, which
/// its command line names, exists.
#[test]
fn the_unit_is_not_enabled_by_placing_it() {
    let unit = read("tierstore.service");
    let sections = unit.lines().filter(|line| line.trim() == "[Install]");
    assert_eq!(sections.count(), 0);
    for key in ["WantedBy", "RequiredBy", "Alias"] {
        assert_eq!(values(&unit, key), Vec::<String>::new(), "{key}");
    }
    let access_key = parse(&unit).access_key_file;
    let condition = value(&unit, "ConditionPathExists");
    assert_eq!(PathBuf::from(condition), access_key);
}

/// Asserts that the unit runs as an account that is not root, that the sysusers.d entry makes
/// exactly that one account, and that it has no login shell.
#[test]
fn the_unit_runs_as_the_account_the_sysusers_entry_makes() {
    let unit = read("tierstore.service");
    let user = value(&unit, "User");
    assert_ne!(user, "root");
    let sysusers = read("tierstore.conf");
    let entries: Vec<&str> = sysusers
        .lines()
        .filter(|line| line.starts_with("u "))
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let words: Vec<&str> = entries[0].split_whitespace().collect();
    assert_eq!(words[1], user);
    assert_eq!(words.last(), Some(&"/usr/sbin/nologin"));
}

/// Asserts that the unit and the template of the deb and rpm packages set `LimitNOFILE` to exactly
/// 1048576. It would catch either going back to a smaller limit, with which the open files of a
/// build's jobs would run the process out of descriptors.
#[test]
fn the_units_allow_1048576_open_files() {
    for file in ["tierstore.service", "tierstore@.service"] {
        assert_eq!(value(&read(file), "LimitNOFILE"), "1048576", "{file}");
    }
}

/// Asserts that the unit keeps the hardening of the repository's other example units that this
/// process can run under: no new privileges, a read-only file system, a private `/tmp`, and no
/// capability.
#[test]
fn the_unit_is_hardened() {
    let unit = read("tierstore.service");
    let wanted = [
        ("NoNewPrivileges", "yes"),
        ("ProtectSystem", "strict"),
        ("PrivateTmp", "yes"),
        ("CapabilityBoundingSet", ""),
    ];
    for (key, want) in wanted {
        assert_eq!(value(&unit, key), want, "{key}");
    }
}

/// Asserts that `tierstore --config <file> --check-config`, the start check of the template
/// (`ExecStartPre=`), refuses a cache node's file whose `[local_cache.volume]` names an image with
/// no size, with exit status 2 and the key named on standard error, and takes the same file with
/// the size given: so an instance never starts on a file whose cache volume's unit cannot make
/// its image.
#[test]
fn the_start_check_refuses_a_cache_volume_image_with_no_size() {
    let dir = TestDir::under(std::env::temp_dir(), "pk-volume");
    let key = dir.path().join("access.key");
    std::fs::write(&key, "AKIDVOLUME\nsecret-of-the-volume-test\n").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mount = dir.path().join("volume");
    let cache = mount.join("kbf-cas");
    std::fs::create_dir_all(&cache).unwrap();
    let image = dir.path().join("volume.img");
    let file = dir.path().join("config.toml");
    let check = |size: &str| {
        let text = format!(
            "[[interface]]\ntype = \"s3\"\nparams = {{ addresses = [\"127.0.0.1:0\"] }}\n\n\
             [server]\nproxy_id = \"c1\"\nbucket = \"cas\"\naccess_key_file = {key:?}\n\n\
             [local_cache]\npath = {cache:?}\nbudget = \"1MiB\"\nfree_floor = 0\n\n\
             [local_cache.volume]\nmount = {mount:?}\nimage = {image:?}\n{size}\n\
             [cold_store]\nkind = \"memory\"\n\n[[policy]]\nprefix = \"cas/\"\ncache = true\n"
        );
        std::fs::write(&file, text).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_tierstore"))
            .env_clear()
            .arg("--config")
            .arg(&file)
            .arg("--check-config")
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (status, stderr) = check("");
    assert_eq!(status, Some(2), "{stderr}");
    assert!(
        stderr.contains("local_cache.volume.size: it is needed"),
        "{stderr}"
    );
    let (status, stderr) = check("size = \"210GiB\"");
    assert_eq!((status, stderr.as_str()), (Some(0), ""));
}

/// Asserts that the binary answers the volume unit's command line,
/// `tierstore cache-volume --config <file>`, through its dispatch of the verbs and the verb's
/// parser: on a file without `[local_cache.volume]` it exits 0 and says on standard output that
/// there is nothing to do, with nothing on standard error; on a file whose table names an image
/// with no size it exits 2 and says why on standard error, with nothing on standard output.
/// Neither mounts or makes anything.
#[cfg(target_os = "linux")]
#[test]
fn the_binary_runs_the_cache_volume_verb_of_the_unit() {
    let dir = TestDir::under(std::env::temp_dir(), "pk-volume-verb");
    let file = dir.path().join("config.toml");
    let run = |text: &str| {
        std::fs::write(&file, text).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_tierstore"))
            .env_clear()
            .arg("cache-volume")
            .arg("--config")
            .arg(&file)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let shown = file.display();
    assert_eq!(
        run("[local_cache]\npath = \"/var/lib/tierstore-cache/kbf-cas\"\n"),
        (
            Some(0),
            format!("{shown} has no [local_cache.volume]: nothing to do\n"),
            String::new()
        )
    );
    assert_eq!(
        run(
            "[local_cache]\npath = \"/var/lib/tierstore-cache/kbf-cas\"\n\n\
             [local_cache.volume]\nmount = \"/var/lib/tierstore-cache\"\n\
             image = \"/var/lib/tierstore-cache.img\"\n"
        ),
        (
            Some(2),
            String::new(),
            format!("tierstore cache-volume: {shown}: local_cache.volume.size: it is needed\n")
        )
    );
}
