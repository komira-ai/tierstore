//! The node's id (slice C2 of `docs/design/write-behind-ownership.md`, 4.4 and 13): generated once
//! into the outbox directory, kept across restarts, never read from the configuration, and the
//! name of the node's claims and of its report.

use std::sync::Arc;

use tierstore_limits::Manager;
use tierstore_testkit::dir::TestDir;

use super::{NodeId, NodeIdError};
use crate::server::config::settings_from_text;
use crate::server::config_testing::DEFAULTS;
use crate::server::config_unknown::unknown_key_warnings;
use crate::server::outbox::files::{DirLaneFiles, LaneFiles};
use crate::server::outbox::node::{Outbox, OutboxSettings};
use crate::{Backend, MemoryBackend, TestClock, TokioSleeper};

/// A cache node's file with an outbox in `path`, with a `state_prefix`, and the keys `keys` in
/// the outbox's table.
fn file(path: &std::path::Path, keys: &str) -> String {
    format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "c1"
bucket          = "tier-bucket"
access_key_file = "key"

[local_cache]
path          = "/c"
budget        = 1000
write_through = true

[local_cache.outbox]
path         = {path:?}
budget       = 1000
state_prefix = "state/"
{keys}

[cold_store]
kind = "memory"

[[policy]]
prefix = "cas/"
cache  = true
"#
    )
}

/// The outbox's settings the file `text` makes.
fn outbox_settings(text: &str) -> OutboxSettings {
    let settings = settings_from_text(text, DEFAULTS).unwrap();
    settings.into_cache().unwrap().cache.outbox.unwrap()
}

/// The outbox the settings open over their directory: a start of the node.
fn start(settings: &OutboxSettings) -> Outbox {
    let files: Arc<dyn LaneFiles> = Arc::new(DirLaneFiles::new(settings.path.clone()));
    let upstream: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    Outbox::open(
        files,
        settings,
        upstream,
        Arc::new(TestClock::new()),
        Arc::new(TokioSleeper),
        Manager::unlimited(),
    )
    .unwrap()
}

/// Whether `id` is 32 lowercase hexadecimal digits.
fn is_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Asserts the node's id: the first start of a node whose outbox has a `state_prefix` generates
/// it into `<outbox.path>/node` (32 lowercase hexadecimal digits and a newline), every start after
/// reads the same one, and it is the node of its claims; a file that still gives `outbox.node`
/// loads with one warning naming the key as one this release does not know, to the settings of the
/// file without it, and the id is not the value the file gave. Another directory is another node.
#[test]
fn the_node_id_is_generated_once_kept_across_restarts_and_never_read_from_configuration() {
    let dir = TestDir::under(std::env::temp_dir(), "tsoutbox-node-id");
    let path = dir.path().join("outbox");
    let given = "0123456789abcdef0123456789abcdef";
    let with = file(&path, &format!("node = {given:?}"));
    let table: toml::Table = toml::from_str(&with).unwrap();
    assert_eq!(
        unknown_key_warnings(&table),
        [
            "tierstore: config key local_cache.outbox.node is not known to this release and is ignored"
        ]
    );
    let settings = outbox_settings(&with);
    assert_eq!(settings, outbox_settings(&file(&path, "")));
    assert!(!path.exists(), "nothing made before the start");

    let first = start(&settings).claims().node().to_owned();
    assert!(is_id(&first), "{first}");
    assert_ne!(first, given, "not read from the file");
    let kept = std::fs::read_to_string(path.join("node")).unwrap();
    assert_eq!(kept, format!("{first}\n"));
    assert!(!path.join("node.new").exists());
    for _ in 0..2 {
        assert_eq!(
            start(&settings).claims().node(),
            first,
            "kept across restarts"
        );
    }
    assert_eq!(std::fs::read_to_string(path.join("node")).unwrap(), kept);

    let other = file(&dir.path().join("other"), "");
    let second = start(&outbox_settings(&other)).claims().node().to_owned();
    assert!(is_id(&second));
    assert_ne!(second, first, "another node's directory, another id");
}

/// Asserts that an outbox with no `state_prefix` has no id and makes nothing at its start: it
/// names itself nowhere upstream.
#[test]
fn an_outbox_without_a_state_prefix_has_no_id_and_makes_nothing() {
    let dir = TestDir::under(std::env::temp_dir(), "tsoutbox-node-none");
    let path = dir.path().join("outbox");
    let mut settings = outbox_settings(&file(&path, ""));
    settings.state_prefix = None;
    assert_eq!(start(&settings).claims().node(), "");
    assert!(!path.exists());
}

/// Asserts the reading of the file: the id with or without its newline reads, and anything else
/// (a digit short, a digit more, upper case, a byte that is no digit, nothing) refuses the start
/// naming the file and what it holds, and leaves the file as it is; a file system that fails the
/// read or the write is the start's error.
#[test]
fn a_node_file_that_holds_no_id_refuses_the_start() {
    let dir = TestDir::under(std::env::temp_dir(), "tsoutbox-node-bad");
    let files = DirLaneFiles::new(dir.path().to_path_buf());
    let id = "00112233445566778899aabbccddeeff";
    for kept in [format!("{id}\n"), id.to_owned()] {
        std::fs::write(dir.path().join("node"), &kept).unwrap();
        assert_eq!(NodeId::kept_in(&files).unwrap().as_str(), id);
    }
    for bad in [
        &id[1..],
        &format!("{id}0")[..],
        "00112233445566778899AABBCCDDEEFF",
        "0011223344556677889-aabbccddeeff",
        "",
        "\n",
    ] {
        std::fs::write(dir.path().join("node"), bad).unwrap();
        let refused = NodeId::kept_in(&files).unwrap_err();
        assert!(matches!(refused, NodeIdError::Unreadable(_)), "{bad:?}");
        assert_eq!(
            refused.to_string(),
            format!(
                "the node's id, the file node in the outbox directory, does not read: it holds {bad:?}, not 32 lowercase hexadecimal digits and a newline; the node's claims and report are named by it, so it is not made again"
            )
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("node")).unwrap(),
            bad
        );
    }

    let blocked = dir.path().join("a-file");
    std::fs::write(&blocked, b"").unwrap();
    let under_a_file = DirLaneFiles::new(blocked.join("outbox"));
    let refused = NodeId::kept_in(&under_a_file).unwrap_err();
    assert!(matches!(refused, NodeIdError::Io(_)), "{refused:?}");
    assert!(
        refused
            .to_string()
            .starts_with("the node's id, the file node in the outbox directory: "),
        "{refused}"
    );
    std::fs::create_dir(dir.path().join("as-dir")).unwrap();
    std::fs::create_dir(dir.path().join("as-dir").join("node")).unwrap();
    let unreadable = DirLaneFiles::new(dir.path().join("as-dir"));
    assert!(matches!(
        NodeId::kept_in(&unreadable),
        Err(NodeIdError::Io(_))
    ));
}
