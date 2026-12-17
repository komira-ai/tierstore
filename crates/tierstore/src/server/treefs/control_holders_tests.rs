//! The control socket's `holders`: who holds the groups of the cache's read path, over the socket
//! and as the handler writes a list.
//!
//! Catches: a verb the socket does not answer, or answers with words after it; a list that leaves
//! out a holder, counts a shared group twice, or does not say the bytes in use; a field of a
//! holder or of a source missing from the answer or named another way; a node with no read path
//! that refuses the verb rather than list none; a held core that stops listing; bounds of the list
//! whose answer at their largest does not fit in the longest answer a client reads, or that leave
//! room for one more row.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::net::UnixStream;
use std::path::Path;

use serde_json::{Value, json};
use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{HolderId, PackId, PackKey, PackRoot};

use super::{Control, MAX_ANSWER, MOST_HOLDERS, MOST_SOURCES, handle};
use crate::TreeDigest;
use crate::server::local_cache::served::holders::{
    HolderKind, HolderRow, HoldersList, Most, SourceRow, answer_most,
};
use crate::server::provider::names::{MAX_NAME_BYTES, SourceId};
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
        list.answer(),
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

/// The largest source row: its agent and run at the longest, each byte a control character (which
/// JSON writes as six), its index and attempt at their most digits, at the path they make.
fn largest_source() -> SourceRow {
    let name = "\u{1}".repeat(MAX_NAME_BYTES);
    let id = SourceId {
        agent: name.clone(),
        run: name,
        index: u32::MAX,
        attempt: u64::MAX,
    };
    let path = format!(
        "mount-provider/{}/{}/a{}/{}",
        hex::encode(&id.agent),
        hex::encode(&id.run),
        id.attempt,
        id.index
    );
    SourceRow { path, id: Some(id) }
}

/// The largest holder row of a session, with no source: every number at its most digits.
fn largest_holder(holder: u64) -> HolderRow {
    HolderRow {
        holder: HolderId(holder),
        kind: HolderKind::Session,
        tree: Some(TreeDigest::of(b"a tree")),
        sources: Vec::new(),
        sources_omitted: u64::MAX,
        held_bytes: u64::MAX,
        shared_bytes: u64::MAX,
        groups: u32::MAX,
        age_ms: Some(u64::MAX),
    }
}

/// The bytes of the answer line of `holders` largest holders and `sources` largest sources, all
/// of them the first holder's (the arrangement with the fewest commas saved), its newline included.
fn line_of(holders: usize, sources: usize) -> usize {
    let mut rows: Vec<HolderRow> = (0..holders as u64)
        .map(|i| largest_holder(u64::MAX - i))
        .collect();
    if let Some(first) = rows.first_mut() {
        first.sources = vec![largest_source(); sources];
    }
    let list = HoldersList {
        in_use: u64::MAX,
        holders: rows,
        omitted: u64::MAX,
        omitted_bytes: u64::MAX,
    };
    let json = list.answer().to_string();
    assert_eq!(
        json.len(),
        answer_most(holders, sources),
        "the largest is exact"
    );
    json.len() + 1
}

/// Asserts that the answer of `holders` at its bounds, every row at its largest, fits in the
/// longest answer a client of the socket reads, and that one more source, or one more holder with
/// a source of its own, would not; and that the bounds are those the module docs give. Catches
/// bounds not made from the answer's limit, and a largest row that leaves out a field or a digit.
#[test]
fn the_holders_answer_at_its_bounds_fits_the_longest_answer_and_one_row_more_does_not() {
    assert_eq!(MAX_ANSWER, 64 * 1024);
    assert_eq!((MOST_HOLDERS, MOST_SOURCES), (27, 28));
    assert!(line_of(MOST_HOLDERS, MOST_SOURCES) <= MAX_ANSWER);
    assert!(line_of(MOST_HOLDERS, MOST_SOURCES + 1) > MAX_ANSWER);
    assert!(line_of(MOST_HOLDERS + 1, MOST_HOLDERS + 1) > MAX_ANSWER);
    assert!(largest_source().fits());
}

/// Asserts the bounds made from a limit at their edges: a limit one byte short of an answer of one
/// holder and one source names none, and the limit of that answer names one of each; a limit of
/// nothing names none. Catches a bound that names a source with no holder, or a row past its limit.
#[test]
fn a_limit_names_a_holder_and_a_source_only_once_both_fit() {
    let one = line_of(1, 1);
    assert_eq!(
        Most::within(one),
        Most {
            holders: 1,
            sources: 1
        }
    );
    let none = Most {
        holders: 0,
        sources: 0,
    };
    assert_eq!(Most::within(one - 1), none);
    assert_eq!(Most::within(0), none);
    assert_eq!(Most::within(answer_most(0, 0)), none);
    assert_eq!(answer_most(0, 0) + 1, line_of(0, 0));
}

/// Asserts that a source whose row is one byte longer than the largest one is not one the answer
/// may name, and the largest one is. Catches a test of a row's length that is off by its comma.
#[test]
fn a_source_row_one_byte_past_the_largest_does_not_fit() {
    let mut longer = largest_source();
    longer.path.push('0');
    assert!(largest_source().fits());
    assert!(!longer.fits());
}
