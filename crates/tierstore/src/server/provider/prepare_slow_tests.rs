//! A cold read of a tree's L2 sidecar, or of its list, that the store answers slower than
//! `params.fetch_timeout`, with the provider's own bounds (a `Mount` waits [`MOUNT_WAIT`], a read
//! of the store [`DEFAULT_FETCH_TIMEOUT`]) on a paused clock that only the waits of the tests move:
//! the agent asks again while the read goes on, and the tree is placed once the store answers.

use std::time::Duration;

use tierstore_limits::Resource;

use super::testing::{READ_ONLY, Rig, node_bounds, sidecar_key_of, source, unavailable};
use super::{DEFAULT_FETCH_TIMEOUT, MOUNT_WAIT, ProviderError};
use crate::server::local_cache::testing::until;
use crate::server::local_cache::trees::TreesConfig;
use crate::{ListEntry, ListKind, Mode, Op, TreeList};

/// A rig whose provider has the bounds of a node ([`node_bounds`]).
async fn node_rig(name: &str) -> Rig {
    Rig::with(name, TreesConfig::default(), node_bounds).await
}

/// The GETs the upstream has had of `key`.
fn gets(rig: &Rig, key: &str) -> u64 {
    rig.bench.rig.calls_on(Op::Get, key)
}

/// The `Mount`s the agent makes before a read of the store has passed its bound: each waits
/// [`MOUNT_WAIT`], and together they wait past [`DEFAULT_FETCH_TIMEOUT`].
fn mounts_past_the_fetch_timeout() -> u32 {
    let waits = DEFAULT_FETCH_TIMEOUT.as_secs() / MOUNT_WAIT.as_secs() + 1;
    u32::try_from(waits).expect("a few waits")
}

/// The answer of a `Mount` whose tree is not placed within its wait.
fn not_ready() -> Result<std::path::PathBuf, ProviderError> {
    Err(ProviderError::Unavailable("not ready".to_owned()))
}

/// Mounts the source `js.1`/0 as the agent does while its tree is not placed: each `Mount` waits
/// its [`MOUNT_WAIT`] on the paused clock and is "not ready".
async fn not_ready_past_the_fetch_timeout(rig: &Rig) {
    for _ in 0..mounts_past_the_fetch_timeout() {
        assert_eq!(rig.provider.mount(source("js.1", 0)).await, not_ready());
    }
}

// Catches: a sidecar read cut at `params.fetch_timeout` while the store is still answering it, so
// that the next `Mount` reads it again from its first byte and a sidecar slower than the bound is
// never placed within the agent's wait.
/// Asserts that a sidecar whose read the store holds past the fetch timeout (three `Mount`s of
/// 25 s each, 75 s) leaves every `Mount` meanwhile "not ready", that its one read is not given up
/// or made again, and that once the store answers, the next `Mount` answers the tree's directory.
#[tokio::test(start_paused = true)]
async fn a_sidecar_read_slower_than_the_fetch_timeout_is_placed_while_the_agent_asks() {
    let rig = node_rig("prov-slow-sidecar").await;
    let sidecar = sidecar_key_of(&rig.key);
    let gate = rig.bench.rig.tamper.hold_key(&sidecar);
    rig.provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .expect("prepared");
    not_ready_past_the_fetch_timeout(&rig).await;
    assert_eq!(gets(&rig, &sidecar), 1);
    gate.add_permits(1);
    assert_eq!(
        rig.provider.mount(source("js.1", 0)).await,
        Ok(Rig::path_of("js.1", 0))
    );
    assert_eq!(gets(&rig, &sidecar), 1);
    assert_eq!(gets(&rig, &rig.key), 0);
}

// Catches: the same cut on the read of a tree's list for want of a sidecar.
/// Asserts that a tree with no sidecar whose list the store holds past the fetch timeout is "not
/// ready" meanwhile, that its list is read once, and that it is placed once the store answers.
#[tokio::test(start_paused = true)]
async fn a_list_read_slower_than_the_fetch_timeout_for_want_of_a_sidecar_is_placed() {
    let rig = node_rig("prov-slow-list").await;
    let list = TreeList {
        entries: vec![ListEntry {
            path: "zero".to_owned(),
            kind: ListKind::File {
                mode: Mode::new(0o644).expect("a mode"),
                size: 0,
                source: None,
                sha256: None,
            },
        }],
    };
    let key = rig.put_list(&list).await;
    let gate = rig.bench.rig.tamper.hold_key(&key);
    rig.provider
        .prepare(source("js.1", 0), &key, READ_ONLY)
        .expect("prepared");
    not_ready_past_the_fetch_timeout(&rig).await;
    assert_eq!(gets(&rig, &key), 1);
    gate.add_permits(1);
    assert_eq!(
        rig.provider.mount(source("js.1", 0)).await,
        Ok(Rig::path_of("js.1", 0))
    );
    assert_eq!(gets(&rig, &key), 1);
}

/// Asserts that a sidecar read the store holds past the fetch timeout and then fails is the failure
/// of the preparation, named by the sidecar and the store's reason, and that the next `Mount`
/// begins it again, reads the sidecar a second time and answers the directory.
#[tokio::test(start_paused = true)]
async fn a_slow_sidecar_read_the_store_then_fails_is_begun_again_by_the_next_mount() {
    let rig = node_rig("prov-slow-fail").await;
    let sidecar = sidecar_key_of(&rig.key);
    let gate = rig.bench.rig.tamper.hold_key(&sidecar);
    rig.provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .expect("prepared");
    not_ready_past_the_fetch_timeout(&rig).await;
    let tamper = &rig.bench.rig.tamper;
    tamper
        .fail_once
        .store(true, std::sync::atomic::Ordering::SeqCst);
    gate.add_permits(1);
    let failed = rig.provider.mount(source("js.1", 0)).await;
    let failed = unavailable(failed.expect_err("failed"));
    let not_read = format!("the L2 sidecar {sidecar} was not read: ");
    assert!(failed.starts_with(&not_read), "{failed}");
    assert!(
        failed.ends_with("the upstream was told to fail"),
        "{failed}"
    );
    gate.add_permits(1);
    assert_eq!(
        rig.provider.mount(source("js.1", 0)).await,
        Ok(Rig::path_of("js.1", 0))
    );
    assert_eq!(gets(&rig, &sidecar), 2);
}

/// Asserts that the agent giving up on a source whose sidecar's body the store holds (its
/// `Release` after five `Mount`s, past its 120 s) ends the read at once: the bytes of its list are
/// given back to the account of the tree lists and the preparation is no longer counted, nothing
/// is placed, the store had the one GET, and a `Mount` of the source then finds it is not prepared
/// here.
#[tokio::test(start_paused = true)]
async fn a_release_ends_a_sidecar_read_held_past_the_agents_wait() {
    let rig = node_rig("prov-slow-release").await;
    let sidecar = sidecar_key_of(&rig.key);
    let _gate = rig.bench.rig.tamper.mid_body.hold(&sidecar);
    rig.provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .expect("prepared");
    let agents_wait = Duration::from_secs(120);
    let mut waited = Duration::ZERO;
    while waited < agents_wait {
        assert_eq!(rig.provider.mount(source("js.1", 0)).await, not_ready());
        waited += MOUNT_WAIT;
    }
    let shared = &rig.provider.shared;
    let lists = || rig.bench.store.limits().row(Resource::TreeLists).held;
    assert!(lists() > 0);
    assert_eq!(shared.counts.preparing(), 1);
    rig.provider.release(source("js.1", 0)).expect("released");
    until("the read is given up", || {
        lists() == 0 && shared.counts.preparing() == 0
    })
    .await;
    assert!(rig.bench.store.mount_paths().is_empty());
    assert_eq!(
        rig.provider.mount(source("js.1", 0)).await,
        Err(ProviderError::Unavailable(
            super::NOT_PREPARED_HERE.to_owned()
        ))
    );
    assert_eq!(gets(&rig, &sidecar), 1);
}
