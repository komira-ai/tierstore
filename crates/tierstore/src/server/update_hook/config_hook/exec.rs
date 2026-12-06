//! What a config update of a Mac can carry through the hand-over to the next image of the job's
//! process (`SIGUSR2`, the program update's way since one process serves the volume), beside what
//! `prepare` compares for any hand-over (the listening addresses, the hand-over socket, the three
//! paths of the `fs` interface).
//!
//! The next image starts on the new file with `--handed 0` and takes the offer of the image before
//! it only as a taker checks one (`cache_cli.rs`, `read_offer`): its S3 and OCI sockets on the new
//! file's addresses, its NFS socket on the new file's `nfs.listen` and its control socket at the
//! new file's path, and the cache lock at the lock file of the new `local_cache.path`; and only a
//! cache node (`[local_cache]` and `[cold_store]`, no `[hot_store]`) is handed an offer at all
//! (`next_image.rs`, `handed_offer`). An offer the new image refuses ends the process, which
//! launchd starts again on the new file with sockets of its own: a restart, which on a node that
//! holds a mount leaves the clients' hard mount waiting on the old NFS address. So a change of any
//! of these is not a hand-over: `prepare` refuses it on a node whose process serves the mount
//! (`mode_unsupported`, unless the params say `mode = "restart"`), and makes it a restart on one
//! that serves none.

use std::net::SocketAddr;

use super::super::HOT_STORE_TABLE;
use super::super::shape::FS_INTERFACE;

/// The table of a cache node's cache, whose `path` holds the cache's lock file.
const LOCAL_CACHE_TABLE: &str = "local_cache";
/// The table of the upstream every cache node has.
const COLD_STORE_TABLE: &str = "cold_store";
/// The NFS address of an `fs` interface that leaves `nfs.listen` out: the loader's default
/// (`DEFAULT_LISTEN` of `treefs/nfs/config.rs`).
const DEFAULT_NFS_LISTEN: &str = "127.0.0.1:12049";

/// What of a file the next image must find as the image before it left it, read as TOML (not
/// loaded: what the loader refuses is the binary's `--check-config` to refuse).
#[derive(Debug, PartialEq, Eq)]
struct Carried {
    /// The file is a cache node's: the one shape that is handed an offer.
    cache_node: bool,
    /// `local_cache.path`, as it reads.
    cache_path: Option<String>,
    /// Whether the file has an `fs` interface.
    fs: bool,
    /// Its `nfs.listen` (the default when it leaves it out); a value that is no address is kept
    /// as it reads, so that two files that differ there differ.
    nfs_listen: Option<Result<SocketAddr, String>>,
}

/// What of `text` the next image must take as it was; `None` for a text that is not TOML.
fn carried(text: &str) -> Option<Carried> {
    let table: toml::Table = text.parse().ok()?;
    let has = |key: &str| table.get(key).is_some();
    let cache_path = table
        .get(LOCAL_CACHE_TABLE)
        .and_then(|cache| cache.get("path"))
        .map(|path| {
            path.as_str()
                .map_or_else(|| path.to_string(), str::to_owned)
        });
    let fs = table
        .get("interface")
        .and_then(toml::Value::as_array)
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry.get("type").and_then(toml::Value::as_str) == Some(FS_INTERFACE))
        });
    let nfs_listen = fs.map(|entry| {
        let given = entry
            .get("params")
            .and_then(|params| params.get("nfs"))
            .and_then(|nfs| nfs.get("listen"));
        let text = given.map_or_else(
            || DEFAULT_NFS_LISTEN.to_owned(),
            |value| {
                value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned)
            },
        );
        text.parse::<SocketAddr>().map_err(|_| text)
    });
    Some(Carried {
        cache_node: has(LOCAL_CACHE_TABLE) && has(COLD_STORE_TABLE) && !has(HOT_STORE_TABLE),
        cache_path,
        fs: fs.is_some(),
        nfs_listen,
    })
}

/// What of the change from the file that serves (`serving`) to the staged one the next image could
/// not take from the offer, as the detail of a refusal names it; empty when the hand-over carries
/// the change. A file that is not TOML (the one that serves, when the binary's check let it
/// through) carries nothing.
pub(super) fn not_carried(serving: &str, staged: &str) -> Vec<&'static str> {
    let (Some(old), Some(new)) = (carried(serving), carried(staged)) else {
        return vec!["a file that is not TOML"];
    };
    let mut lost = Vec::new();
    if !(old.cache_node && new.cache_node) {
        lost.push("the shape of a cache node ([local_cache] and [cold_store], no [hot_store])");
    }
    if old.cache_path != new.cache_path {
        lost.push("local_cache.path (the cache lock)");
    }
    if old.fs != new.fs {
        lost.push("the fs interface (one file has it, the other has none)");
    } else if old.nfs_listen != new.nfs_listen {
        lost.push("the fs interface's nfs.listen (the NFS socket)");
    }
    lost
}

#[cfg(test)]
mod tests {
    use super::not_carried;

    /// A cache node with an `fs` interface whose `nfs` params are `nfs` and whose cache is at
    /// `cache`.
    fn mac(nfs: &str, cache: &str) -> String {
        format!(
            "[[interface]]\ntype = \"s3\"\nparams = {{ addresses = [\"127.0.0.1:9300\"] }}\n\n\
             [[interface]]\ntype = \"fs\"\nparams = {{ mountpoint = \"/m\"{nfs} }}\n\n\
             [server]\nbucket = \"b\"\n\n[local_cache]\npath = \"{cache}\"\nbudget = \"1GiB\"\n\n\
             [cold_store]\nkind = \"memory\"\n"
        )
    }

    /// Asserts that a change the next image takes from the offer as it is carries: the same file,
    /// another budget, a comment, `nfs.listen` given as the default it had left out, and the
    /// default given back as left out. Catches a refusal of the config updates a Mac takes every
    /// day, which would leave it as it was before: no config change ever reaching it.
    #[test]
    fn a_change_the_next_image_takes_as_it_is_is_carried() {
        let base = mac("", "/c");
        let empty: Vec<&str> = Vec::new();
        assert_eq!(not_carried(&base, &base), empty);
        assert_eq!(not_carried(&base, &base.replace("1GiB", "2GiB")), empty);
        assert_eq!(not_carried(&base, &format!("# new\n{base}")), empty);
        let given = mac(", nfs = { listen = \"127.0.0.1:12049\" }", "/c");
        assert_eq!(not_carried(&base, &given), empty);
        assert_eq!(not_carried(&given, &base), empty);
    }

    /// Asserts that each change the next image would refuse in the offer is named, alone and
    /// together: another `local_cache.path`, another NFS address (and one that is no address), an
    /// `fs` interface added or removed, a file of another shape (with `[hot_store]`, without
    /// `[local_cache]` or without `[cold_store]`) on either side, and a text that is not TOML. Catches a hand-over whose new
    /// image refuses the offer and exits, which launchd answers with a start that unmounts.
    #[test]
    fn each_change_the_next_image_would_refuse_is_named() {
        let base = mac("", "/c");
        let cache = "local_cache.path (the cache lock)";
        let nfs = "the fs interface's nfs.listen (the NFS socket)";
        let fs = "the fs interface (one file has it, the other has none)";
        let shape = "the shape of a cache node ([local_cache] and [cold_store], no [hot_store])";
        assert_eq!(not_carried(&base, &mac("", "/d")), [cache]);
        let numbered = base.replace("path = \"/c\"", "path = 5");
        assert_eq!(not_carried(&base, &numbered), [cache]);
        assert_eq!(not_carried(&numbered, &numbered), Vec::<&str>::new());
        let moved = mac(", nfs = { listen = \"127.0.0.1:12050\" }", "/c");
        assert_eq!(not_carried(&base, &moved), [nfs]);
        let odd = mac(", nfs = { listen = 5 }", "/c");
        assert_eq!(not_carried(&base, &odd), [nfs]);
        assert_eq!(not_carried(&odd, &odd), Vec::<&str>::new());
        let without = base.replace("type = \"fs\"", "type = \"trees\"");
        assert_eq!(not_carried(&base, &without), [fs]);
        assert_eq!(not_carried(&without, &base), [fs]);
        let hot = format!("{base}\n[hot_store]\nkind = \"memory\"\n");
        assert_eq!(not_carried(&base, &hot), [shape]);
        assert_eq!(not_carried(&hot, &base), [shape]);
        let no_cache = base.replace("[local_cache]", "[other]");
        assert_eq!(not_carried(&base, &no_cache), [shape, cache]);
        let no_upstream = base.replace("[cold_store]", "[other]");
        assert_eq!(not_carried(&base, &no_upstream), [shape]);
        assert_eq!(
            not_carried(&base, &mac(", nfs = { listen = \"127.0.0.1:1\" }", "/d")),
            [cache, nfs]
        );
        assert_eq!(
            not_carried(&base, "not = = toml"),
            ["a file that is not TOML"]
        );
        assert_eq!(
            not_carried("not = = toml", &base),
            ["a file that is not TOML"]
        );
    }
}
