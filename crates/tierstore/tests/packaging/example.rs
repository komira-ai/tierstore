//! The example files of `packaging` as the tests of the templates read them: the drain they leave
//! to the defaults, and the templates' example file with the files and names of the host it names
//! made in a scratch directory, so that the binary's `--check-config` reads it whole.

use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use tierstore::server::cli::Cli;

/// The drain of the templates' example file, `packaging/config.toml`, a cache node's: its
/// `[server]` gives no key of the drain, so it is the defaults, which every shape reads from
/// `[server]` alike; they are taken from the storage node's example, `storage-node.toml`, which
/// gives none either and loads into these settings.
pub(crate) fn defaults() -> Cli {
    let text = |name: &str| std::fs::read_to_string(packaging(name)).expect("the example file");
    let cache: toml::Table = text("config.toml").parse().expect("TOML");
    for key in ["drain_lb_wait", "drain_deadline"] {
        assert_eq!(cache["server"].get(key), None, "{key}");
    }
    Cli::from_config_text(&text("storage-node.toml")).expect("the example file loads")
}

/// The path of the file `name` of `packaging`.
pub(crate) fn packaging(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packaging")
        .join(name)
}

/// The example file `packaging/config.toml` copied into `scratch`, with each file it names under
/// `/etc/tierstore` (the key files) made in `scratch` (a key of the form the process reads, mode
/// 0600, each with an access key id of its own) and named there instead, its cache directory in
/// `scratch`, and the account it names (`tierstore`, the user and group of the files of its trees
/// and the group of its control socket) the ids of the user and group of `scratch`; the path.
pub(crate) fn example_file_in(scratch: &Path) -> PathBuf {
    let mut text = std::fs::read_to_string(packaging("config.toml")).expect("the example file");
    let meta = std::fs::metadata(scratch).unwrap();
    let (uid, gid) = (meta.uid(), meta.gid());
    let cache = scratch.join("cache").display().to_string();
    for (on_host, here) in [
        ("\"/var/lib/tierstore/cache\"", format!("{cache:?}")),
        ("\"tierstore:tierstore\"", format!("\"{uid}:{gid}\"")),
        (
            "client_group = \"tierstore\"",
            format!("client_group = \"{gid}\""),
        ),
    ] {
        assert!(text.contains(on_host), "{on_host}");
        text = text.replace(on_host, &here);
    }
    let names = ["access.key", "daemons.key", "cold.credentials"];
    for (index, name) in names.into_iter().enumerate() {
        let on_host = format!("/etc/tierstore/{name}");
        assert!(text.contains(&on_host), "{on_host}");
        let key = scratch.join(name);
        std::fs::write(&key, format!("KEYID{index}\nsecret-{name}-0123456789\n")).unwrap();
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        text = text.replace(&on_host, &key.display().to_string());
    }
    let left: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#') && line.contains("/etc/tierstore/"))
        .collect();
    assert_eq!(left, Vec::<&str>::new(), "every file it names is made");
    let file = scratch.join("config.toml");
    std::fs::write(&file, text).unwrap();
    file
}
