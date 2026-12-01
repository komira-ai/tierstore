//! The `nfs` params of an `fs` interface: defaults, every key, every refusal, and that params
//! without it load.

use std::net::SocketAddr;
use std::time::Duration;

use crate::server::treefs::config::{TEST_PLACE, builders, from_params};

use super::NfsSettings;

/// The keys every `fs` interface needs.
const NEEDED: &str = "client_group = \"77\"\nowner = \"1000:1001\"\n";

/// The name of the key `name` of the `nfs` params, as a refusal says it.
fn key(name: &str) -> String {
    format!("{TEST_PLACE}.nfs.{name}")
}

fn with(nfs: &str) -> String {
    format!("{NEEDED}\n[nfs]\n{nfs}")
}

fn refused(nfs: &str) -> String {
    from_params(&with(nfs), &builders).unwrap_err().to_string()
}

/// Asserts that params without `nfs` load with the defaults, and that an empty table gives the
/// same.
#[test]
fn params_without_the_nfs_table_still_load() {
    let settings = from_params(NEEDED, &builders).unwrap();
    assert_eq!(settings.nfs, NfsSettings::default());
    assert_eq!(
        from_params(&with(""), &builders).unwrap().nfs,
        NfsSettings::default()
    );
}

/// Asserts the defaults of the table.
#[test]
fn nfs_table_defaults() {
    let nfs = NfsSettings::default();
    assert_eq!(nfs.listen, "127.0.0.1:12049".parse::<SocketAddr>().unwrap());
    assert!(nfs.mount);
    assert_eq!(nfs.mount_user, None);
    assert_eq!(nfs.mount_wait, Duration::from_secs(30));
    assert_eq!(nfs.mount_retry, Duration::from_millis(500));
    assert_eq!(nfs.jukebox_after, Duration::from_secs(20));
}

/// Asserts that every key set in the table is taken.
#[test]
fn every_nfs_key_is_taken_when_it_is_set() {
    let text = with(
        "listen = \"127.0.0.2:9999\"\nmount = false\nmount_user = \"build.user-1\"\n\
         mount_wait = \"2m\"\nmount_retry = \"1s\"\n\
         jukebox_after = \"750ms\"\n",
    );
    let nfs = from_params(&text, &builders).unwrap().nfs;
    assert_eq!(nfs.listen, "127.0.0.2:9999".parse::<SocketAddr>().unwrap());
    assert!(!nfs.mount);
    assert_eq!(nfs.mount_user.as_deref(), Some("build.user-1"));
    assert_eq!(
        (nfs.mount_wait, nfs.mount_retry),
        (Duration::from_secs(120), Duration::from_secs(1))
    );
    assert_eq!(nfs.jukebox_after, Duration::from_millis(750));
}

/// Asserts that `fd_cache_shards` and `fd_cache_per_shard`, keys of a release that read the files
/// of a tree from the cache, load whatever their values (0 and a number over their old bounds
/// too): they are ignored, with one warning each that names the key, and the settings are those of
/// the table without them.
#[test]
fn the_retired_fd_cache_keys_load_with_one_warning_each_and_change_nothing() {
    use crate::server::treefs::testing::{Logged, logged};
    let without = from_params(&with("mount = false\n"), &builders)
        .unwrap()
        .nfs;
    for (shards, per_shard) in [(0, 0), (8, 9), (5000, 70_000)] {
        let log = Logged::default();
        let guard = logged(&log, tracing::Level::WARN);
        let text = with(&format!(
            "mount = false\nfd_cache_shards = {shards}\nfd_cache_per_shard = {per_shard}\n"
        ));
        let nfs = from_params(&text, &builders).unwrap().nfs;
        drop(guard);
        assert_eq!(nfs, without, "{shards} {per_shard}");
        assert_eq!(
            log.text(),
            format!(
                "tierstore: config key {TEST_PLACE}.nfs.fd_cache_shards is not known to this \
                 release and is ignored\n\
                 tierstore: config key {TEST_PLACE}.nfs.fd_cache_per_shard is not known to this \
                 release and is ignored\n"
            ),
            "{shards} {per_shard}"
        );
    }
}

/// Asserts that every key whose value is out of its range, or is not what the key takes, is
/// refused with the key's name.
#[test]
fn each_nfs_key_rejects_out_of_range_values_by_name() {
    let cases = [
        ("mount_wait = \"0s\"", "mount_wait"),
        ("mount_wait = \"2h\"", "mount_wait"),
        ("mount_retry = \"0ms\"", "mount_retry"),
        ("mount_retry = \"2m\"", "mount_retry"),
        ("jukebox_after = \"0ms\"", "jukebox_after"),
        ("jukebox_after = \"11m\"", "jukebox_after"),
        ("mount_user = \"\"", "mount_user"),
        ("mount_user = \"-o\"", "mount_user"),
        ("mount_user = \"a b\"", "mount_user"),
        ("mount_user = \"a/b\"", "mount_user"),
        (
            &format!("mount_user = \"{}\"", "u".repeat(65)),
            "mount_user",
        ),
        ("listen = \"not an address\"", "listen"),
    ];
    for (line, name) in cases {
        let why = refused(line);
        assert!(why.contains(&key(name)), "{line}: {why}");
    }
}

/// Asserts that the address must be on loopback, IPv4: the protocol has no authentication a
/// network could rely on.
#[test]
fn nfs_listen_must_be_loopback() {
    for address in [
        "0.0.0.0:12049",
        "192.168.1.5:12049",
        "[::1]:12049",
        "[::]:12049",
        "10.0.0.1:1",
    ] {
        let why = refused(&format!("listen = \"{address}\""));
        assert!(
            why.contains(&key("listen")) && why.contains("loopback"),
            "{address}: {why}"
        );
    }
    let nfs = from_params(&with("listen = \"127.0.0.1:0\""), &builders)
        .unwrap()
        .nfs;
    assert_eq!(nfs.listen.port(), 0);
}

/// Asserts the drain wait: 10 s by default, a value in range taken, and one of 0 or above an hour
/// refused by name.
#[test]
fn the_drain_wait_is_taken_in_its_range() {
    assert_eq!(NfsSettings::default().drain_wait, Duration::from_secs(10));
    let set = from_params(&with("drain_wait = \"2s\"\n"), &builders)
        .unwrap()
        .nfs;
    assert_eq!(set.drain_wait, Duration::from_secs(2));
    for line in ["drain_wait = \"0s\"", "drain_wait = \"2h\""] {
        let why = refused(line);
        assert!(why.contains(&key("drain_wait")), "{line}: {why}");
    }
}

/// Asserts the dead timeout of the mount: by default `fs.fetch_timeout` and the default drain of
/// 10 s (rounded up to whole seconds) and 20 s, so it follows a file's own fetch timeout; a value given is taken when it is
/// more than `fs.fetch_timeout`; one at or below it, or above two hours, is refused at load with
/// the key's name and why. Catches a mount that the client gives up on during a fill the server
/// still waits for, and two settings that can be set against each other.
#[test]
fn the_dead_timeout_is_more_than_the_fetch_timeout() {
    assert_eq!(NfsSettings::default().dead_timeout, Duration::from_secs(90));
    let fetch = |fetch: &str, nfs: &str| {
        let text = format!("{NEEDED}fetch_timeout = \"{fetch}\"\n\n[nfs]\n{nfs}");
        from_params(&text, &builders).map(|settings| settings.nfs.dead_timeout)
    };
    let without_table = format!("{NEEDED}fetch_timeout = \"2m\"\n");
    assert_eq!(
        from_params(&without_table, &builders)
            .unwrap()
            .nfs
            .dead_timeout,
        Duration::from_secs(150)
    );
    assert_eq!(fetch("2m", "").unwrap(), Duration::from_secs(150));
    assert_eq!(fetch("1500ms", "").unwrap(), Duration::from_secs(32));
    // The drain of the hand-over is set short, so that only the fetch timeout bounds the value
    // (the hand-over's own bound is the next test's).
    assert_eq!(
        fetch("60s", "dead_timeout = \"61s\"\ndrain_wait = \"1ms\"").unwrap(),
        Duration::from_secs(61)
    );
    assert_eq!(
        fetch("60s", "dead_timeout = \"60s\"")
            .unwrap_err()
            .to_string(),
        format!(
            "{}: 60000ms is not more than {TEST_PLACE}.fetch_timeout (60000ms): a fill that the \
             server still waits for would end the mount",
            key("dead_timeout")
        )
    );
    assert!(
        fetch("2m", "dead_timeout = \"90s\"")
            .unwrap_err()
            .to_string()
            .starts_with(&format!(
                "{}: 90000ms is not more than {TEST_PLACE}.fetch_timeout",
                key("dead_timeout")
            )),
    );
    assert_eq!(
        fetch("60s", "dead_timeout = \"3h\"")
            .unwrap_err()
            .to_string(),
        format!("{}: 10800000ms is more than 7200000ms", key("dead_timeout"))
    );
}

/// Asserts that the dead timeout is more than the longest a hand-over to the next image leaves the
/// mount unanswered by what the file sets, `fs.nfs.drain_wait` and `fs.fetch_timeout` together: the
/// defaults (10 s and 60 s, and 90 s) load; a file that leaves the dead timeout out gets the two
/// together, rounded up to seconds, and 20 s, so a long drain raises it and still loads; a dead
/// timeout given one millisecond above the sum loads, one equal to it is refused at load with the
/// keys and the sum, whole, and so is one above a long fetch timeout but not above the sum.
/// Catches a file whose update could leave the mount unanswered for longer than the kernel waits,
/// which ends the mount and fails every job that reads it.
#[test]
fn the_dead_timeout_is_more_than_a_hand_over_leaves_the_mount_unanswered() {
    let nfs = |fetch: &str, nfs: &str| {
        let text = format!("{NEEDED}fetch_timeout = \"{fetch}\"\n\n[nfs]\n{nfs}");
        from_params(&text, &builders).map(|settings| settings.nfs)
    };
    let defaults = from_params(NEEDED, &builders).unwrap().nfs;
    assert_eq!(
        (defaults.drain_wait, defaults.dead_timeout),
        (Duration::from_secs(10), Duration::from_secs(90))
    );
    assert_eq!(
        nfs("60s", "drain_wait = \"30s\"").unwrap().dead_timeout,
        Duration::from_secs(110)
    );
    assert_eq!(
        nfs("60s", "drain_wait = \"2500ms\"").unwrap().dead_timeout,
        Duration::from_secs(83)
    );
    let above = nfs("60s", "drain_wait = \"10s\"\ndead_timeout = \"70001ms\"").unwrap();
    assert_eq!(above.dead_timeout, Duration::from_millis(70_001));
    let refusal = |given: u32| {
        format!(
            "{}: {given}ms is not more than {} and {TEST_PLACE}.fetch_timeout together \
             ({given}ms): a hand-over to the next image may leave the mount unanswered that \
             long, and the kernel would end the mount",
            key("dead_timeout"),
            key("drain_wait")
        )
    };
    assert_eq!(
        nfs("60s", "drain_wait = \"10s\"\ndead_timeout = \"70s\"")
            .unwrap_err()
            .to_string(),
        refusal(70_000)
    );
    assert_eq!(
        nfs("60s", "drain_wait = \"30s\"\ndead_timeout = \"90s\"")
            .unwrap_err()
            .to_string(),
        refusal(90_000)
    );
    assert!(
        nfs("100s", "dead_timeout = \"105s\"")
            .unwrap_err()
            .to_string()
            .starts_with(&format!(
                "{}: 105000ms is not more than {}",
                key("dead_timeout"),
                key("drain_wait")
            )),
    );
}

/// Asserts the limit of each command of the mount and the unmount: 20 s by default, a value in
/// range taken, and one below 1 s or above 25 s (four steps of 25 s, and the wait to collect a
/// killed command, are what the package's `ExitTimeOut` covers) refused by name.
#[test]
fn the_unmount_wait_is_taken_in_its_range() {
    assert_eq!(NfsSettings::default().unmount_wait, Duration::from_secs(20));
    let nfs = from_params(&with("unmount_wait = \"5s\""), &builders)
        .unwrap()
        .nfs;
    assert_eq!(nfs.unmount_wait, Duration::from_secs(5));
    for line in ["unmount_wait = \"500ms\"", "unmount_wait = \"26s\""] {
        let why = refused(line);
        assert!(
            why.starts_with(&format!("{}: ", key("unmount_wait"))),
            "{line}: {why}"
        );
    }
}
