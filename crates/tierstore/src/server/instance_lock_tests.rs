//! The instance lock of a `dir` hot tier and what a start holds before it opens anything.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use tierstore_testkit::dir::TestDir;

use super::super::cache_cli_tests::Node as CacheNode;
use super::super::cli::{Error, exit_status};
use super::super::combined_cli_tests::{Node, QUICK};
use super::super::config::{Settings, settings_from_text};
use super::super::handoff::testing::scratch;
use super::{InstanceLockError, LOCK_NAME, before_opening, take};

/// The file of a storage node over `hot` and `cold` (tier specs of the file: the lines of the
/// tables), with `server_extra` in `[server]`.
fn storage_text(node: &Node, server_extra: &str, hot: &str, cold: &str) -> String {
    format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "n1"
bucket          = "tier-bucket"
access_key_file = "{key}"
{server_extra}

[hot_store]
{hot}
budget = "1MiB"

[cold_store]
{cold}
"#,
        key = node.key.display(),
    )
}

/// `kind = "dir"` and the path `path`, as the lines of a tier's table.
fn dir_lines(path: &Path) -> String {
    format!("kind = \"dir\"\npath = \"{}\"", path.display())
}

/// The settings of [`storage_text`], of the storage shape.
fn storage(text: &str) -> Settings {
    let settings = settings_from_text(text, QUICK).unwrap();
    assert!(matches!(settings, Settings::Storage(_)));
    settings
}

/// What the message of a refusal of the hot tier `tier` says.
fn refusal(tier: &Path) -> String {
    format!(
        "the dir hot tier {} is held by another tierstore instance (lock file {}/.instance.lock); \
         two instances must not share a dir hot tier",
        tier.display(),
        tier.display()
    )
}

/// The refusal that `before_opening` made, as the error a start returns.
fn refused(settings: &Settings) -> Error {
    before_opening(settings, false).expect_err("the start is refused")
}

/// Asserts that taking the lock of a `dir` hot tier makes the directory (mode 0700, with the
/// parents it lacks) and the lock file `.instance.lock` in it (mode 0600).
#[test]
fn a_dir_hot_tier_takes_its_lock_in_a_directory_it_makes() {
    let dir = TestDir::under(std::env::temp_dir(), "instance-lock-make");
    let tier = dir.path().join("deep").join("hot");
    let lock = take(&format!("dir:{}", tier.display())).unwrap();
    assert!(lock.is_some());
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&tier), 0o700);
    assert_eq!(mode(&tier.join(LOCK_NAME)), 0o600);
}

/// Asserts that a second holder of the lock of one `dir` hot tier is refused, with the exact
/// message that names the tier and the lock file and says two instances must not share it, and
/// that the first still holds the lock afterwards.
#[test]
fn a_second_holder_of_a_dir_hot_tier_is_refused_with_the_whole_message() {
    let dir = TestDir::under(std::env::temp_dir(), "instance-lock-held");
    let spec = format!("dir:{}", dir.path().display());
    let first = take(&spec).unwrap().expect("the first holder");
    let refused = take(&spec).unwrap_err();
    assert!(matches!(refused, InstanceLockError::Held { .. }));
    assert_eq!(refused.to_string(), refusal(dir.path()));
    assert!(take(&spec).is_err(), "the refusal did not free the lock");
    drop(first);
}

/// Asserts that the lock is free again once its holder is dropped, as it is when the holder's
/// process ends.
#[test]
fn the_lock_of_a_dir_hot_tier_is_free_again_after_its_holder_is_dropped() {
    let dir = TestDir::under(std::env::temp_dir(), "instance-lock-free");
    let spec = format!("dir:{}", dir.path().display());
    drop(take(&spec).unwrap().expect("the first holder"));
    assert!(take(&spec).unwrap().is_some());
}

/// Asserts that a memory tier and an S3 tier take no lock and make no file.
#[test]
fn a_memory_tier_and_an_s3_tier_take_no_lock() {
    assert!(take("memory").unwrap().is_none());
    assert!(take("s3:a-bucket").unwrap().is_none());
}

/// Asserts that a hot tier directory that cannot be made (a file is in the way) is an error that
/// names the tier as `--hot` does and the lock file, and is not a refusal for another instance;
/// and that so is a directory whose lock file is a link.
#[test]
fn a_hot_directory_that_cannot_be_used_is_an_error_naming_the_lock_file() {
    let dir = TestDir::under(std::env::temp_dir(), "instance-lock-error");
    let file = dir.path().join("file");
    std::fs::write(&file, b"").unwrap();
    let inside = file.join("hot");
    let error = take(&format!("dir:{}", inside.display())).unwrap_err();
    assert!(matches!(error, InstanceLockError::Io { .. }));
    let text = error.to_string();
    let named = format!(
        "--hot \"dir:{}\": the lock file {}/.instance.lock: ",
        inside.display(),
        inside.display()
    );
    assert!(text.starts_with(&named), "{text}");

    let tier = dir.path().join("linked");
    std::fs::create_dir(&tier).unwrap();
    std::os::unix::fs::symlink(&file, tier.join(LOCK_NAME)).unwrap();
    let error = take(&format!("dir:{}", tier.display())).unwrap_err();
    assert!(matches!(error, InstanceLockError::Io { .. }), "{error}");
}

/// Asserts that the start of a storage node whose hot tier is a directory another start holds is
/// refused with exit status 4 and the exact message, having made nothing in the tier (it holds the
/// lock file alone, and the dir backend's `.uploads` is not there), and that a start of a node over
/// another directory is not refused.
#[test]
fn a_storage_node_over_a_held_dir_hot_tier_is_refused_with_status_4() {
    let node = Node::new("instance-lock-storage");
    let text = storage_text(&node, "", &dir_lines(&node.hot()), "kind = \"memory\"");
    let first = before_opening(&storage(&text), false).expect("the first start");
    let error = refused(&storage(&text));
    assert_eq!(error.to_string(), refusal(&node.hot()));
    assert_eq!(exit_status(&error), 4);
    let names: Vec<_> = std::fs::read_dir(node.hot())
        .expect("the hot directory")
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    assert_eq!(names, [std::ffi::OsString::from(".instance.lock")]);

    let other = storage_text(&node, "", &dir_lines(&node.cold()), "kind = \"memory\"");
    assert!(before_opening(&storage(&other), false).is_ok());
    drop(first);
    assert!(before_opening(&storage(&text), false).is_ok());
}

/// Asserts that a node with a local cache holds the lock of its dir hot tier too, so that a
/// second start over it exits with status 4, and that a cold directory shared by two starts is
/// not locked: both start, and no lock file is made in it.
#[test]
fn a_node_with_a_cache_locks_its_hot_directory_and_nothing_locks_a_cold_one() {
    let node = Node::new("instance-lock-combined");
    let combined = settings_from_text(&node.text_with("", "", ""), QUICK).unwrap();
    assert!(matches!(combined, Settings::Combined(_)));
    let first = before_opening(&combined, false).expect("the first start");
    assert_eq!(exit_status(&refused(&combined)), 4);
    drop(first);

    let shared = storage_text(&node, "", "kind = \"memory\"", &dir_lines(&node.cold()));
    let one = before_opening(&storage(&shared), false).unwrap();
    let two = before_opening(&storage(&shared), false).unwrap();
    assert!(!node.cold().join(LOCK_NAME).exists());
    drop((one, two));
}

/// Asserts that a build node and a node over the cold tier alone have no hot tier and take no
/// lock.
#[test]
fn a_build_node_and_a_cold_node_take_no_hot_lock() {
    let build = CacheNode::new("instance-lock-build");
    let cache = settings_from_text(&build.text("", ""), QUICK).unwrap();
    assert!(matches!(cache, Settings::Cache(_)));
    drop(before_opening(&cache, false).unwrap());
    drop(before_opening(&cache, false).unwrap());

    let node = Node::new("instance-lock-cold");
    let text = format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "n1"
bucket          = "tier-bucket"
access_key_file = "{}"

[cold_store]
kind = "memory"
"#,
        node.key.display()
    );
    let cold = settings_from_text(&text, QUICK).unwrap();
    assert!(matches!(cold, Settings::Cold(_)));
    let one = before_opening(&cold, false).unwrap();
    let two = before_opening(&cold, false).unwrap();
    drop((one, two));
}

/// Asserts that a start whose file has a hand-off socket holds its turn (the file
/// `<socket>.start` is locked) until the guards are dropped, a start with the `handed` flag takes
/// no turn, and a start with no hand-off socket makes no such file. A start whose turn is taken
/// and whose dir hot tier is held gives the turn back with the error.
#[test]
fn a_start_holds_its_turn_until_it_ends_and_gives_it_back_when_refused() {
    let node = Node::new("instance-lock-turn");
    let (_scratch, socket) = scratch();
    let extra = format!("handoff_socket = \"{}\"", socket.display());
    let turn_file = socket.with_file_name("control.sock.start");
    let text = storage_text(&node, &extra, "kind = \"memory\"", "kind = \"memory\"");
    let settings = storage(&text);

    let held = |file: &Path| crate::server::lock::try_take(file).unwrap().is_none();
    let guards = before_opening(&settings, false).unwrap();
    assert!(held(&turn_file));
    drop(guards);
    assert!(!held(&turn_file));

    let handed = before_opening(&settings, true).unwrap();
    assert!(!held(&turn_file), "a handed start takes no turn");
    drop(handed);

    let plain = storage(&storage_text(
        &node,
        "",
        "kind = \"memory\"",
        "kind = \"memory\"",
    ));
    drop(before_opening(&plain, false).unwrap());

    let with_dir = storage_text(&node, &extra, &dir_lines(&node.hot()), "kind = \"memory\"");
    let holder = before_opening(&storage(&with_dir), false).unwrap();
    drop(holder);
    let tier = take(&format!("dir:{}", node.hot().display()))
        .unwrap()
        .expect("the tier's lock");
    assert_eq!(exit_status(&refused(&storage(&with_dir))), 4);
    assert!(!held(&turn_file), "the refused start gave its turn back");
    drop(tier);
}
