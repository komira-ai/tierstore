//! Who holds what (`holders.rs`, Linux, the FUSE front): the list of the holders of the cache's
//! groups an operator reads on the control socket, and the bytes by kind of holder `/metricz`
//! shows.
//!
//! Two trees share packs: `T` holds three packs of 1 MiB (one group each) and has two sources, of
//! two agents, one naming an attempt; `U` holds the same three and one of its own, and has one
//! source. `T` is mounted first, so its holder has the lower id and is counted the three shared
//! groups; `U` is counted its own group and told the three as shared. The trees' clock is moved by
//! hand between the mounts, so each holder's age is exact.
//!
//! Catches: a list whose bytes count a group two holders share twice, or that do not sum to the
//! account's in use; a holder listed without its tree, its sources or its age, a source not read
//! back to its agent, run, index and attempt; a list not bounded, or one that drops the bytes of
//! the holders it leaves out; a bound of sources that one tree's sources use up before the next
//! holder has one, or a source named whose row is longer than the bound was made for; a holder no
//! session registered left out, or listed as a session; a
//! session's holder still registered or listed once the session ended; a family of `/metricz`
//! that names a holder, or whose series grow with the holders.

#![expect(
    clippy::expect_used,
    reason = "test helpers: the module is cfg(all(test, linux)), which allow-expect-in-tests does not see"
)]

use std::sync::Arc;

use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{HolderId, PackId, PackKey, PackRoot};
use tierstore_limits::{Manager, Resource};

use super::holders::{
    HELD_BY_KIND, HolderKind, HolderRow, HoldersList, Most, SOURCE_ROW_MOST, SourceRow,
};
use super::reserve_tests::{Listed, tree};
use super::testing::Served;
use super::{Session, render_held_by_kind};
use crate::blocking::WorkLane;
use crate::server::provider::names::{LONGEST_PATH, SourceId};

const MIB: u64 = 1 << 20;

/// No bound: every holder and every source that fits is named.
const ALL: Most = Most {
    holders: usize::MAX,
    sources: usize::MAX,
};

/// The cache's budget: the held limit is 0.8 of it, room for every hold here.
const BUDGET: u64 = 64 * MIB;

/// The source `index` of `agent`'s run `run`, of attempt `attempt` (0: none named).
fn source(agent: &str, run: &str, attempt: u64, index: u32) -> SourceId {
    SourceId {
        agent: agent.to_owned(),
        run: run.to_owned(),
        index,
        attempt,
    }
}

/// The path the provider places `id` at (`provider/names.rs`).
fn path_of(id: &SourceId) -> String {
    let run = format!(
        "mount-provider/{}/{}",
        hex::encode(&id.agent),
        hex::encode(&id.run)
    );
    match id.attempt {
        0 => format!("{run}/{}", id.index),
        attempt => format!("{run}/a{attempt}/{}", id.index),
    }
}

/// The row of `id` in the list.
fn row_of(id: &SourceId) -> SourceRow {
    SourceRow {
        path: path_of(id),
        id: Some(id.clone()),
    }
}

/// `tree` mounted for the source at `path`, the source recorded first.
async fn mount(served: &Served, tree: &Listed, path: &str) -> Arc<Session> {
    served.trees.known(tree.digest, path, tree.list.clone());
    served
        .trees
        .open_for(&tree.digest, Some(path))
        .await
        .expect("the tree is mounted")
}

/// The two trees mounted: `T` for two sources at clock 0, `U` for one 5 s later, read 2 s after
/// that. The sessions, the trees, and the sources of `T` and of `U`.
struct Mounted {
    served: Served,
    manager: Manager,
    t: Listed,
    u: Listed,
    t_sources: [SourceId; 2],
    u_source: SourceId,
    sessions: Vec<Arc<Session>>,
}

async fn mounted(name: &str) -> Mounted {
    let manager = Manager::builder().blocking(Arc::new(WorkLane)).build();
    let served = Served::on(name, BUDGET, 1 << 40, &manager);
    let (t, u) = (tree("t", 3, "s", None), tree("t", 4, "u", None));
    let t_sources = [
        source("agent-1", "js.7", 0, 0),
        source("agent-2", "js.9", 2, 1),
    ];
    let u_source = source("agent-1", "js.8", 0, 0);
    let mut sessions = Vec::new();
    for id in &t_sources {
        sessions.push(mount(&served, &t, &path_of(id)).await);
    }
    served.clock.advance(5_000);
    sessions.push(mount(&served, &u, &path_of(&u_source)).await);
    served.clock.advance(2_000);
    Mounted {
        served,
        manager,
        t,
        u,
        t_sources,
        u_source,
        sessions,
    }
}

/// Asserts that the list names each holder with its kind, its tree's digest, every source of the
/// tree read back to its agent, run, index and attempt, the bytes counted to it, those it shares,
/// its groups and its age; that the holder that holds more comes first; and that the bytes listed
/// sum to the list's in use, which is the account's in use and what the sessions keep. Catches a
/// group shared by two trees counted to both (7 MiB listed where 4 are in use), a holder listed
/// without its tree, sources or age, and a source not read back from its path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_list_names_each_holder_its_sources_tree_bytes_and_age_and_sums_to_the_account() {
    let m = mounted("served-holders-list").await;
    let list = m.served.trees.holders(ALL);
    let holders: Vec<HolderId> = list.holders.iter().map(|row| row.holder).collect();
    assert_eq!(holders.len(), 2, "{list:?}");
    assert!(holders[0] < holders[1], "T was mounted first: {list:?}");
    let mut t_rows: Vec<SourceRow> = m.t_sources.iter().map(row_of).collect();
    t_rows.sort_by(|a, b| a.path.cmp(&b.path));
    let expected = HoldersList {
        in_use: 4 * MIB,
        holders: vec![
            HolderRow {
                holder: holders[0],
                kind: HolderKind::Session,
                tree: Some(m.t.digest),
                sources: t_rows,
                sources_omitted: 0,
                held_bytes: 3 * MIB,
                shared_bytes: 0,
                groups: 3,
                age_ms: Some(7_000),
            },
            HolderRow {
                holder: holders[1],
                kind: HolderKind::Session,
                tree: Some(m.u.digest),
                sources: vec![row_of(&m.u_source)],
                sources_omitted: 0,
                held_bytes: MIB,
                shared_bytes: 3 * MIB,
                groups: 4,
                age_ms: Some(2_000),
            },
        ],
        omitted: 0,
        omitted_bytes: 0,
    };
    assert_eq!(list, expected);
    let listed: u64 = list.holders.iter().map(|row| row.held_bytes).sum();
    assert_eq!(listed + list.omitted_bytes, list.in_use);
    assert_eq!(m.manager.row(Resource::CacheDisk).in_use, list.in_use);
    assert_eq!(m.served.trees.reserved(), list.in_use);
    drop(m.sessions);
}

/// Asserts that a list bounded to one holder and one source names the holder that holds the most,
/// with one source of its two, and counts what it leaves out: one source of the holder, one
/// holder and its bytes, so the bytes listed and left out still sum to the in use; a list bounded
/// to exactly the holders and sources there are (two holders, three sources) leaves none out; and
/// a list bounded to none names none and counts all. Catches a list that grows past its bound, and
/// a cut that drops the bytes of the holders it leaves out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bounded_list_counts_the_holders_and_sources_it_leaves_out() {
    let m = mounted("served-holders-bound").await;
    let list = m.served.trees.holders(Most {
        holders: 1,
        sources: 1,
    });
    assert_eq!(list.holders.len(), 1, "{list:?}");
    let first = &list.holders[0];
    assert_eq!(first.tree, Some(m.t.digest));
    assert_eq!((first.sources.len(), first.sources_omitted), (1, 1));
    assert_eq!((list.omitted, list.omitted_bytes), (1, MIB));
    assert_eq!(first.held_bytes + list.omitted_bytes, list.in_use);
    let exact = m.served.trees.holders(Most {
        holders: 2,
        sources: 3,
    });
    assert_eq!(exact, m.served.trees.holders(ALL));
    assert_eq!((exact.omitted, exact.omitted_bytes), (0, 0));
    assert_eq!(exact.holders[0].sources_omitted, 0);
    let none = m.served.trees.holders(Most {
        holders: 0,
        sources: 0,
    });
    assert_eq!((none.holders.len(), none.omitted), (0, 2));
    assert_eq!(none.omitted_bytes, 4 * MIB);
    drop(m.sessions);
}

/// Asserts that a bound of two sources gives one to each of the two holders, though the first
/// holder's tree has two: its first by path, and the second holder's one; each counts what it was
/// not given. Catches a bound that one tree's sources use up, leaving the next holder none.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bound_of_sources_gives_one_to_each_holder_in_turn() {
    let m = mounted("served-holders-deal").await;
    let list = m.served.trees.holders(Most {
        holders: 2,
        sources: 2,
    });
    let named: Vec<(Vec<SourceRow>, u64)> = list
        .holders
        .iter()
        .map(|row| (row.sources.clone(), row.sources_omitted))
        .collect();
    assert_eq!(
        named,
        vec![
            (vec![row_of(&m.t_sources[0])], 1),
            (vec![row_of(&m.u_source)], 0),
        ]
    );
    drop(m.sessions);
}

/// Asserts that a source of `T` whose row is longer than [`SOURCE_ROW_MOST`] is not named,
/// whatever the bound, and is counted with the sources left out, while a source whose path is
/// longer than any the mount provider places but whose row fits is named with `T`'s other
/// sources. Catches a row longer than the answer's bounds were made for, and a source refused for
/// its path's length alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_whose_row_is_longer_than_the_bound_is_counted_not_named() {
    let m = mounted("served-holders-long").await;
    let fitting = format!("job/{}", "x".repeat(LONGEST_PATH));
    let long = format!("job/{}", "x".repeat(SOURCE_ROW_MOST));
    m.served.trees.known(m.t.digest, &fitting, m.t.list.clone());
    m.served.trees.known(m.t.digest, &long, m.t.list.clone());
    let list = m.served.trees.holders(ALL);
    let first = &list.holders[0];
    assert_eq!(first.tree, Some(m.t.digest));
    let fitting = SourceRow {
        path: fitting,
        id: None,
    };
    assert!(fitting.fits());
    let mut t_rows: Vec<SourceRow> = m.t_sources.iter().map(row_of).collect();
    t_rows.push(fitting);
    t_rows.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!((first.sources.clone(), first.sources_omitted), (t_rows, 1));
    assert!(
        !SourceRow {
            path: long,
            id: None
        }
        .fits()
    );
    drop(m.sessions);
}

/// Asserts that a holder no session registered (a hold through the store itself) is listed as
/// `other`, in its place by its bytes, with no tree, source or age, and counted under `other` on `/metricz`; that a tree keeps
/// its row while one of its sources is left and leaves the list, and the registry, once its last
/// source ends; and that once every holder ended the list is empty and its in use 0. Catches a
/// hold of no session left out of the list (so it would not sum to the in use), a session's row
/// left after its end, and a registry that keeps the record of an ended session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hold_of_no_session_is_other_and_an_ended_session_leaves_the_list() {
    let m = mounted("served-holders-other").await;
    let other = HolderId(9);
    let spec = EntrySpec {
        pack: PackId {
            key: PackKey("cas/other".to_owned()),
            root: PackRoot::Digest([1; 32]),
        },
        size: 2 * MIB,
    };
    assert_eq!(
        m.served
            .store
            .hold_groups(other, &spec, &[0])
            .expect("held"),
        1
    );
    assert_eq!(m.served.trees.held_by_kind(), [4 * MIB, 2 * MIB]);
    let list = m.served.trees.holders(ALL);
    // Sorted by the bytes counted: T (3 MiB), the other holder (2 MiB), U (1 MiB).
    let kinds: Vec<HolderKind> = list.holders.iter().map(|row| row.kind).collect();
    assert_eq!(
        kinds,
        [HolderKind::Session, HolderKind::Other, HolderKind::Session]
    );
    let last = &list.holders[1];
    let expected = HolderRow {
        holder: other,
        kind: HolderKind::Other,
        tree: None,
        sources: Vec::new(),
        sources_omitted: 0,
        held_bytes: 2 * MIB,
        shared_bytes: 0,
        groups: 1,
        age_ms: None,
    };
    assert_eq!(last, &expected);
    assert_eq!(list.in_use, 6 * MIB);

    let mut sessions = m.sessions.into_iter();
    let (t_first, t_second, u) = (
        sessions.next().expect("T"),
        sessions.next().expect("T again"),
        sessions.next().expect("U"),
    );
    assert!(m.served.trees.release(&path_of(&m.t_sources[0])));
    drop(t_first);
    let after_one = m.served.trees.holders(ALL);
    let t_row = after_one
        .holders
        .iter()
        .find(|row| row.tree == Some(m.t.digest))
        .expect("T has a source left");
    assert_eq!(t_row.sources, vec![row_of(&m.t_sources[1])]);
    assert!(m.served.trees.release(&path_of(&m.t_sources[1])));
    drop(t_second);
    let after_t = m.served.trees.holders(ALL);
    let trees: Vec<_> = after_t.holders.iter().map(|row| row.tree).collect();
    assert_eq!(trees, vec![Some(m.u.digest), None]);
    // `U` is counted every group of its own now.
    assert_eq!(after_t.holders[0].held_bytes, 4 * MIB);
    assert!(m.served.trees.release(&path_of(&m.u_source)));
    drop(u);
    assert!(m.served.trees.holders.records().is_empty());
    m.served.store.drop_holder(other);
    assert_eq!(m.served.trees.holders(ALL), HoldersList::default());
    assert_eq!(m.served.trees.held_by_kind(), [0, 0]);
}

/// Asserts the family of the bytes held by kind of holder exactly: one type line and one series
/// for each kind, labelled by the resource and the kind alone, the same series with no holder and
/// with three, the kinds summing to the in use. Catches a label that names a holder, a tree or a
/// source (one series for each holder), and a family whose series come and go with the holders.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_series_of_the_held_family_names_a_holder() {
    let empty = render_held_by_kind([0, 0]);
    let m = mounted("served-holders-family").await;
    let other = HolderId(9);
    let spec = EntrySpec {
        pack: PackId {
            key: PackKey("cas/other".to_owned()),
            root: PackRoot::Digest([1; 32]),
        },
        size: MIB,
    };
    m.served
        .store
        .hold_groups(other, &spec, &[0])
        .expect("held");
    let page = render_held_by_kind(m.served.trees.held_by_kind());
    assert_eq!(
        page,
        format!(
            "# TYPE {HELD_BY_KIND} gauge\n\
             {HELD_BY_KIND}{{resource=\"cache_disk\",kind=\"session\"}} {}\n\
             {HELD_BY_KIND}{{resource=\"cache_disk\",kind=\"other\"}} {}\n",
            4 * MIB,
            MIB
        )
    );
    let series = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| line.rsplit_once(' ').expect("a sample").0.to_owned())
            .collect()
    };
    assert_eq!(series(&page), series(&empty));
    for name in series(&page) {
        let labels = name
            .strip_prefix(HELD_BY_KIND)
            .and_then(|rest| rest.strip_prefix('{'))
            .and_then(|rest| rest.strip_suffix('}'))
            .expect("labels");
        let keys: Vec<&str> = labels
            .split(',')
            .map(|pair| pair.split_once('=').expect("a label").0)
            .collect();
        assert_eq!(keys, ["resource", "kind"], "{name}");
    }
    assert_eq!(
        m.served.trees.held_by_kind().iter().sum::<u64>(),
        m.served.trees.holders(ALL).in_use
    );
    m.served.store.drop_holder(other);
    drop(m.sessions);
}
