//! The tree of the update check: a small tree made for the purpose, which the update hook's
//! `verify` has the node's mount provider prepare, mount and release, as jobscheduler's agent does
//! for a job, and whose every file it reads back through the mount (`update_hook/mount_check.rs`).
//!
//! The tree is stored as a client writes a tree today: [`WITH_SIDECAR`] has its version 2 list at
//! `<prefix>l/<id>` and its L2 sidecar at `<prefix>l2/<id>`, under the node's folder of the
//! objects named by their hash (`[content_addressed] prefix`, `cas/` by default;
//! [`CheckTree::key_in`]). The provider places it from its sidecar and serves it from the read
//! path, so a release that refuses such a tree fails the check. (A tree with no sidecar is
//! refused, so the check has none: it was the second tree of the check while a tree without a
//! sidecar was placed from its list.) Its files lie in one pack, [`pack`], at [`pack_key`]: a key
//! the list names in its bytes, so the same under every folder, and an ordinary object (no key
//! under `<prefix>l/` is the pack's), which only the check's own upstream answers.
//!
//! The objects are this module's, never the upstream's: [`CheckUpstream`] answers the reads of
//! exactly their keys from memory, and hands every other call to the upstream unchanged; on a node
//! with a read path, which locates a key the cache does not hold with a client of the cold store
//! of its own and serves the tree placed from its manifest from it, [`CheckObjects`] answers the
//! same keys the same way, in front of that client. So the check reads nothing from the network
//! and writes nothing to the store. The list and the sidecar are kept as the bytes the writers
//! made (`check/*.list`, `check/*.l2`); a test makes them again with the writers of today
//! (`TreeList::encode_v2`, `tierstore_list::sidecar_from_v2`) and compares.
//!
//! The check's sources are [`AGENT`]'s, a name no agent of jobscheduler has (an agent is named by
//! its host's id), so a check never touches a job's sources, and nothing sweeps them.

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use crate::server::update_hook::TreeNode;
use crate::{ContentAddressed, TreeDigest};

#[path = "check_objects.rs"]
mod objects;
#[path = "check_upstream.rs"]
mod upstream;

pub(in crate::server) use objects::CheckObjects;
pub(in crate::server) use upstream::CheckUpstream;

/// The agent of the check's sources.
pub(in crate::server) const AGENT: &str = "tierstore-verify";

/// The run of the check's sources.
pub(in crate::server) const RUN: &str = "js.tierstore-verify";

/// The first part of the key of the check's pack, before the hex of its SHA-256: the key the
/// check's lists name, in their bytes, whatever the node's folder of the objects named by their
/// hash is.
pub(in crate::server) const PACK_PREFIX: &str = "cas/check/";

/// The bytes of the executable file of the tree.
const TOOL: &[u8] = b"#!/bin/sh\n# tierstore update check: read back through the mount\nexit 0\n";

/// The bytes of the plain file of the tree.
const DATA: &[u8] = b"tierstore update check: the bytes of a file the provider placed\n";

/// The bytes of `variant` in the tree.
const FROM_SIDECAR: &[u8] = b"placed from its L2 sidecar\n";

/// The bytes of the file of the check's second tree, which was placed from its list. No tree names
/// them now; they stay in the pack, so that its bytes, its key and the stored lists are the ones
/// every release made.
const RETIRED: &[u8] = b"placed from its tree list\n";

/// The files of the pack, in its order.
const BLOBS: [&[u8]; 4] = [TOOL, DATA, FROM_SIDECAR, RETIRED];

/// One tree of the check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) struct CheckTree {
    /// What it is, for the details: `with its L2 sidecar`.
    pub form: &'static str,
    /// Its source's place among the check's sources.
    pub index: u32,
    /// The bytes of its version 2 list.
    pub list: &'static [u8],
    /// The bytes of its L2 sidecar.
    pub sidecar: &'static [u8],
    /// The bytes of its file `variant`.
    variant: &'static [u8],
}

/// The tree with its L2 sidecar.
pub(in crate::server) const WITH_SIDECAR: CheckTree = CheckTree {
    form: "with its L2 sidecar",
    index: 0,
    list: include_bytes!("check/with_sidecar.list"),
    sidecar: include_bytes!("check/with_sidecar.l2"),
    variant: FROM_SIDECAR,
};

/// The trees of the check, in the order the check takes them.
pub(in crate::server) const TREES: [CheckTree; 1] = [WITH_SIDECAR];

impl CheckTree {
    /// The key of its list under the folder `content`, `<prefix>l/<id>`: the ref a `Prepare`
    /// names.
    pub(in crate::server) fn key_in(&self, content: &ContentAddressed) -> String {
        content.manifest_key(self.list)
    }

    /// The key of its L2 sidecar under the folder `content`, `<prefix>l2/<id>`.
    pub(in crate::server) fn sidecar_key_in(&self, content: &ContentAddressed) -> String {
        content.cell_index_key(&TreeDigest::of(self.list))
    }

    /// The key of its list under the default folder, `cas/l/<id>`.
    #[cfg(test)]
    pub(in crate::server) fn key(&self) -> String {
        self.key_in(&ContentAddressed::default())
    }

    /// The key of its L2 sidecar under the default folder, `cas/l2/<id>`.
    #[cfg(test)]
    pub(in crate::server) fn sidecar_key(&self) -> String {
        self.sidecar_key_in(&ContentAddressed::default())
    }

    /// Every path of the tree below its directory, with what it is: the files with their bytes,
    /// the directories (those the list names and those its paths imply) and the link.
    pub(in crate::server) fn nodes(&self) -> BTreeMap<String, TreeNode> {
        let mut nodes = BTreeMap::new();
        for dir in ["bin", "data", "data/dir"] {
            nodes.insert(dir.to_owned(), TreeNode::Dir);
        }
        nodes.insert("bin/tool".to_owned(), TreeNode::File(TOOL.to_vec()));
        nodes.insert("data/one".to_owned(), TreeNode::File(DATA.to_vec()));
        nodes.insert("data/empty".to_owned(), TreeNode::File(Vec::new()));
        nodes.insert("tool".to_owned(), TreeNode::Link("bin/tool".to_owned()));
        nodes.insert("variant".to_owned(), TreeNode::File(self.variant.to_vec()));
        nodes
    }
}

/// The bytes of the pack the tree's files lie in.
pub(in crate::server) fn pack() -> Vec<u8> {
    BLOBS.concat()
}

/// The key of the pack: [`PACK_PREFIX`] and the hex of its SHA-256.
pub(in crate::server) fn pack_key() -> String {
    format!("{PACK_PREFIX}{}", hex::encode(Sha256::digest(pack())))
}
