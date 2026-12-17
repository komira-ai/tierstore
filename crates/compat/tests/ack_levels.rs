//! The levels of acknowledgement of a write across the releases before this one and this branch:
//! the keys of the file (`local_cache.upstream_level`, `[local_cache.outbox]`, and a policy's
//! `ack`, `writers` and `order`) and the header `x-tierstore-ack` of a request and of its answer.
//! The releases before are the real `tierstore` libraries of their commits: `tierstore_trees_prev`,
//! which warns of a key it does not know and starts, and `tierstore_prev`, which refuses one.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::ffi::OsString;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, StatusCode};
use tierstore_testkit::dir::TestDir;

/// The header that asks for a level and names the level a write reached.
const ACK: &str = "x-tierstore-ack";

/// A cache node's file under `dir`, writing through to an S3 cold store, with `cache_extra` in
/// `[local_cache]`, `tables` after it and `policy_extra` in its one policy, written; its path.
fn cache_node_file(dir: &Path, cache_extra: &str, tables: &str, policy_extra: &str) -> OsString {
    let mut paths = Vec::new();
    for (name, text) in [
        ("access.key", "AKID\n0123456789abcdef\n"),
        ("cold.credentials", "AKID\n0123456789abcdef\n"),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        paths.push(path.display().to_string());
    }
    let text = format!(
        "[server]\nlisten = \"127.0.0.1:0\"\nproxy_id = \"c1\"\nbucket = \"tier-bucket\"\n\
         access_key_file = \"{key}\"\n\n\
         [local_cache]\npath = \"{cache_dir}\"\nbudget = \"8MiB\"\nwrite_through = true\n\
         {cache_extra}\n\n{tables}\n\n\
         [cold_store]\nkind = \"s3\"\nbucket = \"cold\"\nendpoint = \"http://cold.invalid\"\n\
         credentials_file = \"{credentials}\"\n\n\
         [[policy]]\nprefix = \"cas/\"\ncache = true\n{policy_extra}\n",
        key = paths[0],
        credentials = paths[1],
        cache_dir = dir.join("cache").display(),
    );
    let path = dir.join("tierstore.toml");
    std::fs::write(&path, text).unwrap();
    path.into_os_string()
}

/// The status each release exits with when it checks `file` (`--check-config`): this branch's,
/// the release with the tree store's, then the release before that's.
fn all(file: &OsString) -> (String, String, String) {
    let args = || {
        vec![
            OsString::from("tierstore"),
            OsString::from("--config"),
            file.clone(),
            OsString::from("--check-config"),
        ]
    };
    let now = tierstore::server::cli::main(args());
    let trees = tierstore_trees_prev::server::cli::main(args());
    let before = tierstore_prev::server::cli::main(args());
    (
        format!("{now:?}"),
        format!("{trees:?}"),
        format!("{before:?}"),
    )
}

/// Asserts that a cache node's file with every new key this branch takes (`upstream_level`,
/// `[local_cache.outbox]` with its `state_prefix`, `report_interval` and `report_keys`, a policy's
/// `ack`, `order` and `claim_segments`) is read by this branch and by the release
/// with the tree store, which warns of the keys and starts, and refused with status 2 by the
/// release before that, which refuses a key it does not know, so a host that may roll back that
/// far takes the keys out first; that a file with `writers = "node"` and no `claim_segments`, which
/// this branch refuses (a prefix open to write-behind needs both, and the node an outbox with a
/// `state_prefix`), is still read by the release with the tree store; and that the file without
/// the keys is read by all three.
#[test]
fn the_previous_release_starts_over_a_config_with_the_new_keys() {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "compat-ack-keys");
    let ok = format!("{:?}", ExitCode::SUCCESS);
    let refused = format!("{:?}", ExitCode::from(2));
    let outbox = format!(
        "[local_cache.outbox]\npath = \"{}\"\nbudget = \"8MiB\"\n\
         state_prefix = \"spill-state/\"\nreport_interval = \"10s\"\nreport_keys = 100",
        dir.path().join("outbox").display()
    );
    let policy = "ack = \"cold\"\norder = \"cas\"\nclaim_segments = 1";
    let with = cache_node_file(dir.path(), "upstream_level = \"cold\"", &outbox, policy);
    assert_eq!(all(&with), (ok.clone(), ok.clone(), refused.clone()));
    let writers = cache_node_file(dir.path(), "", "", "ack = \"disk\"\nwriters = \"node\"");
    assert_eq!(all(&writers), (refused.clone(), ok.clone(), refused));
    let without = cache_node_file(dir.path(), "", "", "");
    assert_eq!(all(&without), (ok.clone(), ok.clone(), ok));
}

/// The status of the answer of a server of the release `$krate` (a storage front over memory,
/// with no local cache) to a presigned `PUT` of `cas/a` that asks for the level `$level`, and the
/// value of the header of the levels in it (empty if it has none).
macro_rules! put_asking {
    ($krate:ident, $level:expr) => {{
        use $krate::server::{
            AccessKey, Grant, PresignKey, PresignRequest, Server, ServerConfig, presign_put,
        };
        const ID: &str = "AKIDPRESIGN";
        const SECRET: &str = "presign-secret-0123456789";
        const NOW: u64 = 1_800_000_000_000;
        let clock = Arc::new($krate::TestClock::new());
        clock.set(NOW);
        let mut config =
            ServerConfig::new("tier-bucket", "AKIDMAIN", "main-0123456789abcdef", clock);
        let grant = Grant {
            prefix: "cas/".to_owned(),
            max_expires_secs: 3600,
            max_object_bytes: 1 << 20,
        };
        config.presign_keys = vec![PresignKey::new(ID, SECRET, grant).unwrap()];
        let presign = PresignRequest {
            endpoint: "http://tierstore.invalid",
            region: &config.region,
            bucket: "tier-bucket",
            key: "cas/a",
            expires_secs: 600,
            now: NOW,
        };
        let url = presign_put(&AccessKey::new(ID, SECRET), &presign).unwrap();
        let path = url
            .strip_prefix("http://tierstore.invalid")
            .unwrap()
            .to_owned();
        let backend: Arc<dyn $krate::Backend> = Arc::new($krate::MemoryBackend::new());
        let server = Server::new(backend, config);
        let body = Bytes::from_static(b"a body");
        let request = Request::builder()
            .method("PUT")
            .uri(path)
            .header("host", "tierstore.invalid")
            .header("content-length", body.len())
            .header(ACK, $level)
            .body(Full::new(body))
            .unwrap();
        let answer = server.handle(request).await;
        let header = answer
            .headers()
            .get(ACK)
            .map(|value| value.to_str().unwrap().to_owned());
        (answer.status(), header.unwrap_or_default())
    }};
}

/// Asserts that the release before, which does not know the header, answers a write that asks
/// for a level as it answers any write, without the header, whatever the level (so a client that
/// asks for one must read the answer's header to know the level was taken), where this branch
/// names the level the write reached, `hot` on a node without a local cache, and refuses `cold`,
/// which such a node cannot confirm, with 501.
#[tokio::test]
async fn the_previous_release_answers_a_put_with_the_ack_header_as_today() {
    let ok = (StatusCode::OK, String::new());
    assert_eq!(put_asking!(tierstore_prev, "hot"), ok);
    assert_eq!(put_asking!(tierstore_prev, "cold"), ok);
    assert_eq!(put_asking!(tierstore_trees_prev, "hot"), ok);
    assert_eq!(
        put_asking!(tierstore, "hot"),
        (StatusCode::OK, "hot".to_owned())
    );
    let refused = put_asking!(tierstore, "cold");
    assert_eq!(refused, (StatusCode::NOT_IMPLEMENTED, String::new()));
}
