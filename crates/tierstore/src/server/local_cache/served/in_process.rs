//! A tree served from the entry store of this process (`docs/design/fetch-cache-serve.md`, 5.6):
//! what the NFS front reads a file of a served tree through, where the mount protocol is not
//! used because the NFS server runs in this process.
//!
//! [`InProcTree::open`] opens the entry of every pack of the tree's L2 list in the read path's
//! in-process store and takes one hold on each for the session's holder (7), as an `open-pack` of
//! the mount protocol does; dropping the tree releases them. The tree is admitted as a whole
//! before (`reserve.rs`): each open of a new entry draws its charge from the pool of the session's
//! holder ([`EntryStore::open_as`]), so no open of the tree is refused part way through, and the
//! drop tells the manager its entries may be unused, which a tree waiting for its turn needs.
//!
//! [`InProcTree::read`] resolves a file
//! to its span of its pack and reads it with [`tierstore_entry::inproc::read`]: the reader
//! protocol of 5.1 against the entry's own counters with the post-read recheck, a wait on the
//! engine (a demand of the cells) while a covered cell is not ready, and a read again after each
//! wait, so a cell evicted between the wait and the read is waited for again. A `bad` cell, or a
//! wait answered `eio`, fails the read with EIO; a wait answered `lost` marks the whole tree lost
//! (4.6): every read of the tree that waits then ends, whatever pack it waits on, and every later
//! read fails, until the tree is dropped.
//!
//! [`EntryStore::open_as`]: tierstore_fetch_api::entry::EntryStore::open_as

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tierstore_entry::inproc::{self, InProcEntry, InProcStore, ReadError};
use tierstore_fetch_api::clock::Clock;
use tierstore_fetch_api::engine::{Engine, PackSpec};
use tierstore_fetch_api::entry::{Entry as _, EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::{ByteRange, ClientId, HolderId};
use tierstore_fetch_api::list::{ListL2 as _, NodeIndex};
use tierstore_fetch_api::page::CELL_SHIFT;
use tierstore_list::{NodeKind, TreeListL2};
use tokio::sync::watch;

use super::spec_of;

/// What [`InProcTree::open`] opens a tree from.
pub(in crate::server) struct TreeParts {
    /// The tree's L2 list.
    pub list: Arc<TreeListL2<Vec<u8>>>,
    /// The read path's entry store.
    pub store: Arc<InProcStore>,
    /// The read path's engine, which the reads wait on.
    pub engine: Arc<dyn Engine>,
    /// The clock the reads touch the groups they read at (the evictor's).
    pub clock: Arc<dyn Clock>,
    /// The holder whose holds keep the tree's packs.
    pub holder: HolderId,
    /// The client the reads wait for: their waits are its demand.
    pub client: ClientId,
}

/// Why a read of a file of an [`InProcTree`] gave no bytes.
#[derive(Debug, thiserror::Error)]
pub(in crate::server) enum ReadFailure {
    /// The node is not a file with bytes in a pack of the tree, or the session reads its tree
    /// through the mount protocol.
    #[error("the node {0:?} is not a file of the tree read in this process")]
    Unreadable(NodeIndex),
    /// The tree is lost (4.6).
    #[error("the tree is lost: no copy of one of its packs could be read")]
    Lost,
    /// The read failed: a `bad` cell, a wait answered `eio`, the data file, or cells that were
    /// gone again after every wait.
    #[error(transparent)]
    Read(ReadError),
}

/// A pack of the tree: its entry, held, and its spec, which the waits name.
struct Held {
    entry: Arc<InProcEntry>,
    spec: PackSpec,
}

/// A tree whose packs' entries this process holds and reads (see the module).
pub(in crate::server) struct InProcTree {
    list: Arc<TreeListL2<Vec<u8>>>,
    packs: Vec<Held>,
    store: Arc<InProcStore>,
    holder: HolderId,
    client: ClientId,
    engine: Arc<dyn Engine>,
    clock: Arc<dyn Clock>,
    lost: AtomicBool,
    lost_tx: watch::Sender<bool>,
    /// Called by the tree's drop once it has told the manager that its entries may be unused:
    /// what a room-making that the note woke on another thread may find from then on.
    #[cfg(test)]
    noted: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl Drop for InProcTree {
    fn drop(&mut self) {
        // Each held pack goes as it is released, so that the tree keeps no reference to an entry
        // when the manager hears of it: one still held would make it look in use to the
        // room-making the note wakes, which would let go of nothing and hear no later note.
        for held in self.packs.drain(..) {
            held.entry.release(self.holder);
        }
        // The entries released may be the room a tree waiting for its turn needs.
        self.store.limits().note_unused();
        #[cfg(test)]
        if let Some(noted) = self.noted.take() {
            noted();
        }
    }
}

impl InProcTree {
    /// Opens the entry of every pack of `parts.list` in `parts.store` on behalf of `parts.holder`
    /// (drawing on its pool, if it has one) and holds it for the holder. Blocking: the store opens
    /// files.
    ///
    /// # Errors
    /// Words naming the first pack (by number) that has no record in the list or whose entry
    /// could not be opened; the packs held before it are released.
    pub(in crate::server) fn open(parts: TreeParts) -> Result<Self, String> {
        let mut tree = Self {
            packs: Vec::with_capacity(parts.list.pack_count() as usize),
            list: parts.list,
            store: parts.store,
            holder: parts.holder,
            client: parts.client,
            engine: parts.engine,
            clock: parts.clock,
            lost: AtomicBool::new(false),
            lost_tx: watch::Sender::new(false),
            #[cfg(test)]
            noted: None,
        };
        for pack in 0..tree.list.pack_count() {
            // Cells of another size than the read path's are refused, as `open-pack` refuses them.
            let spec = tree
                .list
                .pack_record(pack)
                .filter(|record| record.cell_shift == CELL_SHIFT)
                .and_then(|_| spec_of(&tree.list, pack))
                .ok_or_else(|| format!("pack {pack} has no record of 1 MiB cells in the list"))?;
            let entry_spec = EntrySpec {
                pack: spec.id.clone(),
                size: spec.size,
            };
            tree.store
                .open_as(&entry_spec, tree.holder)
                .map_err(|error| format!("pack {pack}: {error}"))?;
            let entry = tree
                .store
                .entry(&spec.id)
                .ok_or_else(|| format!("pack {pack}: the store has no entry of it"))?;
            entry.hold(tree.holder);
            tree.packs.push(Held { entry, spec });
        }
        Ok(tree)
    }

    /// Calls `noted` once the tree's drop has told the manager that its entries may be unused.
    #[cfg(test)]
    pub(in crate::server) fn on_noted(&mut self, noted: impl FnOnce() + Send + Sync + 'static) {
        self.noted = Some(Box::new(noted));
    }

    /// Whether the tree is lost (4.6). A lost tree stays lost until it is dropped.
    pub(in crate::server) fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    /// Resolves once the tree is lost, at once if it already is.
    pub(in crate::server) fn lost(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut lost = self.lost_tx.subscribe();
        async move {
            // The tree holds the sender; a tree dropped before it is lost never resolves this.
            if lost.wait_for(|lost| *lost).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    fn mark_lost(&self) {
        self.lost.store(true, Ordering::SeqCst);
        self.lost_tx.send_replace(true);
    }

    /// Reads at most `size` bytes at `offset` of the file `node`: none at or past its end. If a
    /// covered cell is not `present` when the read begins, `parked` is called (once per read: a
    /// READ answered `NFS3ERR_JUKEBOX` and asked again is a read again), and the read
    /// waits on the engine for the cells and reads again (see the module) until they are, the
    /// tree is lost, or the read fails. Dropping the future cancels nothing of the fill.
    ///
    /// # Errors
    /// [`ReadFailure::Unreadable`] for a node that is not a file of the tree with bytes;
    /// [`ReadFailure::Lost`] once the tree is lost; [`ReadFailure::Read`] for a `bad` cell, a wait
    /// answered `eio`, a failed `pread`, or cells gone again after every wait
    /// ([`inproc::MAX_ROUNDS`]).
    pub(in crate::server) async fn read(
        &self,
        node: NodeIndex,
        offset: u64,
        size: u64,
        parked: impl FnOnce(),
    ) -> Result<Vec<u8>, ReadFailure> {
        if self.is_lost() {
            return Err(ReadFailure::Lost);
        }
        let Some(NodeKind::File {
            pack: Some(pack),
            offset: at,
            size: file_size,
        }) = self.list.node(node).map(|node| node.kind)
        else {
            return Err(ReadFailure::Unreadable(node));
        };
        let len = file_size.saturating_sub(offset).min(size);
        if len == 0 {
            return Ok(Vec::new());
        }
        // Every pack of the list was opened with the tree.
        let held = self
            .packs
            .get(pack as usize)
            .ok_or(ReadFailure::Unreadable(node))?;
        // The list was checked whole at open: a file's span lies inside its pack, so `at + offset`
        // (`offset` below the file's size) fits; `len` is at most the size asked, a READ's count.
        let (start, count) = (at + offset, len as usize);
        let range = ByteRange { offset: start, len };
        if !range
            .cells(CELL_SHIFT)
            .is_some_and(|run| held.entry.state().ready(run))
        {
            parked();
        }
        let read = inproc::read(
            &held.entry,
            &*self.engine,
            &held.spec,
            &*self.clock,
            start,
            count,
            self.client,
        );
        tokio::select! {
            read = read => match read {
                Ok(bytes) => Ok(bytes),
                Err(ReadError::Lost { .. }) => {
                    self.mark_lost();
                    Err(ReadFailure::Lost)
                }
                Err(error) => Err(ReadFailure::Read(error)),
            },
            // Another read of the tree, of any pack, found it lost.
            () = self.lost() => Err(ReadFailure::Lost),
        }
    }
}

#[cfg(test)]
#[path = "in_process_tests.rs"]
mod tests;
