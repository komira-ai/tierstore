//! The node file of the rig, and the files written beside it.

use std::os::unix::fs::PermissionsExt as _;

use tierstore_testkit::dir::TestDir;

use super::*;

fn node(cache: &Path) -> Node {
    Node {
        cache: cache.to_owned(),
        budget_mib: 256,
        upstream: "127.0.0.1:4567".to_owned(),
        max_placements: None,
        write_through: false,
        max_concurrent_fills: None,
        fs: true,
        s3_port: 0,
        handoff: false,
        uid: 1000,
        gid: 1001,
        tuning: Tuning::default(),
        ownership: None,
    }
}

/// Asserts the whole node file of a case: the farm's interfaces at the case's paths, the rig's
/// user and group, the upstream by its address, the budget in MiB, and no `[trees]` table when
/// the case leaves `max_placements` to the node.
#[test]
fn the_node_file_is_the_farms_shape_at_the_cases_paths() {
    let paths = Paths::of(Path::new("/s/t1"));
    let text = node(Path::new("/s/t1/cache")).text(&paths);
    assert_eq!(
        text,
        r#"# The node file of tierstore's black-box test: a cache node of the farm's shape.
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:0"] }

[[interface]]
type   = "mount-provider"
params = { socket = "/s/t1/provider.sock" }

[[interface]]
type = "fs"
[interface.params]
mountpoint   = "/s/t1/fs"
runtime_dir  = "/s/t1/fsrun"
client_group = "1001"
owner        = "1000:1001"

[server]
proxy_id        = "blackbox"
bucket          = "cas"
access_key_file = "/s/t1/access.key"
drain_lb_wait   = "1s"
drain_deadline  = "10s"

[local_cache]
path   = "/s/t1/cache"
budget = "256MiB"

[cold_store]
kind             = "s3"
bucket           = "cas"
endpoint         = "http://127.0.0.1:4567"
credentials_file = "/s/t1/upstream.key"

[[policy]]
prefix = "cas/"
cache  = true
"#
    );
    assert_eq!(paths.mountpoint, Path::new("/s/t1/fs"));
    assert_eq!(paths.logs, Path::new("/s/t1/logs"));
}

/// Asserts that a case that sets `max_placements` gets a `[trees]` table with it, last.
#[test]
fn a_case_that_sets_max_placements_gets_a_trees_table() {
    let paths = Paths::of(Path::new("/s/t2"));
    let mut node = node(Path::new("/s/t2/cache"));
    node.max_placements = Some(64);
    assert!(
        node.text(&paths)
            .ends_with("cache  = true\n\n[trees]\nmax_placements = 64\n")
    );
}

/// Asserts the keys a fuse case's tuning adds: the fs threads and the fill's timeout among the
/// `fs` interface's params, its put directory's table after them, and trees whose Prepare reads
/// no file in the `[trees]` table, after `max_placements` when the case sets that too.
#[test]
fn a_tuned_node_has_its_fs_keys_its_put_table_and_lazy_trees() {
    let paths = Paths::of(Path::new("/s/f"));
    let mut node = node(Path::new("/s/f/cache"));
    node.tuning = Tuning {
        fs_threads: Some(64),
        fetch_timeout: Some(std::time::Duration::from_secs(20)),
        put: true,
        lazy_trees: true,
    };
    let text = node.text(&paths);
    assert!(text.contains(
        r#"owner        = "1000:1001"
threads      = 64
fetch_timeout = "20000ms"
[interface.params.put]
enabled   = true
prefixes  = ["cas/b/"]
stage_dir = "/s/f/put-stage"

[server]"#
    ));
    assert!(text.ends_with("cache  = true\n\n[trees]\nprepare_prefetch = \"none\"\n"));
    node.max_placements = Some(64);
    assert!(
        node.text(&paths).ends_with(
            "cache  = true\n\n[trees]\nmax_placements = 64\nprepare_prefetch = \"none\"\n"
        )
    );
}

/// Asserts that writing a node makes its directory and log directory, writes the node file with
/// its text, and writes both key files readable by their owner alone.
#[test]
fn writing_a_node_writes_its_file_and_owner_only_keys() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-config");
    let paths = Paths::of(&dir.path().join("case"));
    let node = node(&dir.path().join("cache"));
    let file = node.write(&paths).unwrap();
    assert_eq!(file, paths.file);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), node.text(&paths));
    assert!(paths.logs.is_dir());
    for (key, text) in [("access.key", ACCESS_KEY), ("upstream.key", UPSTREAM_KEY)] {
        let path = paths.dir.join(key);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{key}");
    }
    // A second write finds the keys there and says so, naming the file.
    let again = node.write(&paths).unwrap_err();
    assert!(
        again.starts_with(&format!("{}: ", paths.dir.join("access.key").display())),
        "{again}"
    );
}

/// Asserts that a case's directory too deep for the provider's socket is refused before
/// anything is written, naming the socket and the limit; and that a log directory that cannot be
/// made is named.
#[test]
fn a_node_that_cannot_be_written_says_why() {
    let deep = format!("/{}", "d".repeat(100));
    let paths = Paths::of(Path::new(&deep));
    let refused = node(Path::new("/c")).write(&paths).unwrap_err();
    assert_eq!(
        refused,
        format!(
            "the provider's socket {deep}/provider.sock is 115 bytes, over 103: give a shorter scratch directory"
        )
    );
    assert!(!Path::new(&deep).exists());

    let dir = TestDir::under(std::env::temp_dir(), "blackbox-config-file");
    std::fs::write(dir.path().join("case"), b"a file").unwrap();
    let paths = Paths::of(&dir.path().join("case"));
    let refused = node(Path::new("/c")).write(&paths).unwrap_err();
    assert!(
        refused.starts_with(&format!("{}: ", paths.logs.display())),
        "{refused}"
    );
}

/// Asserts that a node file that cannot be written (its path is a directory) is named, after its
/// key files are written.
#[test]
fn a_node_file_that_cannot_be_written_is_named() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-config-dir");
    let paths = Paths::of(&dir.path().join("case"));
    std::fs::create_dir_all(&paths.file).unwrap();
    let refused = node(&dir.path().join("cache")).write(&paths).unwrap_err();
    assert!(
        refused.starts_with(&format!("{}: ", paths.file.display())),
        "{refused}"
    );
    assert!(paths.dir.join("access.key").is_file());
}

/// Asserts that a node without its `fs` interface has the same file but that interface and the
/// mount provider, which a node file may not have without it: the S3 interface, then `[server]`.
#[test]
fn a_node_without_fs_has_no_fs_interface_and_no_provider() {
    let paths = Paths::of(Path::new("/s/t0"));
    let mut node = node(Path::new("/s/t0/cache"));
    let with = node.text(&paths);
    node.fs = false;
    let without = node.text(&paths);
    assert!(without.contains("params = { addresses = [\"127.0.0.1:0\"] }\n\n[server]\n"));
    let mounts = "\n[[interface]]\ntype   = \"mount-provider\"\nparams = { socket = \"/s/t0/provider.sock\" }\n\n[[interface]]\ntype = \"fs\"\n[interface.params]\nmountpoint   = \"/s/t0/fs\"\nruntime_dir  = \"/s/t0/fsrun\"\nclient_group = \"1001\"\nowner        = \"1000:1001\"\n";
    assert_eq!(with.replacen(mounts, "", 1), without);
}

/// Asserts that a bench's node file has `write_through` and `max_concurrent_fills` in
/// `[local_cache]`, between the budget and `[cold_store]`, each only when it is asked for, and that
/// a case's node file has neither.
#[test]
fn a_bench_node_has_its_cache_tuning_in_the_local_cache_table() {
    let paths = Paths::of(Path::new("/s/b"));
    let mut node = node(Path::new("/s/b/cache"));
    let plain = node.text(&paths);
    assert!(!plain.contains("write_through") && !plain.contains("max_concurrent_fills"));
    node.write_through = true;
    node.max_concurrent_fills = Some(16);
    assert!(node.text(&paths).contains(
        "budget = \"256MiB\"\nwrite_through = true\nmax_concurrent_fills = 16\n\n[cold_store]\n"
    ));
    node.write_through = false;
    assert!(
        node.text(&paths)
            .contains("budget = \"256MiB\"\nmax_concurrent_fills = 16\n\n[cold_store]\n")
    );
    node.max_concurrent_fills = None;
    node.write_through = true;
    assert!(
        node.text(&paths)
            .contains("budget = \"256MiB\"\nwrite_through = true\n\n[cold_store]\n")
    );
}

/// Asserts that a node of a switch listens on the port it is given and names the hand-over socket
/// in `[server]`, and that a node of no switch has neither.
#[test]
fn a_node_of_a_switch_has_its_port_and_its_handover_socket() {
    let paths = Paths::of(Path::new("/s/switch"));
    let mut node = node(Path::new("/s/switch/cache"));
    let plain = node.text(&paths);
    assert!(!plain.contains("handoff_socket"));
    node.s3_port = 41234;
    node.handoff = true;
    let text = node.text(&paths);
    assert!(text.contains("params = { addresses = [\"127.0.0.1:41234\"] }\n"));
    assert!(text.contains(
        "drain_deadline  = \"10s\"\nhandoff_socket  = \"/s/switch/handoff.sock\"\n\n[local_cache]\n"
    ));
    assert_eq!(paths.handoff, Path::new("/s/switch/handoff.sock"));
}

/// Asserts that a free port is one the system chose for a loopback listener, never 0 (which a
/// node file would read as "any port", so that two instances could not share it). The port is
/// not bound again here: another test running beside this one may take it once it is freed.
#[test]
fn a_free_port_is_one_the_system_chose() {
    for _ in 0..2 {
        assert_ne!(free_port().unwrap(), 0);
    }
}

/// Whether a bind of `port` on `127.0.0.1` without `SO_REUSEADDR` is refused because the port is in
/// use: what another program's bind of the number meets.
fn taken(port: u16) -> bool {
    let family = rustix::net::AddressFamily::INET;
    let socket = rustix::net::socket(family, rustix::net::SocketType::STREAM, None).unwrap();
    let at = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    rustix::net::bind(&socket, &at) == Err(rustix::io::Errno::ADDRINUSE)
}

/// Catches a port picked for a node (a switch's S3 port) and let go before the node binds it:
/// another program's bind of the number in between takes it, and the node's start then fails
/// with "address in use". The picked port is still held from other binds once it is picked.
#[test]
fn a_lent_port_is_held_from_other_binds_and_refuses_connections() {
    let port = free_port().unwrap();
    assert!(taken(port), "another bind took port {port}");
}

/// Asserts the part of a node file of the write-behind cases: the cache writes through, the
/// outbox has its directory, a budget and the `state_prefix`, the peer keys are there for a node
/// that has the peer channel and left out for one that has not, the cold store does the
/// conditional delete, and the policy of `wb/` has `writers = "node"`, one claim segment and
/// `ack = "disk"`; and that a node with none has the file it had.
#[test]
fn a_write_behind_node_has_its_outbox_its_peer_keys_and_its_policy() {
    let paths = Paths::of(Path::new("/s/wb"));
    let mut node = node(Path::new("/s/wb/cache"));
    let plain = node.text(&paths);
    node.fs = false;
    node.ownership = Some(Ownership { peers: true });
    let text = node.text(&paths);
    assert!(text.contains(
        r#"[local_cache]
path   = "/s/wb/cache"
budget = "256MiB"
write_through = true

[local_cache.outbox]
path         = "/s/wb/outbox"
budget       = "16MiB"
state_prefix = "state/"
peer_listen  = "127.0.0.1:0"
peer_key_file = "/s/wb/peer.key"

[cold_store]
kind             = "s3"
bucket           = "cas"
endpoint         = "http://127.0.0.1:4567"
credentials_file = "/s/wb/upstream.key"
conditional_delete = true

[[policy]]
prefix = "cas/"
cache  = true

[[policy]]
prefix         = "wb/"
writers        = "node"
claim_segments = 1
ack            = "disk"
"#
    ));
    assert!(text.ends_with("ack            = \"disk\"\n"));
    node.ownership = Some(Ownership { peers: false });
    let alone = node.text(&paths);
    assert!(alone.contains("state_prefix = \"state/\"\n\n[cold_store]\n"));
    assert!(!alone.contains("peer_"));
    node.ownership = None;
    node.fs = true;
    assert_eq!(node.text(&paths), plain);
    assert!(!plain.contains("outbox") && !plain.contains("conditional_delete"));
}

/// Asserts that a node with the peer channel gets the peer key file, owner-only, with the id and
/// the secret of [`PEER_KEY`], and that one without gets none; and that the upstream's id and
/// secret are those of its key file.
#[test]
fn the_peer_key_file_is_written_for_a_node_that_has_the_peer_channel() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-peer-key");
    let mut node = node(&dir.path().join("cache"));
    node.fs = false;
    node.ownership = Some(Ownership { peers: true });
    let paths = Paths::of(&dir.path().join("peers"));
    node.write(&paths).unwrap();
    assert_eq!(
        std::fs::read_to_string(&paths.peer_key_file).unwrap(),
        "blackbox-peer\nblackbox-peer-secret-of-the-test\n"
    );
    let mode = std::fs::metadata(&paths.peer_key_file)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    node.ownership = Some(Ownership { peers: false });
    let alone = Paths::of(&dir.path().join("alone"));
    node.write(&alone).unwrap();
    assert!(!alone.peer_key_file.exists());
    assert_eq!(UPSTREAM_KEY, format!("{}\n{}\n", UPSTREAM.0, UPSTREAM.1));
    assert_eq!(paths.outbox, dir.path().join("peers/outbox"));
}
