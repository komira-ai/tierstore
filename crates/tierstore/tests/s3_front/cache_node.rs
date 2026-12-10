//! The `tierstore` binary started from the file of a cache node: a read cache over an S3
//! upstream that wants its own key, in a process.

use std::io::{BufRead as _, BufReader};
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::{ChildStdout, Command, ExitStatus, Stdio};
use std::time::Duration;

use bytes::Bytes;
use objstore_s3::s3::fake::FakeS3;
use objstore_s3::s3::{Addressing, Credentials, S3Config, S3Store};
use objstore_s3::{ByteRange, Capabilities, ObjectKey, ObjectStore};
use reqwest::Client;
use rustix::process::{Pid, Signal, kill_process};
use tierstore_testkit::reaped::{Reaped, spawn};

use crate::binary::{run, start};
use crate::files::{BIN_KEY_ID, BIN_SECRET, Files, oci_interface};

/// The file of a cache node whose upstream is `endpoint`, read with the key file `upstream_key`,
/// with its cache in `cache_dir`.
fn node_file(files: &Files, endpoint: &str, upstream_key: &Path, cache_dir: &Path) -> String {
    let text = format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "bin-cache"
bucket          = "tier-bucket"
access_key_file = "{key}"

[local_cache]
path   = "{cache}"
budget = "1MiB"
free_floor = 0

[cold_store]
kind             = "s3"
bucket           = "tierstore-fake"
endpoint         = "{endpoint}"
credentials_file = "{upstream_key}"

[[policy]]
prefix = "cas/"
cache  = true
"#,
        key = files.key.display(),
        cache = cache_dir.display(),
        upstream_key = upstream_key.display(),
    );
    files.secret("node.toml", &text).display().to_string()
}

fn args(config: &str) -> Vec<String> {
    ["--config", config, "--drain-lb-wait", "50ms"]
        .map(str::to_owned)
        .to_vec()
}

/// Waits until the node at `addr` says on `/metricz` that it has kept `fills` objects: the copy of
/// a read is kept after its last byte, off the reader's way. The event is the page's answer;
/// nothing here bounds the wait (a node that never keeps it is ended by nextest's slow-timeout,
/// `.config/nextest.toml`, and fails).
async fn kept(addr: impl std::fmt::Display, fills: u64) {
    let line = format!("tierstore_cache_fills_total {fills}\n");
    let client = tierstore_testkit::http::client();
    loop {
        let page = client.get(format!("http://{addr}/metricz")).send().await;
        let text = page.unwrap().text().await.unwrap();
        if text.contains(&line) {
            return;
        }
        tokio::task::yield_now().await;
    }
}

/// Asserts that a cache node serves an object it reads from the upstream with the upstream's
/// key (the upstream refuses any other), reads it once from the upstream however often it is
/// asked, answers a range of it from the disk, refuses a write with the upstream untouched,
/// shows the counters on `/metricz` without a signature, keeps the object in its directory, and
/// exits with status 0 on SIGTERM.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cache_node_reads_through_an_upstream_and_refuses_writes() {
    let fake = FakeS3::start().await;
    let upstream = fake.store(Capabilities {
        conditional_put: true,
        object_lock: false,
    });
    let key = ObjectKey::new("cas/obj").unwrap();
    let body = Bytes::from((0..3000u32).map(|n| (n % 251) as u8).collect::<Vec<u8>>());
    upstream.put_new(&key, body.clone(), None).await.unwrap();
    fake.require_credentials("UPKEY", "up-secret");

    let files = Files::new("bin-cache-node");
    let upstream_key = files.secret("upstream.key", "UPKEY\nup-secret\n");
    let cache_dir = files.key.with_file_name("cache");
    let config = node_file(&files, fake.endpoint(), &upstream_key, &cache_dir);
    let mut running = start(&args(&config));
    let store = running.store();
    let gets = || {
        let requests = fake.requests();
        requests
            .iter()
            .filter(|r| r.starts_with("GET /tierstore-fake/cas/obj"))
            .count()
    };

    let all = ByteRange::new(0, 3000).unwrap();
    assert_eq!(store.get_range(&key, all).await.unwrap(), body);
    assert_eq!(gets(), 1);
    kept(running.addr(), 1).await;
    assert_eq!(store.get_range(&key, all).await.unwrap(), body);
    let part = ByteRange::new(5, 10).unwrap();
    assert_eq!(
        store.get_range(&key, part).await.unwrap(),
        body.slice(5..15)
    );
    assert_eq!(gets(), 1);

    let other = ObjectKey::new("cas/new").unwrap();
    let put = store.put_new(&other, Bytes::from_static(b"x"), None).await;
    assert!(put.is_err());
    assert!(fake.object_len(&other).is_none());

    let metrics = tierstore_testkit::http::client()
        .get(format!("http://{}/metricz", running.addr()))
        .send()
        .await
        .unwrap();
    assert_eq!(metrics.status(), 200);
    let text = metrics.text().await.unwrap();
    for line in [
        "tierstore_cache_hits_total 2\n",
        "tierstore_cache_misses_total 1\n",
        "tierstore_cache_fills_total 1\n",
        "tierstore_cache_bytes 3000\n",
    ] {
        assert!(text.contains(line), "{line} in {text}");
    }
    running.signal(Signal::TERM);
    assert_eq!(running.exit_code().await, Some(0));
    assert!(cache_dir.join("obj").is_dir());
}

/// Asserts the exit status of a cache node that cannot start: 1 for a cache directory that is a
/// file and for a bucket that is the name of a probe path, with the keys of the file in the
/// message and not flags, and 2 for a file with a hot store and a cache that is not to take
/// writes (a node that owns the data takes them).
#[test]
fn a_cache_node_that_cannot_start_says_why_and_exits_with_the_status_of_the_reason() {
    let files = Files::new("bin-cache-refused");
    let upstream_key = files.secret("upstream.key", "UPKEY\nup-secret\n");
    let in_the_way = files.secret("in-the-way", "a file");
    let good = node_file(&files, "http://127.0.0.1:1", &upstream_key, &in_the_way);
    let (code, out, err) = run(&args(&good));
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("opening the local cache"), "{err}");

    let cache_dir = files.key.with_file_name("cache");
    let text = node_file(&files, "http://127.0.0.1:1", &upstream_key, &cache_dir);
    let named = std::fs::read_to_string(&text)
        .unwrap()
        .replace("tier-bucket", "metricz");
    let renamed = files.secret("metricz.toml", &named).display().to_string();
    let (code, _, err) = run(&args(&renamed));
    assert_eq!(code, 1);
    assert!(
        err.contains("server.bucket") && err.contains("probe path"),
        "{err}"
    );
    assert!(!err.contains("--bucket"), "{err}");

    let mixed = std::fs::read_to_string(&text).unwrap();
    let mixed = mixed.replacen(
        "[local_cache]",
        "[hot_store]\nkind = \"memory\"\nbudget = 1\n\n[local_cache]\nwrite_through = false",
        1,
    );
    let mixed = files.secret("mixed.toml", &mixed).display().to_string();
    let (code, _, err) = run(&args(&mixed));
    assert_eq!(code, 2);
    assert!(err.contains("local_cache.write_through"), "{err}");
}

/// The file of a cache node with `extra` lines in `[local_cache]`, over an upstream at `endpoint`
/// that the check must not call, with the cache in `cache_dir`.
fn check_file(files: &Files, extra: &str, endpoint: &str, cache_dir: &Path) -> String {
    let upstream_key = files.secret("upstream.key", "UPKEY\nup-secret\n");
    let text = format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "bin-cache"
bucket          = "tier-bucket"
access_key_file = "{key}"

[local_cache]
path   = "{cache}"
budget = "1MiB"
free_floor = 0
{extra}

[cold_store]
kind             = "s3"
bucket           = "tierstore-fake"
endpoint         = "{endpoint}"
credentials_file = "{upstream_key}"

[[policy]]
prefix = "cas/"
cache  = true
"#,
        key = files.key.display(),
        cache = cache_dir.display(),
        upstream_key = upstream_key.display(),
    );
    files.secret("check.toml", &text).display().to_string()
}

/// What a start that was refused said about why: its stderr less the lines a start logs before
/// any role starts (the budget of each resource and each carve-out, `server/limits.rs`), which a
/// start whose file loads prints before a role refuses it, and `--check-config` does not.
fn refusal_of(started: &str) -> String {
    let budget = |line: &str| {
        line.starts_with("tierstore: the budget of a resource ")
            || line.starts_with("tierstore: a carve-out of a budget ")
    };
    started
        .lines()
        .filter(|line| !budget(line))
        .map(|line| format!("{line}\n"))
        .collect()
}

fn checking(config: &str) -> Vec<String> {
    ["--config", config, "--check-config"]
        .map(str::to_owned)
        .to_vec()
}

/// Asserts that `--check-config` of a good cache-node file with `write_through` prints nothing
/// and exits 0, and that it does not make the cache directory: it reads the file and the key files
/// and does no more.
#[test]
fn check_config_accepts_a_good_write_through_file_and_prints_nothing() {
    let files = Files::new("bin-check-good");
    let cache_dir = files.key.with_file_name("cache");
    let config = check_file(
        &files,
        "write_through = true",
        "http://192.0.2.1:9300",
        &cache_dir,
    );
    assert_eq!(run(&checking(&config)), (0, String::new(), String::new()));
    assert!(!cache_dir.exists());
}

/// Asserts that `--check-config` makes no call to the network: the upstream of the file is an
/// address nothing listens on (a port held by `tierstore_testkit::port::dead_addr`), and the
/// check still exits 0 with no output. (A start does not call the upstream either: see
/// `a_start_makes_no_call_of_the_upstream_and_leaves_it_no_key` in the crate.)
#[test]
fn check_config_does_not_call_the_upstream() {
    let files = Files::new("bin-check-offline");
    let endpoint = format!("http://{}", tierstore_testkit::port::dead_addr());
    let cache_dir = files.key.with_file_name("cache");
    let config = check_file(&files, "write_through = true", &endpoint, &cache_dir);
    assert_eq!(run(&checking(&config)), (0, String::new(), String::new()));
}

/// Asserts that a file a start refuses is refused by `--check-config` with the same message and
/// status 2: a key the file must not have, and a key file that is not there.
#[test]
fn check_config_refuses_what_a_start_refuses_with_the_same_message() {
    let files = Files::new("bin-check-bad");
    let cache_dir = files.key.with_file_name("cache");
    let endpoint = "http://192.0.2.1:9300";
    let unknown = check_file(&files, "no_such_key = 1", endpoint, &cache_dir);
    let (code, _, said) = run(&checking(&unknown));
    assert_eq!(code, 2);
    assert!(said.contains("no_such_key"), "{said}");
    let (code, _, started) = run(&["--config".to_owned(), unknown]);
    assert_eq!(code, 2);
    assert_eq!(said, started);

    let good = check_file(&files, "", endpoint, &cache_dir);
    let gone = std::fs::read_to_string(&good).unwrap();
    let gone = gone.replace(&files.key.display().to_string(), "/no/such/access.key");
    let gone = files.secret("gone.toml", &gone).display().to_string();
    let (code, out, said) = run(&checking(&gone));
    assert_eq!((code, out.as_str()), (2, ""));
    assert!(said.contains("/no/such/access.key"), "{said}");
}

/// Asserts that `--check-config` without `--config` is refused with status 2 and a message that
/// names the flag it needs, whatever other flags of the run are given.
#[test]
fn check_config_without_a_file_is_refused_naming_the_flag_it_needs() {
    let want = "tierstore: --check-config checks the file that --config names; give --config\n";
    let (code, out, said) = run(&["--check-config".to_owned()]);
    assert_eq!((code, out.as_str(), said.as_str()), (2, "", want));
    let flags = ["--check-config", "--drain-lb-wait", "1s"].map(str::to_owned);
    let (code, out, said) = run(&flags);
    assert_eq!((code, out.as_str(), said.as_str()), (2, "", want));
}

/// The file of a storage node with an `oci` interface at `listen`, with `params` after the address.
fn oci_file(files: &Files, listen: &str, params: &str) -> String {
    let oci = oci_interface(&[listen], params);
    let text = format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}
{oci}
[server]
proxy_id        = "bin-oci"
bucket          = "tier-bucket"
access_key_file = "{key}"

[hot_store]
kind   = "memory"
budget = 1048576

[cold_store]
kind = "memory"
"#,
        key = files.key.display(),
    );
    files.secret("oci.toml", &text).display().to_string()
}

/// Asserts that `--check-config` of a storage-node file with a valid `oci` interface passes with
/// no output and status 0, on a loopback address and on an address that is not loopback (where a
/// start warns that it serves plain HTTP, and the check does not), and that it binds nothing: the
/// OCI address is held by a listener of the test, which a check that bound it would have found in
/// use.
#[test]
fn check_config_accepts_a_storage_node_with_oci_without_a_warning_or_a_bind() {
    let files = Files::new("bin-check-oci-good");
    let held = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = held.local_addr().unwrap().port();
    for listen in [format!("127.0.0.1:{port}"), format!("0.0.0.0:{port}")] {
        let config = oci_file(&files, &listen, "");
        assert_eq!(
            run(&checking(&config)),
            (0, String::new(), String::new()),
            "{listen}"
        );
    }
    drop(held);
}

/// Asserts that `--check-config` refuses an `oci` interface a start refuses, with the start's
/// message and status 2: a certificate file that is not there, and a prefix that overlaps
/// `_journal/`; and a certificate without its key. The start says the same after the lines of its
/// budgets, which it logs before it reads the interface ([`refusal_of`]).
#[test]
fn check_config_refuses_a_bad_oci_interface_with_the_message_of_a_start() {
    let files = Files::new("bin-check-oci-bad");
    let key = files.secret("oci.key", "not a key\n").display().to_string();
    let cases = [
        (
            format!(", tls_cert_file = \"/no/such/cert.pem\", tls_key_file = \"{key}\""),
            "/no/such/cert.pem",
        ),
        (", prefix = \"_journal/x/\"".to_owned(), "overlaps"),
        (format!(", tls_cert_file = \"{key}\""), "tls_key_file"),
    ];
    for (params, want) in cases {
        let config = oci_file(&files, "127.0.0.1:0", &params);
        let (code, out, said) = run(&checking(&config));
        assert_eq!((code, out.as_str()), (2, ""), "{params}");
        assert!(said.contains(want), "{want}: {said}");
        let (_, _, started) = run(&["--config".to_owned(), config]);
        assert_eq!(said, refusal_of(&started), "{params}");
    }
}

/// Asserts that `--check-config` of a cache-node file with an `oci` interface passes with no
/// output and status 0 on an address that is not loopback (no warning, no bind), and refuses a bad
/// certificate and a certificate without its key with the start's message and status 2 (after the
/// lines of the start's budgets, [`refusal_of`]).
#[test]
fn check_config_checks_the_oci_interface_of_a_cache_node() {
    let files = Files::new("bin-check-oci-cache");
    let cache_dir = files.key.with_file_name("cache");
    let base = check_file(&files, "", "http://192.0.2.1:9300", &cache_dir);
    let base = std::fs::read_to_string(&base).unwrap();
    let with = |name: &str, listen: &str, params: &str| {
        let text = format!(
            "{base}{}",
            oci_interface(&[listen], &format!(", prefix = \"cas/\"{params}"))
        );
        files.secret(name, &text).display().to_string()
    };
    let held = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let port = held.local_addr().unwrap().port();
    let good = with("oci-good.toml", &format!("0.0.0.0:{port}"), "");
    assert_eq!(run(&checking(&good)), (0, String::new(), String::new()));
    drop(held);

    let key = files.secret("oci.key", "not a key\n").display().to_string();
    let cases = [
        (
            format!(", tls_cert_file = \"/no/such/cert.pem\", tls_key_file = \"{key}\""),
            "/no/such/cert.pem",
            1,
        ),
        (format!(", tls_cert_file = \"{key}\""), "tls_key_file", 2),
    ];
    // The check exits 2 for every refusal; a start exits 1 for a file it cannot read, as the
    // storage node's does, and 2 for a file that does not load.
    for (n, (params, want, started_status)) in cases.into_iter().enumerate() {
        let config = with(&format!("oci-bad-{n}.toml"), "127.0.0.1:0", &params);
        let (code, out, said) = run(&checking(&config));
        assert_eq!((code, out.as_str()), (2, ""), "{params}");
        assert!(said.contains(want), "{want}: {said}");
        let (code, _, started) = run(&["--config".to_owned(), config]);
        assert_eq!(code, started_status, "{params}");
        assert_eq!(said, refusal_of(&started), "{params}");
        // A file that loads is refused by its role, after the start has logged its budgets.
        let logged =
            started.contains("tierstore: the budget of a resource resource=\"descriptors\"");
        assert_eq!(logged, started_status == 1, "{started}");
    }
}

/// A cache node started by [`started`]: waited on only by events, its start line and its exit,
/// with no deadline of the test's own. A node that never prints or never exits is ended by
/// nextest's slow-timeout (`.config/nextest.toml`), and the guard stops the process.
struct Started {
    child: Reaped,
    addr: String,
    /// Keeps the pipe of the node's stdout open.
    _stdout: BufReader<ChildStdout>,
}

/// Starts the binary with `config` and reads its start line: the read returns when the node
/// prints it (or exits).
fn started(config: &str) -> Started {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tierstore"));
    command
        .args(args(config))
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = spawn(&mut command, 3).unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let listen = line
        .split_whitespace()
        .find_map(|word| word.strip_prefix("listen="));
    let addr = listen.expect("a start line with listen=").to_owned();
    Started {
        child,
        addr,
        _stdout: stdout,
    }
}

impl Started {
    fn signal(&self, signal: Signal) {
        let pid = Pid::from_raw(i32::try_from(self.child.id()).unwrap()).unwrap();
        kill_process(pid, signal).unwrap();
    }

    /// How the process ended, once it has: a thread of the blocking pool waits for it.
    async fn exit(mut self) -> ExitStatus {
        let waiting = tokio::task::spawn_blocking(move || self.child.wait());
        waiting.await.unwrap().unwrap()
    }

    /// The S3 client with the key of the key file.
    fn store(&self) -> S3Store {
        let config = S3Config {
            endpoint: format!("http://{}", self.addr),
            region: "us-east-1".to_owned(),
            bucket: "tier-bucket".to_owned(),
            addressing: Addressing::Auto,
            ca_pem: None,
            credentials: Credentials::new(BIN_KEY_ID, BIN_SECRET),
            capabilities: Capabilities {
                conditional_put: true,
                object_lock: false,
            },
            connect_timeout: Duration::from_secs(5),
            request_timeout: Duration::from_secs(30),
            min_body_rate: None,
        };
        S3Store::new(config).unwrap()
    }
}

/// What `/readyz` of the binary at `addr` says.
async fn readyz(client: &Client, addr: &str) -> String {
    let answer = client.get(format!("http://{addr}/readyz")).send().await;
    answer.unwrap().text().await.unwrap()
}

/// Asserts that of two cache nodes started on one cache directory the second is read-only while
/// the first runs, and that once the first is killed (SIGKILL: no drain, and no code of its own
/// runs on the way out) the second takes the lock by itself: it empties `.stage/` and discards a
/// sidecar the first left without its data file (the middle of a publish), counted as discarded,
/// then says `ready read-write`, and fills its next miss, counted, and serves it again as a hit.
/// The second is asked again as soon as it has answered, and nothing is asserted about how long
/// it takes. It would catch a lock that only an orderly exit lets go (a lock file that the process
/// removes, or a process id written in it), which leaves the second read-only for good after the
/// first crashed, and a take that keeps what the first left half done.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_cache_node_takes_the_lock_when_the_first_is_killed() {
    let fake = FakeS3::start().await;
    let upstream = fake.store(Capabilities {
        conditional_put: true,
        object_lock: false,
    });
    let key = ObjectKey::new("cas/after").unwrap();
    let body = Bytes::from((0..3000u32).map(|n| (n % 251) as u8).collect::<Vec<u8>>());
    upstream.put_new(&key, body.clone(), None).await.unwrap();
    fake.require_credentials("UPKEY", "up-secret");

    let files = Files::new("bin-cache-killed");
    let upstream_key = files.secret("upstream.key", "UPKEY\nup-secret\n");
    let cache_dir = files.key.with_file_name("cache");
    let config = node_file(&files, fake.endpoint(), &upstream_key, &cache_dir);
    let first = started(&config);
    let second = started(&config);
    let client = tierstore_testkit::http::client();
    assert_eq!(readyz(&client, &first.addr).await, "ready read-write");
    assert_eq!(readyz(&client, &second.addr).await, "ready read-only");
    // What the first leaves when it dies in the middle of its work: a sidecar whose data file is
    // not linked yet, and a fill in `.stage/`.
    let hex = format!("aabb{}", "0".repeat(60));
    let sidecar = cache_dir.join("obj/aa/bb").join(format!("{hex}.meta"));
    std::fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
    std::fs::write(&sidecar, b"{}").unwrap();
    let staged = cache_dir.join(".stage/0000000000000009");
    std::fs::write(&staged, b"half a fill").unwrap();

    first.signal(Signal::KILL);
    assert_eq!(first.exit().await.signal(), Some(9));
    // The event is the answer `ready read-write`; nothing here bounds the wait. A second that
    // never takes the lock is ended by nextest's slow-timeout (`.config/nextest.toml`), and fails.
    while readyz(&client, &second.addr).await != "ready read-write" {}
    assert!(!sidecar.exists());
    assert!(!staged.exists());

    let store = second.store();
    let all = ByteRange::new(0, 3000).unwrap();
    assert_eq!(store.get_range(&key, all).await.unwrap(), body);
    kept(&second.addr, 1).await;
    assert_eq!(store.get_range(&key, all).await.unwrap(), body);
    let metrics = client
        .get(format!("http://{}/metricz", second.addr))
        .send()
        .await
        .unwrap();
    let text = metrics.text().await.unwrap();
    for line in [
        "tierstore_cache_mode{mode=\"read_write\"} 1\n",
        "tierstore_cache_discarded_at_start_total 2\n",
        "tierstore_cache_misses_total 1\n",
        "tierstore_cache_fills_total 1\n",
        "tierstore_cache_hits_total 1\n",
    ] {
        assert!(text.contains(line), "{line} in {text}");
    }
    assert!(cache_dir.join("obj").is_dir());
    second.signal(Signal::TERM);
    assert_eq!(second.exit().await.code(), Some(0));
}
