//! The exit statuses of a failed start and the probe id of a start.

use super::*;
use crate::server::cli::checked;
use crate::server::config::{Settings, keys_for_flags};

/// Asserts that the id of a start's cache-directory probe has the proxy id, the time and the process, with
/// every character a key cannot carry in the proxy id replaced by an underscore.
#[test]
fn the_probe_run_id_is_made_of_the_proxy_the_time_and_the_process() {
    assert_eq!(probe_run_id("p1", 1234, 77), "p1-1234-77");
    assert_eq!(probe_run_id("a/b c.d-e", 5, 6), "a_b_c_d-e-5-6");
    assert_ne!(probe_run_id("p1", 1, 7), probe_run_id("p1", 2, 7));
}

/// Asserts the exit statuses of a failed start: flags that cannot go together are status 2, a
/// cache directory whose file system answered the check of the cache wrongly is status 3, and any
/// other failure is status 1 (a tier that cannot be reached is one: a restart may mend it).
#[test]
fn the_exit_status_of_a_failed_start_is_told_by_what_failed() {
    let invalid: super::super::Error = Box::new(InvalidFlags("x".to_owned()));
    let wrong: super::super::Error = Box::new(LocalTierFailure::Failed {
        path: "/cache".to_owned(),
        check: "create-only",
    });
    let other: super::super::Error = "another reason".into();
    assert_eq!(exit_status(&invalid), 2);
    assert_eq!(exit_status(&wrong), 3);
    assert_eq!(exit_status(&other), 1);
}

/// Asserts that the report of a drain names the requests that the deadline cut, and that a drain
/// that cut none reports nothing.
#[test]
fn a_drain_that_cut_requests_reports_them_and_one_that_cut_none_says_nothing() {
    assert_eq!(cut_note(Drained { abandoned: 0 }), "");
    assert_eq!(
        cut_note(Drained { abandoned: 3 }),
        "tierstore: 3 requests were cut at the drain deadline\n"
    );
}

/// Asserts that a storage node's file whose settings do not fit together, whatever the disk and
/// the stores say, is refused by `--check-config` and by a start alike, with one message naming
/// the file's keys and as flags that cannot go together (exit status 2): crossed water marks, a
/// high water mark above the critical one, a usage staleness not longer than the lease, a zero
/// request timeout, and a departure shorter than six heartbeats. The boundaries are refused too
/// (equal low and high marks, a staleness equal to the lease), and a high mark equal to the
/// critical one is not.
#[test]
fn a_storage_file_out_of_its_relations_is_refused_by_the_check_and_the_start_with_status_2() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-relations");
    let key = key_file(&dir, "key", "AKID\nsecret-0123456789\n", 0o600);
    let text = text_with_key(key.to_str().unwrap());
    // A line of `[server]` goes after the bucket, any other after the budget of `[hot_store]`.
    let with = |line: &str| match line.strip_prefix("server.") {
        Some(server) => {
            let bucket = "bucket          = \"tier-bucket\"";
            text.replacen(bucket, &format!("{bucket}\n{server}"), 1)
        }
        None => text.replacen("budget = 1000", &format!("budget = 1000\n{line}"), 1),
    };
    let cases = [
        (
            "low_water = 90\nhigh_water = 80",
            "hot_store.low_water must be below hot_store.high_water",
        ),
        (
            "low_water = 80\nhigh_water = 80",
            "hot_store.low_water must be below hot_store.high_water",
        ),
        (
            "high_water = 98\ncritical = 97",
            "hot_store.high_water must not be above hot_store.critical",
        ),
        (
            "lease_ttl = \"40s\"\nusage_stale_after = \"40s\"",
            "hot_store.usage_stale_after must be longer than hot_store.lease_ttl",
        ),
        (
            "server.s3_request_timeout = \"0s\"",
            "server.s3_request_timeout must be longer than zero",
        ),
        (
            "heartbeat = \"10s\"\ndeparture = \"59s\"",
            "hot_store.departure (59s) must be at least 6 times hot_store.heartbeat (10s)",
        ),
    ];
    for (hot, want) in cases {
        let cli = Cli::from_config_text(&with(hot)).unwrap();
        let check = checked(&Settings::Storage(Box::new(cli.clone()))).unwrap_err();
        assert!(
            check.downcast_ref::<InvalidFlags>().is_some(),
            "{hot}: {check}"
        );
        assert_eq!(exit_status(&check), 2, "{hot}");
        assert_eq!(keys_for_flags(&check.to_string()), want, "{hot}");
        let start = build(&cli).err().expect("refused");
        assert_eq!(exit_status(&start), 2, "{hot}");
        assert_eq!(start.to_string(), check.to_string(), "{hot}");
    }
    let equal = Cli::from_config_text(&with("high_water = 97\ncritical = 97")).unwrap();
    assert!(checked(&Settings::Storage(Box::new(equal.clone()))).is_ok());
    assert!(build(&equal).is_ok());
}
