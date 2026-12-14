//! The control socket's `holders`: who holds the groups of the cache's read path, over the socket
//! and as the handler writes a list.
//!
//! Catches: a verb the socket does not answer, or answers with words after it; a list that leaves
//! out a holder, counts a shared group twice, or does not say the bytes in use; a field of a
//! holder or of a source missing from the answer or named another way; a node with no read path
//! that refuses the verb rather than list none; a held core that stops listing.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::UnixStream;
use std::path::Path;

use serde_json::{Value, json};
use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{HolderId, PackId, PackKey, PackRoot};

use super::{Control, handle, holders_answer};
use crate::TreeDigest;
use crate::server::local_cache::served::holders::{HolderKind, HolderRow, HoldersList, SourceRow};
use crate::server::provider::names::SourceId;
use crate::server::treefs::testing::{Rig, sample};

const MIB: u64 = 1 << 20;

/// Asks `request` on a new connection to the socket at `path`: the answer.
fn ask(path: &Path, request: &str) -> Value {
    let mut read = BufReader::new(UnixStream::connect(path).unwrap());
    read.get_mut()
        .write_all(format!("{request}\n").as_bytes())
        .unwrap();
    let mut line = String::new();
    assert!(
        read.read_line(&mut line).unwrap() > 0,
        "no answer to {request}"
    );
    serde_json::from_str(&line).unwrap()
}

/// The control socket of `rig`, at its path.
fn serve(rig: &Rig) -> (Control, std::path::PathBuf) {
    let path = rig.dir.path().join("control.sock");
    let gid = std::fs::metadata(&rig.runtime).unwrap().gid();
    (Control::serve(rig.core.clone(), &path, gid).unwrap(), path)
}

/// The spec of a pack of `size` bytes of key `key`.
fn spec(key: &str, size: u64) -> EntrySpec {
    EntrySpec {
        pack: PackId {
            key: PackKey(key.to_owned()),
            root: PackRoot::Digest([4; 32]),
        },
        size,
    }
}

/// Asserts the answer over the socket of a node whose read path has two holders sharing a group:
/// each listed with its kind, its bytes (the shared group counted to the lower id), its shared
/// bytes and its groups, the one holding more first, and the bytes in use; the same while the core
/// is held; and `holders` with a word after it refused as unknown. Catches a verb not wired to the
/// socket, a shared group counted twice, and a held core that refuses a listing.
#[test]
fn the_socket_lists_the_holders_of_the_read_path() {
    let rig = Rig::reading("tfs-control-holders", sample());
    let (_control, path) = serve(&rig);
    let store = rig.reads.as_ref().unwrap().store();
    store
        .hold_groups(HolderId(5), &spec("cas/a", MIB), &[0])
        .unwrap();
    store
        .hold_groups(HolderId(3), &spec("cas/a", MIB), &[0])
        .unwrap();
    store
        .hold_groups(HolderId(3), &spec("cas/b", 3 * MIB), &[0])
        .unwrap();
    let row = |holder: u64, held: u64, shared: u64, groups: u32| {
        json!({
            "holder": holder,
            "kind": "other",
            "tree": null,
            "sources": [],
            "sources_omitted": 0,
            "held_bytes": held,
            "shared_bytes": shared,
            "groups": groups,
            "age_ms": null,
        })
    };
    let expected = json!({
        "ok": true,
        "in_use": 4 * MIB,
        "holders": [row(3, 4 * MIB, 0, 2), row(5, 0, MIB, 1)],
        "omitted": 0,
        "omitted_bytes": 0,
    });
    assert_eq!(ask(&path, "holders"), expected);
    rig.core.hold(true);
    assert_eq!(ask(&path, "holders"), expected);
    rig.core.hold(false);
    assert_eq!(
        ask(&path, "holders now"),
        json!({"ok": false, "error": "unknown request"})
    );
}

/// Asserts that a node with no read path answers `holders` with no holder and nothing in use.
/// Catches a verb that is refused, or fails, where there is nothing to list.
#[test]
fn a_node_with_no_read_path_lists_no_holder() {
    let rig = Rig::new("tfs-control-no-holders", sample());
    assert_eq!(
        handle(&rig.core, "holders"),
        json!({"ok": true, "in_use": 0, "holders": [], "omitted": 0, "omitted_bytes": 0})
    );
}

/// Asserts every field of the answer for a session's holder: its tree's digest in hex, a source
/// the path names (with its agent, run, index and attempt) beside one it does not (its path
/// alone), the sources left out, its bytes, shared bytes, groups and age, and the holders and
/// bytes left out of the list. Catches a field of a session's row or of a source missing, named
/// another way, or written with the wrong value.
#[test]
fn a_sessions_row_is_answered_with_its_tree_sources_and_age() {
    let tree = TreeDigest::of(b"a tree");
    let id = SourceId {
        agent: "agent-1".to_owned(),
        run: "js.7".to_owned(),
        index: 2,
        attempt: 3,
    };
    let list = HoldersList {
        in_use: 9 * MIB,
        holders: vec![HolderRow {
            holder: HolderId(1 << 32),
            kind: HolderKind::Session,
            tree: Some(tree),
            sources: vec![
                SourceRow {
                    path: "mount-provider/6167656e742d31/6a732e37/a3/2".to_owned(),
                    id: Some(id),
                },
                SourceRow {
                    path: "job-a/0".to_owned(),
                    id: None,
                },
            ],
            sources_omitted: 4,
            held_bytes: 5 * MIB,
            shared_bytes: MIB,
            groups: 6,
            age_ms: Some(7_000),
        }],
        omitted: 2,
        omitted_bytes: 4 * MIB,
    };
    assert_eq!(
        holders_answer(&list),
        json!({
            "ok": true,
            "in_use": 9 * MIB,
            "holders": [{
                "holder": 1_u64 << 32,
                "kind": "session",
                "tree": tree.to_string(),
                "sources": [
                    {
                        "path": "mount-provider/6167656e742d31/6a732e37/a3/2",
                        "agent": "agent-1",
                        "run": "js.7",
                        "index": 2,
                        "attempt": 3,
                    },
                    {"path": "job-a/0"},
                ],
                "sources_omitted": 4,
                "held_bytes": 5 * MIB,
                "shared_bytes": MIB,
                "groups": 6,
                "age_ms": 7_000,
            }],
            "omitted": 2,
            "omitted_bytes": 4 * MIB,
        })
    );
}
