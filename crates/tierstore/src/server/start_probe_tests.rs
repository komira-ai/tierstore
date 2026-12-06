//! The check of the conditional delete at the start: which hot tiers are probed, what the probe
//! sends, and how each answer of the store ends the start.

use std::sync::Arc;

use objstore_s3::s3::fake::FakeS3;

use super::{other_tag, probe_key, require_conditional_delete};
use crate::s3::Capabilities;
use crate::server::cli::{Cli, exit_status};
use crate::server::config::keys_for_flags;
use crate::server::config_testing::MINIMAL;
use crate::{Backend, Error, FaultyBackend, MemoryBackend, Op, S3Backend};

/// How the errors of the start name the hot store of [`s3_cli`].
const STORE: &str = "s3:hotb (http://192.0.2.10:9200)";

/// What the store is sent in a case: the answers it fails with, the exit status, and the message.
type Case = (Vec<(Op, Error)>, u8, String);

/// The tail of the refusal of a store that ignores `If-Match` on a DELETE.
const MUST_BE_FALSE: &str = "so --hot-conditional-delete must be false for it (an eviction or a \
     delete then reads the tag before a plain DELETE)";

/// A node's settings over the hot tier `table` of `[hot_store]` (a body of keys).
fn cli(table: &str) -> Cli {
    let memory = "[hot_store]\nkind   = \"memory\"";
    assert!(MINIMAL.contains(memory));
    let text = MINIMAL.replacen(memory, &format!("[hot_store]\n{table}"), 1);
    Cli::from_config_text(&text).unwrap()
}

/// The settings of a node over an `s3:hotb` hot tier whose conditional delete is `setting`.
fn s3_cli(setting: Option<bool>) -> Cli {
    let line = setting.map_or_else(String::new, |on| format!("conditional_delete = {on}\n"));
    cli(&format!(
        "kind = \"s3\"\nbucket = \"hotb\"\n{line}endpoint = \"http://192.0.2.10:9200\"\n\
         region = \"us-east-1\"\ncredentials_file = \"/etc/tierstore/hot.credentials\""
    ))
}

/// The key of the probe object a start made, from the first call it sent to `hot`.
fn probe_key_of(hot: &FaultyBackend) -> String {
    let log = hot.call_log();
    let (op, key) = log.first().cloned().unwrap();
    assert_eq!(op, Op::Put, "{log:?}");
    key
}

/// The methods of the requests `s3` took for a probe object, in order.
fn probe_methods(s3: &FakeS3) -> Vec<String> {
    let lines = s3.requests();
    let probe = lines
        .iter()
        .filter(|line| line.contains("conditional-delete-p1-"));
    probe
        .map(|line| line.split(' ').next().unwrap_or("").to_owned())
        .collect()
}

/// The error of the start `cli` over `hot`, with its exit status.
async fn failed(cli: &Cli, hot: &FaultyBackend) -> (String, u8) {
    let why = require_conditional_delete(cli, hot).await.unwrap_err();
    (why.to_string(), exit_status(&why))
}

/// Asserts that the key of a probe object is under `_tiering/probe/` and names the start by its
/// run id (the proxy, the time and the process), so that two starts do not share one.
#[test]
fn the_probe_key_is_under_the_probe_prefix_and_names_the_start() {
    assert_eq!(
        probe_key("p1-1234-77"),
        "_tiering/probe/conditional-delete-p1-1234-77"
    );
    assert_ne!(probe_key("p1-1234-77"), probe_key("p2-1234-77"));
}

/// Asserts that the DELETE that is to be refused names a tag that is not the probe object's,
/// whatever tag the store gave it.
#[test]
fn the_probe_names_a_tag_that_is_not_the_objects() {
    let zeros = "0".repeat(32);
    assert_eq!(other_tag("5d41402abc4b2a76b9719d911017c592"), zeros);
    assert_eq!(other_tag(&zeros), "1".repeat(32));
}

/// Asserts that over a store that enforces `If-Match` on a DELETE the start probes once, with the
/// requests of the probe object in order (a PUT, a DELETE that names another tag and is refused, a
/// HEAD that finds the object, a DELETE that names its tag), and that no object is left.
#[tokio::test]
async fn a_store_that_enforces_if_match_is_probed_once_and_keeps_no_object() {
    let s3 = FakeS3::start().await;
    let backend = S3Backend::new(s3.config(Capabilities::default()))
        .unwrap()
        .with_conditional_delete(true);
    let hot = FaultyBackend::new(Arc::new(backend));
    require_conditional_delete(&s3_cli(Some(true)), &hot)
        .await
        .unwrap();
    assert_eq!(probe_methods(&s3), ["PUT", "DELETE", "HEAD", "DELETE"]);
    assert_eq!(s3.keys(), Vec::<String>::new());
    let key = probe_key_of(&hot);
    assert!(
        key.starts_with("_tiering/probe/conditional-delete-p1-"),
        "{key}"
    );
    assert!(key.ends_with(&format!("-{}", std::process::id())), "{key}");
}

/// Asserts that a store that takes a DELETE whose `If-Match` names another tag and ignores it
/// refuses the start as flags that cannot go together (exit status 2), with a message that names
/// the hot store and the setting (as the key of the file when the start is from one), and that the
/// probe object is not left.
#[tokio::test]
async fn a_store_that_ignores_if_match_refuses_the_start_and_keeps_no_object() {
    let s3 = FakeS3::start().await;
    s3.ignore_delete_condition();
    let backend = S3Backend::new(s3.config(Capabilities::default()))
        .unwrap()
        .with_conditional_delete(true);
    let hot = FaultyBackend::new(Arc::new(backend));
    let (message, status) = failed(&s3_cli(Some(true)), &hot).await;
    let key = probe_key_of(&hot);
    let expected = format!(
        "the hot store {STORE} ignores If-Match on a DELETE: it removed the probe object {key:?} \
         on a DELETE whose If-Match named another tag, {MUST_BE_FALSE}"
    );
    assert_eq!(message, expected);
    assert_eq!(status, 2);
    assert_eq!(
        keys_for_flags(&message),
        expected.replace("--hot-conditional-delete", "hot_store.conditional_delete")
    );
    assert_eq!(s3.keys(), Vec::<String>::new());
}

/// Asserts that a hot tier whose conditional delete is unset or `false`, and a `memory` hot tier
/// whatever the setting, is sent nothing.
#[tokio::test]
async fn a_hot_tier_that_does_not_delete_with_if_match_is_sent_nothing() {
    let memory = cli("kind = \"memory\"\nconditional_delete = true");
    for node in [s3_cli(None), s3_cli(Some(false)), memory] {
        let hot = FaultyBackend::new(Arc::new(MemoryBackend::new()));
        require_conditional_delete(&node, &hot).await.unwrap();
        assert!(hot.call_log().is_empty(), "{}", node.hot);
    }
}

/// Asserts that each answer of the store that is not the one of a store that enforces `If-Match`
/// ends the start with an error that names the store, the probe object and the answer, with the
/// exit status of the kind of error (2 for a store that ignores `If-Match`, 1 for an answer of
/// another kind), and that no probe object is left: the put of the probe fails; the DELETE that
/// names another tag fails; it is refused but the object is gone all the same; the HEAD after it
/// fails; the DELETE that names the object's own tag fails.
#[tokio::test]
async fn each_answer_a_store_that_enforces_if_match_would_not_give_ends_the_start() {
    let refused = || Error::PreconditionFailed("probe".to_owned());
    let down = || Error::Unavailable("down".to_owned());
    let cases: Vec<Case> = vec![
        (
            vec![(Op::Put, down())],
            1,
            "the hot store STORE did not take the probe object KEY of the conditional delete: \
             backend unavailable: down"
                .to_owned(),
        ),
        (
            vec![(Op::DeleteIfMatch, down())],
            1,
            "the hot store STORE answered a DELETE of the probe object KEY whose If-Match named \
             another tag with backend unavailable: down, where a store that enforces If-Match on \
             a DELETE answers 412"
                .to_owned(),
        ),
        (
            vec![
                (Op::DeleteIfMatch, refused()),
                (Op::Head, Error::NotFound("probe".to_owned())),
            ],
            2,
            format!(
                "the hot store STORE ignores If-Match on a DELETE: it answered 412 to a DELETE of \
                 the probe object KEY whose If-Match named another tag, and removed the object \
                 all the same, {MUST_BE_FALSE}"
            ),
        ),
        (
            vec![(Op::DeleteIfMatch, refused()), (Op::Head, down())],
            1,
            "the hot store STORE did not answer a HEAD of the probe object KEY after a refused \
             DELETE: backend unavailable: down"
                .to_owned(),
        ),
        (
            vec![(Op::DeleteIfMatch, refused()), (Op::DeleteIfMatch, down())],
            1,
            "the hot store STORE refused a DELETE of the probe object KEY whose If-Match named \
             its own tag (backend unavailable: down), so an eviction or a delete there would \
             never remove an object"
                .to_owned(),
        ),
    ];
    for (faults, status, template) in cases {
        let memory = Arc::new(MemoryBackend::new());
        let hot = FaultyBackend::new(memory.clone());
        for (op, error) in &faults {
            hot.fail_next_with(*op, error.clone());
        }
        let (message, code) = failed(&s3_cli(Some(true)), &hot).await;
        let key = probe_key_of(&hot);
        let expected = template
            .replace("STORE", STORE)
            .replace("KEY", &format!("{key:?}"));
        assert_eq!(message, expected, "{faults:?}");
        assert_eq!(code, status, "{faults:?}");
        assert!(memory.list("").await.unwrap().is_empty(), "{faults:?}");
    }
}

/// Asserts that two starts of different proxies probe different objects, so that two nodes
/// that start together do not delete one another's probe.
#[tokio::test]
async fn two_starts_probe_different_objects() {
    let hot = FaultyBackend::new(Arc::new(MemoryBackend::new()));
    let mut other = s3_cli(Some(true));
    other.proxy_id = "p2".to_owned();
    for node in [s3_cli(Some(true)), other] {
        require_conditional_delete(&node, &hot).await.unwrap();
    }
    let puts: Vec<String> = hot
        .call_log()
        .into_iter()
        .filter(|(op, _)| *op == Op::Put)
        .map(|(_, key)| key)
        .collect();
    assert_eq!(puts.len(), 2);
    assert_ne!(puts[0], puts[1]);
    assert!(puts[0].contains("conditional-delete-p1-"), "{puts:?}");
    assert!(puts[1].contains("conditional-delete-p2-"), "{puts:?}");
}
