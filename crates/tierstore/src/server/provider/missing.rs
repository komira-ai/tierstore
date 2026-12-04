//! The trees this process placed from their list `<prefix>l/<id>` because the store had no L2
//! sidecar of them: a preparation of one of them again reads its list at once, and asks for no
//! sidecar.
//!
//! The sidecar `<prefix>l2/<id>` is named by the tree's id, so a read of it either finds the one
//! object the id names or none; the cache keeps one it found like any object under `cas/`, and a
//! preparation of the same tree reads it from the node's disk. A sidecar that was not there leaves
//! no object to keep: this remembers the tree once it is placed from its list, so the preparation
//! again of it (another attempt of the job, or another job of the same tree) asks the store
//! nothing that it answered before. A tree whose list was then not read or refused is not
//! remembered, and its next preparation asks for the sidecar again. A 404 the store gave in error
//! (a store that lost track of its objects for a while) is remembered too, and costs only the
//! sidecar's speed for that tree on this node, never the tree. A sidecar written after it was asked for is not read on this
//! node until the tree is forgotten here: the tree is placed from its list, the same tree, as the
//! release before the sidecar placed every tree. The bound is [`MOST_MISSING`] trees: past it,
//! the tree remembered longest ago is forgotten first. Nothing is kept across a restart.
//!
//! This holds while a tree with no sidecar is placed from its list
//! (`docs/design/fetch-cache-serve.md`, 3.5): a release that refuses such a tree must ask for the
//! sidecar again first, since the CAS service writes it on that refusal.

use std::collections::{BTreeSet, VecDeque};
use std::sync::Mutex;

use crate::TreeDigest;

/// The most trees remembered with no sidecar.
pub(super) const MOST_MISSING: usize = 4096;

/// The trees remembered, oldest first, and the same as a set.
#[derive(Debug, Default)]
struct State {
    order: VecDeque<[u8; 32]>,
    held: BTreeSet<[u8; 32]>,
}

/// The trees with no sidecar, at most `most`.
#[derive(Debug)]
pub(super) struct Missing {
    most: usize,
    state: Mutex<State>,
}

impl Missing {
    /// Remembers at most `most` trees.
    pub(super) fn new(most: usize) -> Self {
        Self {
            most,
            state: Mutex::default(),
        }
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the store had no sidecar of `tree` when this process last asked.
    pub(super) fn knows(&self, tree: &TreeDigest) -> bool {
        self.locked().held.contains(tree.as_bytes())
    }

    /// The store has no sidecar of `tree`: remembered, and the tree remembered longest ago
    /// forgotten if that makes more than the bound.
    pub(super) fn remember(&self, tree: &TreeDigest) {
        let mut state = self.locked();
        let State { order, held } = &mut *state;
        if !held.insert(*tree.as_bytes()) {
            return;
        }
        order.push_back(*tree.as_bytes());
        let over = order.len().saturating_sub(self.most);
        for oldest in order.drain(..over) {
            held.remove(&oldest);
        }
    }
}
