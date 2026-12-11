//! What the log says of a `Mount` that waits for its tree or is not answered its directory: one
//! line for each condition at most every 30 s on the cache's clock, with the condition and its
//! numbers, never one for each call; the answers on the socket are as before.

use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tierstore_limits::{Resource, Row};
use tracing::Level;
use tracing::subscriber::set_default;

use super::testing::{READ_ONLY, Rig, node_bounds, sidecar_key_of, sidecar_of, source};
use super::{ProviderError, sources::PREFETCH_QUEUE_BYTES};
use crate::server::build_info::stderr_log::LineLog;
use crate::server::local_cache::testing::until;
use crate::server::local_cache::trees::TreesConfig;
use crate::{ListEntry, ListKind, Mode, TreeList};

/// The lines a test's log writes.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Lines {
    /// The lines written so far of the provider's calls: those of a `Mount` and of a call
    /// answered `UNAVAILABLE`.
    fn calls(&self) -> Vec<String> {
        let bytes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|line| {
                line.starts_with("tierstore: mount provider: a Mount of ")
                    || line.starts_with("tierstore: mount provider: a call is answered ")
            })
            .map(str::to_owned)
            .collect()
    }
}

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A tree of one empty file, `f<i>`: a tree other than the rig's for each `i`, with no file to
/// read.
fn tree(i: u32) -> TreeList {
    TreeList {
        entries: vec![ListEntry {
            path: format!("f{i}"),
            kind: ListKind::File {
                mode: Mode::new(0o644).expect("a mode"),
                size: 0,
                source: None,
                sha256: None,
            },
        }],
    }
}

/// The answer of a `Mount` whose tree is not placed within its wait, as before.
fn not_ready() -> Result<std::path::PathBuf, ProviderError> {
    Err(ProviderError::Unavailable("not ready".to_owned()))
}

/// The preparations admitted that read their list or make their tree, as `/metricz` shows them.
fn preparing(rig: &Rig) -> u64 {
    rig.provider.shared.counts.counts().1
}

/// The account of the tree lists of the rig's resource manager.
fn lists(rig: &Rig) -> Row {
    rig.bench.store.limits().row(Resource::TreeLists)
}

// Catches: a `Mount` that waits for the admission of its list, answered "not ready" for minutes
// with nothing in the log, so that a burst of failed starts cannot be told from the node.
/// Asserts that with the budget of the tree lists held by a preparation whose sidecar's body the
/// store holds, a `Mount` of another source, whose preparation waits for the admission of its list,
/// is answered "not ready" after its 25 s as before, and that the log says, once past 5 s and once
/// at the answer, what the preparation waits on, the bytes and its place in the queue, and the
/// numbers of the tree lists: the bytes held of the budget, the admitted by what they do, and the
/// preparations waiting, each with the age of the oldest. A placed source is not in the numbers.
/// The same `Mount` again within 30 s on the cache's clock adds no line; one 30 s later adds each
/// line again, saying how many were not written meanwhile.
#[tokio::test(start_paused = true)]
async fn a_mount_behind_a_full_budget_of_lists_says_what_it_waits_on_once_for_each_condition() {
    let rig = Rig::with("prov-waits-lists", TreesConfig::default(), node_bounds).await;
    let lines = Lines::default();
    let _log = set_default(LineLog::new(lines.clone(), Level::INFO));
    let clock = &rig.bench.rig.clock;
    let placed = rig.put_list_v2(&tree(0)).await;
    rig.provider
        .prepare(source("js.0", 0), &placed, READ_ONLY)
        .expect("prepared");
    assert_eq!(
        rig.provider.mount(source("js.0", 0)).await,
        Ok(Rig::path_of("js.0", 0))
    );
    until("the placed preparation gives its list back", || {
        preparing(&rig) == 0
    })
    .await;
    let other = rig.put_list_v2(&tree(1)).await;
    let bytes = sidecar_of(&rig.bench.pack, &tree(1).encode_v2().expect("a list")).len();
    let _gate = rig
        .bench
        .rig
        .tamper
        .mid_body
        .hold(&sidecar_key_of(&rig.key));
    rig.provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .expect("prepared");
    until("the first preparation is admitted", || preparing(&rig) == 1).await;
    let full = lists(&rig).held;
    rig.bench
        .store
        .limits()
        .set_budget(Resource::TreeLists, full);
    clock.advance(10_000);
    rig.provider
        .prepare(source("js.2", 0), &other, READ_ONLY)
        .expect("prepared");
    until("the second waits for admission", || lists(&rig).waits == 1).await;
    clock.advance(30_000);

    assert_eq!(rig.provider.mount(source("js.2", 0)).await, not_ready());
    let waits = |wait: u64, read: u64| {
        format!(
            "its preparation waits for the admission of its tree's list of {bytes} bytes, 1 of 1 \
             in the queue, for {wait} s; tree lists: {full} of {full} bytes held, 1 reading a \
             list (the oldest for {read} s); 1 waiting for admission (the oldest for {wait} s)"
        )
    };
    let path = Rig::place_of("js.2", 0);
    let held = format!(
        "tierstore: mount provider: a Mount of {path} waits past 5 s: {}",
        waits(30, 40)
    );
    let answered = format!(
        "tierstore: mount provider: a Mount of {path} is answered not ready after 25 s: {}",
        waits(30, 40)
    );
    assert_eq!(lines.calls(), vec![held.clone(), answered.clone()]);

    clock.advance(29_999);
    assert_eq!(rig.provider.mount(source("js.2", 0)).await, not_ready());
    assert_eq!(lines.calls(), vec![held.clone(), answered.clone()]);

    clock.advance(1);
    assert_eq!(rig.provider.mount(source("js.2", 0)).await, not_ready());
    let more = "; 1 more since the last line";
    let again = vec![
        held,
        answered,
        format!(
            "tierstore: mount provider: a Mount of {path} waits past 5 s: {}{more}",
            waits(60, 70)
        ),
        format!(
            "tierstore: mount provider: a Mount of {path} is answered not ready after 25 s: \
             {}{more}",
            waits(60, 70)
        ),
    ];
    assert_eq!(lines.calls(), again);
}

/// Asserts that a `Mount` held past 5 s while its preparation reads the tree's sidecar says so
/// once, with the age of the read and the bytes of its list held, and is answered the directory
/// once the store answers, with no line of a refusal.
#[tokio::test(start_paused = true)]
async fn a_mount_held_past_a_few_seconds_says_so_and_is_answered_once_the_tree_is_placed() {
    let rig = Rig::with("prov-waits-held", TreesConfig::default(), node_bounds).await;
    let lines = Lines::default();
    let _log = set_default(LineLog::new(lines.clone(), Level::INFO));
    let gate = rig
        .bench
        .rig
        .tamper
        .mid_body
        .hold(&sidecar_key_of(&rig.key));
    rig.provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .expect("prepared");
    until("the preparation is admitted", || preparing(&rig) == 1).await;
    let (held, budget) = (lists(&rig).held, lists(&rig).budget);
    rig.bench.rig.clock.advance(7_000);
    let provider = rig.provider.clone();
    let mount = tokio::spawn(async move { provider.mount(source("js.1", 0)).await });
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_secs(6)).await;
    until("the Mount said what it waits on", || {
        !lines.calls().is_empty()
    })
    .await;
    gate.add_permits(1);
    let answer = mount.await.expect("the Mount");
    assert_eq!(answer, Ok(Rig::path_of("js.1", 0)));
    let path = Rig::place_of("js.1", 0);
    assert_eq!(
        lines.calls(),
        vec![format!(
            "tierstore: mount provider: a Mount of {path} waits past 5 s: its preparation reads \
             the tree's list from the store, for 7 s; tree lists: {held} of {budget} bytes held, \
             1 reading a list (the oldest for 7 s); 0 waiting for admission"
        )]
    );
}

/// Asserts that a `Mount` whose wait is shorter than 5 s says only that it is answered not ready,
/// after its own wait.
#[tokio::test(start_paused = true)]
async fn a_mount_whose_wait_is_shorter_than_a_few_seconds_logs_only_its_answer() {
    let rig = Rig::bounded(
        "prov-waits-short",
        TreesConfig::default(),
        Duration::from_secs(1),
        PREFETCH_QUEUE_BYTES,
    )
    .await;
    let lines = Lines::default();
    let _log = set_default(LineLog::new(lines.clone(), Level::INFO));
    let _gate = rig
        .bench
        .rig
        .tamper
        .mid_body
        .hold(&sidecar_key_of(&rig.key));
    rig.provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .expect("prepared");
    until("the preparation is admitted", || preparing(&rig) == 1).await;
    let (held, budget) = (lists(&rig).held, lists(&rig).budget);
    assert_eq!(rig.provider.mount(source("js.1", 0)).await, not_ready());
    let path = Rig::place_of("js.1", 0);
    assert_eq!(
        lines.calls(),
        vec![format!(
            "tierstore: mount provider: a Mount of {path} is answered not ready after 1 s: its \
             preparation reads the tree's list from the store, for 0 s; tree lists: {held} of \
             {budget} bytes held, 1 reading a list (the oldest for 0 s); 0 waiting for admission"
        )]
    );
}

/// Asserts that a `Mount` refused (its source released while it waited) and a call answered
/// `UNAVAILABLE` (a source not prepared here) are each said once with the reason, each under a
/// condition of its own: the second of the same condition within 30 s adds no line.
#[tokio::test(start_paused = true)]
async fn each_refusal_of_a_mount_is_said_once_for_each_condition_with_its_reason() {
    let rig = Rig::new("prov-waits-refused").await;
    let lines = Lines::default();
    let _log = set_default(LineLog::new(lines.clone(), Level::INFO));
    let not_here = Err(ProviderError::Unavailable(
        "the source is not prepared here".to_owned(),
    ));
    assert_eq!(rig.provider.mount(source("js.9", 0)).await, not_here);
    assert_eq!(rig.provider.mount(source("js.8", 0)).await, not_here);

    let _gate = rig.bench.rig.tamper.hold_key(&sidecar_key_of(&rig.key));
    for run in ["js.1", "js.2"] {
        rig.provider
            .prepare(source(run, 0), &rig.key, READ_ONLY)
            .expect("prepared");
        let provider = rig.provider.clone();
        let mount = tokio::spawn(async move { provider.mount(source(run, 0)).await });
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        rig.provider.release(source(run, 0)).expect("released");
        assert_eq!(
            mount.await.expect("the Mount"),
            Err(ProviderError::Refused("the source was released".to_owned()))
        );
    }
    assert_eq!(
        lines.calls(),
        vec![
            "tierstore: mount provider: a call is answered UNAVAILABLE (not_prepared_here): the \
             source is not prepared here"
                .to_owned(),
            format!(
                "tierstore: mount provider: a Mount of {} is refused: the source was released",
                Rig::place_of("js.1", 0)
            ),
        ]
    );
}
