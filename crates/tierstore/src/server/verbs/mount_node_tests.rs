//! The node files and command lines the verbs `tierstore mount` and `tierstore unmount` read, and
//! a run of each verb as the binary runs it.

use super::*;
use crate::server::config::{Host, PerRun, Settings};
use crate::server::config_load::content::content_addressed_of;
use crate::server::treefs::{Database, Found};

/// A cache node's file whose mount provider listens on `socket`, with `trees` in its `[trees]`.
fn node_text(socket: &Path, trees: &str) -> String {
    let provider = format!(
        "[[interface]]\ntype   = \"mount-provider\"\nparams = {{ socket = \"{}\" }}\n",
        socket.display()
    );
    cache_text(&provider, trees)
}

/// A cache node's file with the interface `first` (or none) before its `s3` and `fs` interfaces, and `trees` in its
/// `[trees]`.
fn cache_text(first: &str, trees: &str) -> String {
    format!(
        r#"
{first}

[[interface]]
type   = "s3"
params = {{ port = 9300 }}

[[interface]]
type = "fs"
[interface.params]
client_group = "1"
owner = "1:1"

[server]
proxy_id        = "c1"
bucket          = "tier-bucket"
access_key_file = "key"

[local_cache]
path   = "/var/lib/tierstore-cache"
budget = "40GiB"

[cold_store]
kind = "memory"

[content_addressed]
prefix = ".tierstore/"

[[policy]]
prefix = ".tierstore/"
cache  = true

[trees]
{trees}
"#
    )
}

/// Asserts what the verbs read of a node file: the provider's socket, `trees.ttl_max` and the
/// folder; and that a file with no provider, one whose `[content_addressed]` folder is refused,
/// and one that is not there are refused naming the file, and one that does not load naming the
/// key it refuses.
#[test]
fn the_node_file_gives_the_socket_the_lease_and_the_folder() {
    let dir = TestDir::under(std::env::temp_dir(), "mount-node");
    let socket = dir.path().join("provider.sock");
    let file = dir.path().join("node.toml");
    std::fs::write(&file, node_text(&socket, "ttl_max = \"6h\"")).unwrap();
    let wanted = Node {
        socket: socket.clone(),
        ttl_max: Duration::from_secs(6 * 3600),
        folder: ContentAddressed::new(".tierstore/", ContentHash::Sha256).unwrap(),
    };
    assert_eq!(Node::read(&file), Ok(wanted));

    let storage = r#"
[[interface]]
type   = "s3"
params = { port = 9300 }

[server]
proxy_id        = "tierstore-1"
bucket          = "tierstore"
access_key_file = "key"

[hot_store]
kind   = "memory"
budget = 1000

[cold_store]
kind = "memory"
"#;
    let settings = settings_from_text(storage, DEFAULTS).unwrap();
    let refused = format!(
        "no mount service: {} has no mount-provider interface, which a cache node that serves trees has",
        file.display()
    );
    assert_eq!(Node::of(&file, settings, cas()), Err(refused.clone()));
    let text = cache_text("", "");
    let settings = settings_from_text(&text, DEFAULTS).unwrap();
    assert_eq!(Node::of(&file, settings, cas()), Err(refused));

    let folder = format!(
        "{}\n[content_addressed]\nprefix = \"/\"\n",
        node_text(&socket, "")
    );
    std::fs::write(&file, &folder).unwrap();
    let why = crate::server::config_load::content::content_addressed_of(&folder).unwrap_err();
    assert_eq!(Node::read(&file), Err(format!("{}: {why}", file.display())));

    std::fs::write(&file, "[server]\nbucket = 3\n").unwrap();
    let refused = Node::read(&file).unwrap_err();
    assert!(refused.contains("bucket"), "{refused}");
    let missing = dir.path().join("missing.toml");
    assert!(
        Node::read(&missing)
            .unwrap_err()
            .starts_with(&format!("{}: cannot read: ", missing.display()))
    );
}

/// The words of a command line: the program, then `words`.
fn line(words: &[&str]) -> Vec<OsString> {
    std::iter::once("tierstore")
        .chain(words.iter().copied())
        .map(OsString::from)
        .collect()
}

/// Asserts the command lines of both verbs: an id that is not one is exit 2 with `not a tree id`,
/// a missing argument exit 2, help exit 0 on standard output, and a node file that cannot be read
/// exit 1 naming it.
#[test]
fn the_command_lines_and_their_exit_statuses() {
    let fake = Fake::default();
    let steps = Steps::default();
    let run = |words: &[&str]| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let knobs = Knobs {
            mounter: &fake,
            sleeper: &steps,
            stop: std::future::pending::<()>(),
        };
        let code = run_mount_with(&line(words), &mut out, &mut err, knobs);
        (
            format!("{code:?}"),
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    };
    let (code, _, err) = run(&["mount", "xyz", "/mnt"]);
    assert_eq!(code, format!("{:?}", std::process::ExitCode::from(2)));
    assert!(err.contains("not a tree id: xyz"), "{err}");
    let (code, _, _) = run(&["mount", &"0".repeat(64)]);
    assert_eq!(code, format!("{:?}", std::process::ExitCode::from(2)));
    let (code, out, _) = run(&["mount", "--help"]);
    assert_eq!(code, format!("{:?}", std::process::ExitCode::SUCCESS));
    assert!(out.contains("tierstore-mount"), "{out}");
    let (code, _, err) = run(&[
        "mount",
        "--config",
        "/no/such/node.toml",
        &"0".repeat(64),
        "/mnt",
    ]);
    assert_eq!(code, format!("{:?}", std::process::ExitCode::from(1)));
    assert!(
        err.starts_with("tierstore mount: /no/such/node.toml: cannot read: "),
        "{err}"
    );

    let unmounting = |words: &[&str]| {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_unmount_with(&line(words), &mut out, &mut err, &fake);
        (format!("{code:?}"), String::from_utf8(err).unwrap())
    };
    let (code, _) = unmounting(&["unmount"]);
    assert_eq!(code, format!("{:?}", std::process::ExitCode::from(2)));
    let (code, err) = unmounting(&["unmount", "--config", "/no/such/node.toml", "/mnt"]);
    assert_eq!(code, format!("{:?}", std::process::ExitCode::from(1)));
    assert!(
        err.starts_with("tierstore unmount: /no/such/node.toml: cannot read: "),
        "{err}"
    );
}

/// Asserts the whole of a run of each verb on a node file, as the binary runs them (the system's
/// mount table and the watch of SIGTERM and SIGINT), each verb on a runtime of its own beside the
/// provider's: a mount of an unknown id exits 1 with `no tree <id> in this store`, and an unmount
/// of a path never mounted exits 0; and that the binary's verbs include both (`--help` exits 0).
/// The path is an empty directory for a process the system's mounter binds for, and a path where
/// nothing is for one it links for (one without `CAP_SYS_ADMIN`, as CI's user), as each needs.
#[test]
fn a_run_of_each_verb_on_a_node_file() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let served = runtime.block_on(Served::start("mount-run"));
    let file = served.dir.path().join("node.toml");
    let text = node_text(&served.socket, "").replace(".tierstore/", "cas/");
    std::fs::write(&file, text).unwrap();
    let at = match super::super::super::mount_system::system().way() {
        Way::Bind => served.at(),
        Way::Link => served.dir.path().join("link"),
    };
    let config = file.to_str().unwrap();
    let path = at.to_str().unwrap();
    let id = unknown().to_string();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_mount(
        &line(&["mount", "--config", config, &id, path]),
        &mut out,
        &mut err,
    );
    assert_eq!(
        format!("{code:?}"),
        format!("{:?}", std::process::ExitCode::from(1))
    );
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!("tierstore mount: no tree {id} in this store\n")
    );
    let mut err = Vec::new();
    let code = run_unmount(
        &line(&["unmount", "--config", config, path]),
        &mut out,
        &mut err,
    );
    assert_eq!(
        format!("{code:?}"),
        format!("{:?}", std::process::ExitCode::SUCCESS)
    );
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!("tierstore unmount: unmounted {path}\n")
    );
    assert_eq!(out, b"");
    for verb in [MOUNT, UNMOUNT] {
        let code = super::super::super::answer(&line(&[verb, "--help"]));
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", Some(std::process::ExitCode::SUCCESS)),
            "{verb}"
        );
    }
    runtime.block_on(served.stop());
}

/// A writer every write of which fails.
struct Closed;

impl std::io::Write for Closed {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("closed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Asserts each failure of `tierstore unmount`, by its words: a mount table that cannot be read,
/// an unmount the system refuses (the source is then kept), a `Release` with no service to ask, and
/// standard error closed.
#[tokio::test]
async fn each_failure_of_unmount_is_told() {
    let served = Served::start("unmount-fails").await;
    let at = served.at();
    let shown = at.display();
    let mut err = Vec::new();
    let fake = Fake::unreadable_at(1);
    assert_eq!(
        unmount(&served.service(), &fake, &at, &mut err).await,
        Err("cannot read the mount table: Input/output error (os error 5)".to_owned())
    );

    let dir = served.placed(&at).await;
    let fake = Fake::refusing_unmount(16);
    fake.mounted_before(&dir, &at);
    // EBUSY, in the system's words: "Device or resource busy" on Linux, "Resource busy" on macOS.
    let busy = io::Error::from_raw_os_error(16);
    assert_eq!(
        unmount(&served.service(), &fake, &at, &mut err).await,
        Err(format!("cannot unmount {shown}: {busy}"))
    );
    assert_eq!(served.service().mount(&source_of(&at)).await.unwrap(), dir);

    let nobody = Service {
        socket: served.dir.path().join("nobody.sock"),
    };
    assert_eq!(
        unmount(&nobody, &Fake::default(), &at, &mut err).await,
        Err(format!(
            "no mount service at {}: No such file or directory (os error 2)",
            nobody.socket.display()
        ))
    );
    assert_eq!(err, b"");

    assert_eq!(
        unmount(&served.service(), &Fake::default(), &at, &mut Closed).await,
        Err("writing the output: closed".to_owned())
    );
    served.assert_released(&at).await;
    served.stop().await;
}

/// The example node file the packages ship, `packaging/config.toml`: the file an operator places
/// as `/etc/tierstore/config.toml`, which the verbs read when they are given no `--config` on
/// Linux.
const PACKAGED: &str = include_str!("../../../../../packaging/config.toml");

/// The names of a host with the account the packages make (`packaging/tierstore.conf`): a user and
/// a group named `tierstore`, id 990 here; every other name is unknown.
fn with_the_account(_database: Database, name: &str) -> Found {
    Ok((name == "tierstore").then_some(990))
}

/// The settings of the packaged node file, loaded as a start loads it on a host with the account.
fn packaged() -> Settings {
    let run = PerRun {
        host: Host {
            names: with_the_account,
            ..Host::SYSTEM
        },
        ..DEFAULTS
    };
    settings_from_text(PACKAGED, run).unwrap()
}

/// Asserts that the packaged node file, placed as the file the verbs read by default, gives them
/// the mount service: the socket of its `mount-provider` interface is
/// `/var/lib/tierstore/provider.sock` (in the state directory of the packages' unit, and the socket
/// jobscheduler's agent is given), the lease is the default `trees.ttl_max` of 24 hours, and the
/// folder is `.tierstore/`. Catches an example that is a storage node, or a cache node with no
/// `mount-provider` interface, with either of which `tierstore mount` with no `--config` is
/// refused with `no mount service: /etc/tierstore/config.toml has no mount-provider interface`.
#[test]
fn the_packaged_node_file_has_the_mount_service_the_verbs_read_by_default() {
    #[cfg(target_os = "linux")]
    assert_eq!(
        super::super::config_path(None),
        PathBuf::from("/etc/tierstore/config.toml")
    );
    let folder = content_addressed_of(PACKAGED).unwrap();
    let file = super::super::config_path(None);
    let wanted = Node {
        socket: PathBuf::from("/var/lib/tierstore/provider.sock"),
        ttl_max: Duration::from_secs(24 * 3600),
        folder: ContentAddressed::new(".tierstore/", ContentHash::Sha256).unwrap(),
    };
    assert_eq!(Node::of(&file, packaged(), folder), Ok(wanted));
}

/// Asserts that the packaged node file serves the trees its mount service answers and takes the
/// writes of `tierstore tree put`: it is a cache node whose `fs` interface this process serves at
/// `/run/tierstore/fs`, the mount the provider answers under, owned by the account (its control
/// socket of the account's group, every entry reported as the account's user and group), and
/// whose cache takes writes and sends them to the upstream. Catches an `fs` interface left out (the
/// provider would answer every `Prepare` and `Mount` `UNAVAILABLE`, and the load refuses that file),
/// a provider under another mount than the one served, and a read cache, which refuses every put
/// of `tree put` through the node's S3 front with 403.
#[test]
fn the_packaged_node_file_serves_its_trees_and_takes_the_writes_of_tree_put() {
    let Settings::Cache(cache) = packaged() else {
        panic!("the packaged node file is not a cache node's");
    };
    let provider = cache.provider.as_ref().expect("a mount-provider interface");
    let fs = cache.fs.as_ref().expect("an fs interface");
    assert!(provider.served);
    assert_eq!(fs.mountpoint, PathBuf::from("/run/tierstore/fs"));
    assert_eq!(provider.mountpoint, fs.mountpoint);
    assert_eq!((fs.client_group, fs.owner), (990, (990, 990)));
    assert!(cache.cache.write_through);
}
