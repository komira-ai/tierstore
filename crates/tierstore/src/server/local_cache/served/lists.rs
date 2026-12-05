//! The lists of the trees served, which the mount protocol server opens a tree's packs by.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tierstore_fetch_api::ids::TreeRef;
use tierstore_fetch_api::list::ListL2;
use tierstore_list::TreeListL2;
use tierstore_mount_server::{TreeError, Trees};

use super::lock;

/// The L2 list of every tree a source holds, by the reference the tree is opened under.
#[derive(Default)]
pub(super) struct Lists {
    lists: Mutex<BTreeMap<TreeRef, Arc<TreeListL2<Vec<u8>>>>>,
}

impl Lists {
    /// Knows `list` as the list of `tree`.
    pub(super) fn add(&self, tree: TreeRef, list: Arc<TreeListL2<Vec<u8>>>) {
        lock(&self.lists).insert(tree, list);
    }

    /// Forgets the list of `tree`.
    pub(super) fn remove(&self, tree: &TreeRef) {
        lock(&self.lists).remove(tree);
    }
}

#[async_trait::async_trait]
impl Trees for Lists {
    async fn list(&self, tree: &TreeRef) -> Result<Arc<dyn ListL2>, TreeError> {
        let list = lock(&self.lists).get(tree).cloned();
        list.map(|list| list as Arc<dyn ListL2>)
            .ok_or_else(|| TreeError::Unknown(tree.clone()))
    }
}
