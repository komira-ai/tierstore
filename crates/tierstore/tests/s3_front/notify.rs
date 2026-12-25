//! The start's word to the service manager: a node of every kind, started with `NOTIFY_SOCKET`
//! naming a datagram socket of the test, as systemd starts the `Type=notify` unit
//! `packaging/tierstore@.service`, sends `READY=1` there once, when its fronts serve, and nothing
//! else; the unit's start is done then, and a unit ordered after it starts. That the mount of an
//! `fs` interface is served by then, under systemd itself, is `tests/unit_order_integration.rs`.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::os::unix::net::UnixDatagram;
use std::process::{Command, Stdio};
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process};
use tierstore_testkit::reaped::{first_line, spawn};

use crate::files::{Files, activate_dir, socket_dir};

const BIN: &str = env!("CARGO_BIN_EXE_tierstore");

/// The longest a wait for the binary's start line or its message lasts: it only ends a wait on a
/// process that hangs, and the test then fails; nothing asserts how long a start takes.
const SAFETY: Duration = Duration::from_secs(120);

/// Starts the binary with `flags` and `NOTIFY_SOCKET` naming a socket of the test, and asserts that
/// the one message it sends there is `READY=1`, sent once its S3 front is bound (it is bound when the
/// message is read, at the address of the start line printed before it), and that after SIGTERM it
/// has exited 0 with nothing more sent.
fn says_ready_once_its_fronts_serve(name: &str, flags: &[String]) {
    let (_dir, path) = socket_dir(name, "notify.sock");
    let manager = UnixDatagram::bind(&path).unwrap();
    manager.set_read_timeout(Some(SAFETY)).unwrap();
    let mut command = Command::new(BIN);
    command
        .args(flags)
        .env("NOTIFY_SOCKET", &path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = spawn(&mut command, 3).unwrap();
    let mut message = [0u8; 256];
    let got = manager
        .recv(&mut message)
        .unwrap_or_else(|error| panic!("{name}: no message from the start: {error}"));
    assert_eq!(
        String::from_utf8_lossy(&message[..got]),
        "READY=1",
        "{name}"
    );
    let stdout = child.stdout.take().unwrap();
    let (line, _reader) = first_line(stdout, SAFETY).unwrap();
    let addr = line
        .split_whitespace()
        .find_map(|word| word.strip_prefix("listen="))
        .unwrap_or_else(|| panic!("{name}: no address in {line:?}"));
    TcpStream::connect(addr.split(',').next().unwrap())
        .unwrap_or_else(|error| panic!("{name}: nothing serves {addr} at READY=1: {error}"));
    let pid = Pid::from_raw(i32::try_from(child.id()).unwrap()).unwrap();
    kill_process(pid, Signal::TERM).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0), "{name}");
    manager.set_nonblocking(true).unwrap();
    let after = manager
        .recv(&mut message)
        .map(|got| message[..got].to_vec());
    assert_eq!(
        after.map_err(|error| error.kind()),
        Err(ErrorKind::WouldBlock),
        "{name}: a second message"
    );
}

/// The flags of a start over `config`, with a short drain.
fn over(config: &str) -> Vec<String> {
    ["--config", config, "--drain-lb-wait", "50ms"]
        .map(str::to_owned)
        .to_vec()
}

/// Asserts that a storage node (a hot and a cold tier, no cache) tells the service manager
/// `READY=1` once, when its front serves. Catches a storage node under the `Type=notify` template
/// whose start never ends, and a unit ordered after it that never starts.
#[test]
fn a_storage_node_says_ready_once_its_front_serves() {
    let files = Files::new("bin-notify-storage");
    says_ready_once_its_fronts_serve("storage", &files.flags(&["--drain-lb-wait", "50ms"]));
}

/// Asserts the same of a node over the cold tier alone.
#[test]
fn a_node_over_the_cold_tier_says_ready_once_its_front_serves() {
    let files = Files::new("bin-notify-cold");
    let config = crate::cold_node::node_file(&files, "cold.toml", "");
    says_ready_once_its_fronts_serve("cold", &over(&config));
}

/// Asserts the same of a storage node with a cache in front of its own proxy (`mode =
/// storage-cache`), whose start serves the cache node's fronts with no service of a mount.
#[tokio::test]
async fn a_storage_node_with_a_cache_says_ready_once_its_front_serves() {
    let files = Files::new("bin-notify-combined");
    let config = crate::combined_node::node_file(&files);
    activate_dir(&files.key.parent().unwrap().join("hot")).await;
    says_ready_once_its_fronts_serve("combined", &over(&config));
}

/// Asserts the same of a cache node with no `fs` interface, whose start tells it through the
/// service of its mounts, which serves none.
#[test]
fn a_cache_node_says_ready_once_its_front_serves() {
    let files = Files::new("bin-notify-cache");
    let root = files.key.parent().unwrap().to_path_buf();
    let text = format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "bin-notify-cache"
bucket          = "tier-bucket"
access_key_file = "{key}"

[local_cache]
path   = "{cache}"
budget = "1MiB"
free_floor = 0

[cold_store]
kind = "memory"

[[policy]]
prefix = "cas/"
cache  = true
"#,
        key = files.key.display(),
        cache = root.join("cache").display(),
    );
    let config = files.secret("cache.toml", &text).display().to_string();
    says_ready_once_its_fronts_serve("cache", &over(&config));
}
