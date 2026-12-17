//! The flags of the binary: their defaults, parsing and help. The settings made of them and the
//! checks run before a start are in the two modules below. The reconciler's loop is tested in
//! `cli_reconcile_tests`.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::{CommandFactory, Parser};
use tierstore_testkit::dir::TestDir;

use crate::server::config_testing::{DEFAULT_DRAIN, MINIMAL};
use crate::server::local_cache::LocalTierFailure;
use crate::server::{AccessKey, Drained};

use super::super::cli_serve::cut_note;
use super::{
    Args, COMMANDS_HELP, Cli, InvalidFlags, S3Client, S3Flags, build, commands, exit_status,
    open_tier, parse_duration, probe_run_id, read_key, share, tier,
};

#[path = "cli_tests/blocking.rs"]
mod blocking;
#[path = "cli_tests/settings.rs"]
mod settings;
#[path = "cli_tests/startup.rs"]
mod startup;
#[path = "cli_tests/tiers.rs"]
mod tiers;

/// The JSON form of a key file with the id `JSONID` and the secret `json-secret-0123456789`.
const JSON_KEY: &str =
    r#"{"access_key_id": "JSONID", "secret_access_key": "json-secret-0123456789"}"#;

/// The file of a start that serves `127.0.0.1:0` over two memory tiers, with `key_file` as the
/// full key.
fn text_with_key(key_file: &str) -> String {
    let given = format!("access_key_file = \"{key_file}\"");
    assert!(MINIMAL.contains("access_key_file = \"key\""));
    MINIMAL.replacen("access_key_file = \"key\"", &given, 1)
}

/// A key file in `dir`, called `name`, with this text and mode.
fn key_file(dir: &TestDir, name: &str, text: &str, mode: u32) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
    path
}

/// The settings of a start with a good key file in `dir`.
fn cli(dir: &TestDir) -> Cli {
    let path = key_file(dir, "key", "AKID\nsecret-0123456789\n", 0o600);
    Cli::from_config_text(&text_with_key(path.to_str().unwrap())).unwrap()
}

/// Asserts that a duration is a whole number with a unit of `ms`, `s`, `m` or `h`, and that a
/// number without a unit, a unit without a number, other units, fractions, signs, white space
/// and numbers too large are refused with a message that says what is expected.
#[test]
fn a_duration_is_a_number_and_a_unit() {
    let valid = [
        ("0s", 0),
        ("250ms", 250),
        ("10s", 10_000),
        ("15m", 900_000),
        ("2h", 7_200_000),
        ("007ms", 7),
    ];
    for (text, millis) in valid {
        let want = Duration::from_millis(millis);
        assert_eq!(parse_duration(text), Ok(want), "{text}");
    }
    let invalid = [
        "",
        "10",
        "ms",
        "10x",
        "1.5s",
        "-5s",
        " 5s",
        "18446744073709551615h",
        "99999999999999999999999s",
    ];
    for text in invalid {
        let why = parse_duration(text).unwrap_err();
        assert!(why.contains("is not a duration"), "{text}: {why}");
    }
}

/// Asserts that the keys that have defaults have them: the water marks at 80, 70 and 95
/// percent, a drain of 10 seconds and 15 minutes, 16 parallel copies, and so on.
#[test]
fn the_keys_have_their_defaults() {
    let cli = Cli::from_config_text(MINIMAL).unwrap();
    assert_eq!(cli.listen, vec!["127.0.0.1:0".parse().unwrap()]);
    assert!(cli.oci_listen.is_empty());
    assert_eq!(cli.proxy_id, "p1");
    assert_eq!(cli.hot, "memory");
    assert_eq!(cli.cold, "memory");
    assert_eq!(cli.hot_bytes, 1000);
    assert_eq!(cli.bucket, "tier-bucket");
    assert_eq!(cli.region, "us-east-1");
    assert_eq!((cli.high_water, cli.low_water, cli.critical), (80, 70, 95));
    assert_eq!(cli.drain_lb_wait, DEFAULT_DRAIN.0);
    assert_eq!(cli.drain_deadline, DEFAULT_DRAIN.1);
    assert_eq!(cli.copy_parallel, 16);
    assert_eq!(cli.lease_ttl, Duration::from_secs(30));
    assert_eq!(cli.usage_stale_after, Duration::from_secs(120));
    assert_eq!(cli.max_request_bytes, 256 << 20);
    assert_eq!(cli.max_concurrent_puts, 32);
    assert_eq!(cli.delete_concurrency, 16);
    assert_eq!(cli.put_permit_wait, Duration::from_secs(15));
    assert_eq!(cli.put_min_bytes_per_sec, 1024);
    assert_eq!(cli.put_rate_grace, Duration::from_secs(30));
    assert_eq!(cli.body_idle_timeout, Duration::from_secs(30));
    assert_eq!(cli.aws_chunked_max_line_bytes, 1024);
    assert_eq!(cli.s3_request_timeout, Duration::from_secs(60));
    let s3_flags = [
        cli.hot_endpoint.is_some(),
        cli.hot_region.is_some(),
        cli.hot_credentials_file.is_some(),
        cli.cold_endpoint.is_some(),
        cli.cold_region.is_some(),
        cli.cold_credentials_file.is_some(),
    ];
    assert!(!s3_flags.contains(&true), "no S3 flag by default");
    assert!(cli.read_only_key_file.is_empty());
    assert!(cli.presign_key_file.is_empty());
    assert!(cli.gc_key_file.is_empty());
    assert!(cli.scoped_key_file.is_empty());
    assert!(cli.grant_key_file.is_empty());
    assert_eq!(cli.presign_max_expires, Duration::from_secs(900));
    assert_eq!(cli.grant_max_lifetime, None);
    assert!(cli.skip_backend_check.is_empty());
    assert_eq!(cli.backend_check_wait, None);
    assert_eq!(cli.hot_conditional_delete, None);
    assert_eq!(cli.cold_conditional_delete, None);
}

/// Asserts that the reconciler of a process is named apart from its proxy, so that the entry of
/// a client put of the proxy is never taken for a copy of the reconciler that holds the lease.
#[test]
fn the_reconciler_has_a_name_of_its_own() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-names");
    let cli = cli(&dir);
    let built = build(&cli).expect("built");
    assert_eq!(built.proxy.proxy_id, cli.proxy_id);
    assert_eq!(
        built.reconciler.holder,
        format!("{}/reconciler", cli.proxy_id)
    );
    assert_ne!(built.reconciler.holder, built.proxy.proxy_id);
}

/// Asserts that a slot given in the file reaches the settings of the server, where `/metricz`
/// reads it, and that a start without one leaves them without.
#[test]
fn the_slot_reaches_the_server_settings() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-slot");
    let mut cli = cli(&dir);
    assert_eq!(build(&cli).expect("built").server.slot, None);
    cli.slot = Some(9301);
    assert_eq!(build(&cli).expect("built").server.slot, Some(9301));
}

/// Asserts that the help names `--config` and none of the flags that went or that are for a host
/// updater (`--check-config`, `--capabilities`) or kept for old units (the two of the drain), which
/// the parser still takes; and that the version names the package version.
#[test]
fn the_help_names_the_flags_of_a_run_and_the_version_the_package() {
    let help = Args::command().render_long_help().to_string();
    assert!(help.contains("--config"));
    for hidden in [
        "--check-config",
        "--capabilities",
        "--drain-lb-wait",
        "--drain-deadline",
    ] {
        assert!(!help.contains(hidden), "{hidden}");
    }
    let taken = Args::try_parse_from([
        "tierstore",
        "--config=f",
        "--check-config",
        "--capabilities",
        "--drain-lb-wait=1s",
        "--drain-deadline=2s",
    ])
    .unwrap();
    assert!(taken.check_config && taken.capabilities);
    assert_eq!(taken.drain_lb_wait, Some(Duration::from_secs(1)));
    assert_eq!(taken.drain_deadline, Some(Duration::from_secs(2)));
    for gone in ["--listen", "--hot", "--print-config", "--oci-listen"] {
        assert!(!help.contains(gone), "{gone}");
    }
    let version = Args::try_parse_from(["tierstore", "--version"]);
    let shown = version.unwrap_err().to_string();
    assert!(
        shown.contains(crate::server::build_info::RELEASE_VERSION),
        "{shown}"
    );
}

/// Asserts that a storage node's file reaches the built server settings: the front of the file
/// of `GOLDEN` (a `put_permit_wait` of 25 s, not the 15 s a `ServerConfig` has by itself), given
/// a key file that exists, makes a server whose wait for a put permit is 25 s.
#[test]
fn the_put_permit_wait_of_a_file_reaches_the_built_server() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-permit-wait-file");
    let from_file = crate::server::config::from_text(
        crate::server::config_testing::GOLDEN,
        crate::server::config_testing::DEFAULTS,
    )
    .unwrap();
    let mut front = from_file.front();
    assert_eq!(front.put_permit_wait, Duration::from_secs(25));
    front.access_key_file = key_file(&dir, "key", "AKID\nsecret-0123456789-abcdefghij\n", 0o600);
    front.read_only_key_file = Vec::new();
    front.presign_key_file = Vec::new();
    front.gc_key_file = Vec::new();
    front.scoped_key_file = Vec::new();
    front.grant_key_file = Vec::new();
    front.tls = crate::server::front::S3Tls::default();
    let server = crate::server::front::server_config(&front, Arc::new(crate::SystemClock), false)
        .expect("a server");
    assert_eq!(server.put_permit_wait, Duration::from_secs(25));
}

/// Asserts that the command line a reference is made from is the start and then each verb clap
/// parses, by the program name it is parsed under, and that each passes clap's own checks of a
/// command.
#[test]
fn the_commands_are_the_start_and_then_the_verbs_clap_parses() {
    let all = commands();
    let names: Vec<&str> = all
        .iter()
        .map(|command| command.get_bin_name().unwrap_or_default())
        .collect();
    assert_eq!(
        names,
        [
            "tierstore",
            "tierstore format-epoch",
            "tierstore entries",
            "tierstore attachments",
            "tierstore gc",
            "tierstore stub-backfill",
            "tierstore tree",
            "tierstore mount",
            "tierstore unmount",
            "tierstore outbox",
        ]
    );
    for command in all {
        command.debug_assert();
    }
}

/// Asserts that `tierstore --help` ends with a `Commands:` block that lists each verb clap parses,
/// in the order of [`commands`], by its name and its `about`, in clap's layout (two spaces, the
/// name padded to the longest and two spaces more, the `about`), so that the build's command
/// reference finds every verb from the help. Catches a verb added to the binary and not to the
/// help (its page would be missing from the reference), a verb renamed in one place, and an
/// `about` changed in one place.
#[test]
fn the_help_of_a_start_lists_every_verb_clap_parses() {
    let verbs: Vec<(String, String)> = commands()
        .iter()
        .skip(1)
        .map(|command| {
            let name = command.get_bin_name().unwrap_or_default();
            let about = command.get_about().map(ToString::to_string);
            (
                name.strip_prefix("tierstore ").unwrap_or(name).to_owned(),
                about.unwrap_or_default(),
            )
        })
        .collect();
    let width = verbs.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    let mut expected = String::from("Commands:\n");
    for (name, about) in &verbs {
        expected.push_str(&format!("  {name:<width$}  {about}\n"));
    }
    expected.push_str("\nEach command answers `tierstore <command> --help`.");
    assert_eq!(COMMANDS_HELP, expected);
    let help = Args::command().render_long_help().to_string();
    assert!(help.trim_end().ends_with(COMMANDS_HELP), "{help}");
}
