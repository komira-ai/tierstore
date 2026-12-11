//! [`Tree`]: an image and its packs; the reader protocol of 5.1, parked waits and the lost path.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tierstore_fetch_api::clock::Clock;
use tierstore_fetch_api::engine::WaitOutcome;
use tierstore_fetch_api::entry::EntryStore;
use tierstore_fetch_api::ids::{ByteRange, CellRun, ClientId, TreeRef};
use tierstore_fetch_api::list::NodeIndex;
use tierstore_fetch_api::page::{CELL_SHIFT, epoch_of, groups_of};
use tierstore_metrics::FirstTouch;
use tierstore_metrics::labels::Ready;
use tierstore_mount_client::{Attempt, OpenSpec, Pack, PackClient, PackView};
use tokio::sync::watch;

use crate::error::TreeError;
use crate::image::{Image, NodeKind};
use crate::read::{ReadFailure, ReadStep, Stage, Staged, Wait, Waited};

/// What a tree is opened as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeConfig {
    /// The tree's reference, which `open-pack` names.
    pub tree: TreeRef,
    /// The client the mount serves: the waits it sends are this client's demand.
    pub client: ClientId,
}

/// Where a tree counts its first touches into the registry (6.1, 17.3), beside its own
/// [`TreeStats`]: each first read of a cell in `first_touch_total{ready}`, and the time from the
/// provider's Prepare of the tree to its first served read in `first_read_seconds`, once.
#[derive(Clone)]
pub struct TouchMetrics {
    /// The families counted into.
    pub families: Arc<FirstTouch>,
    /// The injected clock the first served read is stamped on.
    pub clock: Arc<dyn Clock>,
    /// When the provider took the Prepare of the tree, on `clock`, in milliseconds.
    pub prepared_ms: u64,
}

impl fmt::Debug for TouchMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TouchMetrics")
            .field("prepared_ms", &self.prepared_ms)
            .finish_non_exhaustive()
    }
}

/// Where a tree stamps the recency of the reads it serves (7): the entry store that serves its
/// packs, and the injected clock.
///
/// A served read stamps every 16-cell group it covered with the clock's time
/// ([`Entry::touch`](tierstore_fetch_api::entry::Entry::touch): the group's touch epoch and the
/// entry's last use), which the evictor orders by. The stamp is written through the store's entry,
/// which holds the state page's writable mapping; the mount maps the page read-only and only reads
/// it, to skip a group whose epoch is already the clock's second or later. So a read costs at most
/// one stamp per group per second, and none on a group read in the same second before, counted in
/// [`TreeStats::stamped`].
#[derive(Clone)]
pub struct Recency {
    /// The store whose entries serve the tree's packs: the mount protocol server's own.
    pub entries: Arc<dyn EntryStore>,
    /// The injected clock a read is stamped on.
    pub clock: Arc<dyn Clock>,
}

impl fmt::Debug for Recency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Recency").finish_non_exhaustive()
    }
}

/// The counts of a tree since it was opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TreeStats {
    /// Reads served (committed), empty reads not counted.
    pub served: u64,
    /// Reads that found a covered cell not `present` and parked.
    pub parked: u64,
    /// Reads whose post-read recheck found a covered cell changed: their bytes were discarded and
    /// the read parked (also counted in `parked`).
    pub recheck_discarded: u64,
    /// Waits sent on the mount protocol.
    pub waits: u64,
    /// Waits not answered yet.
    pub waiting: u64,
    /// First reads of a cell in this tree's session that found it `present`
    /// (`first_touch_total{ready="yes"}`, 6.1).
    pub first_touch_ready: u64,
    /// First reads of a cell that found it not `present` (`first_touch_total{ready="no"}`).
    pub first_touch_unready: u64,
    /// Groups a served read stamped with the clock's time ([`Recency`]): at most one per group per
    /// second, the writes recency adds to the read path.
    pub stamped: u64,
    /// Whether the tree is lost.
    pub lost: bool,
}

#[derive(Debug, Default)]
struct Counts {
    served: AtomicU64,
    parked: AtomicU64,
    recheck_discarded: AtomicU64,
    waits: AtomicU64,
    waiting: AtomicU64,
    first_touch_ready: AtomicU64,
    first_touch_unready: AtomicU64,
    stamped: AtomicU64,
}

/// A pack of the tree, opened, and which of its cells this session has read.
#[derive(Debug)]
struct Slot {
    pack: Arc<Pack>,
    touched: Box<[AtomicU64]>,
}

/// Lowers [`Counts::waiting`] when a wait ends, answered or dropped.
struct Waiting<'a>(&'a AtomicU64);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A tree mounted for one client: its image, its packs open through the mount protocol (a hold on
/// each for the mount's session, 7), and whether it is lost.
///
/// Dropping it is the mount's release of the tree; the holds go with the mount client's
/// [`release`](PackClient::release) or its process (the lifeline).
#[derive(Debug)]
pub struct Tree {
    image: Image,
    slots: Box<[Slot]>,
    client: ClientId,
    lost: AtomicBool,
    lost_tx: watch::Sender<bool>,
    counts: Counts,
    touches: Option<TouchMetrics>,
    recency: Option<Recency>,
    /// Set by the first served read, which `first_read_seconds` samples.
    first_read: AtomicBool,
}

impl Tree {
    /// Opens `image` for `config.client`: sends `open-pack` for every pack of the tree at once and
    /// waits for them all.
    ///
    /// # Errors
    ///
    /// [`TreeError::Open`] with the first pack (by number) the mount client could not open.
    pub async fn open(
        image: Image,
        client: &PackClient,
        config: TreeConfig,
    ) -> Result<Self, TreeError> {
        let tickets = image.packs().iter().enumerate().map(|(index, pack)| {
            client.open(OpenSpec {
                tree: config.tree.clone(),
                index: index as u32,
                pack: pack.id.clone(),
                size: pack.size,
            })
        });
        let opened = futures::future::join_all(tickets).await;
        let mut slots = Vec::with_capacity(opened.len());
        for (index, result) in opened.into_iter().enumerate() {
            let pack = result.map_err(|source| TreeError::Open {
                pack: index as u32,
                source,
            })?;
            let words = u64::from(pack.layout().cell_count).div_ceil(64);
            slots.push(Slot {
                pack,
                touched: (0..words).map(|_| AtomicU64::new(0)).collect(),
            });
        }
        Ok(Self {
            image,
            slots: slots.into_boxed_slice(),
            client: config.client,
            lost: AtomicBool::new(false),
            lost_tx: watch::Sender::new(false),
            counts: Counts::default(),
            touches: None,
            recency: None,
            first_read: AtomicBool::new(false),
        })
    }

    /// The tree, counting its first touches into `touches` too from now on.
    #[must_use]
    pub fn with_touch_metrics(mut self, touches: TouchMetrics) -> Self {
        self.touches = Some(touches);
        self
    }

    /// The tree, stamping the recency of the reads it serves through `recency` from now on.
    #[must_use]
    pub fn with_recency(mut self, recency: Recency) -> Self {
        self.recency = Some(recency);
        self
    }

    /// The tree's image: its entries, names and link targets.
    #[must_use]
    pub const fn image(&self) -> &Image {
        &self.image
    }

    /// Whether the tree is lost (4.6). A lost tree stays lost until it is dropped.
    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    /// Resolves once the tree is lost, at once if it already is.
    pub async fn lost(&self) {
        let mut rx = self.lost_tx.subscribe();
        // The sender lives as long as `self`, so the wait ends only when the value is true.
        let _ = rx.wait_for(|lost| *lost).await;
    }

    fn mark_lost(&self) {
        self.lost.store(true, Ordering::SeqCst);
        self.lost_tx.send_replace(true);
    }

    /// The counts since the tree was opened.
    #[must_use]
    pub fn stats(&self) -> TreeStats {
        let c = &self.counts;
        TreeStats {
            served: c.served.load(Ordering::Relaxed),
            parked: c.parked.load(Ordering::Relaxed),
            recheck_discarded: c.recheck_discarded.load(Ordering::Relaxed),
            waits: c.waits.load(Ordering::Relaxed),
            waiting: c.waiting.load(Ordering::Relaxed),
            first_touch_ready: c.first_touch_ready.load(Ordering::Relaxed),
            first_touch_unready: c.first_touch_unready.load(Ordering::Relaxed),
            stamped: c.stamped.load(Ordering::Relaxed),
            lost: self.is_lost(),
        }
    }

    /// Counts the first read of each cell of `range` in this session, as `present` or not.
    fn touch(&self, slot: &Slot, range: ByteRange, ready: bool) {
        let Some(cells) = range.cells(CELL_SHIFT) else {
            return;
        };
        let count = if ready {
            &self.counts.first_touch_ready
        } else {
            &self.counts.first_touch_unready
        };
        let mut firsts = 0;
        for cell in cells.cells() {
            let bit = 1u64 << (cell % 64);
            let first = slot
                .touched
                .get((cell / 64) as usize)
                .is_some_and(|word| word.fetch_or(bit, Ordering::Relaxed) & bit == 0);
            firsts += u64::from(first);
        }
        count.fetch_add(firsts, Ordering::Relaxed);
        if let Some(touches) = &self.touches {
            let label = if ready { Ready::Yes } else { Ready::No };
            touches.families.first_touch_total.add(label, firsts);
        }
    }

    /// Stamps the recency of a served read of `range` of `slot`'s pack, whose cells were checked in
    /// `view` ([`Recency`]): every group the range covers whose epoch the page shows before the
    /// clock's second, through the store's entry of the pack. Nothing if the tree has no recency or
    /// the store has no entry of the pack.
    fn stamp(&self, slot: &Slot, view: &PackView, range: ByteRange) {
        let Some(recency) = &self.recency else {
            return;
        };
        let now_ms = recency.clock.now_ms();
        let epoch = epoch_of(now_ms);
        // A group past the page is never stale (the range is inside the pack the page is of).
        let mut stale = range
            .cells(CELL_SHIFT)
            .and_then(groups_of)
            .into_iter()
            .flat_map(CellRun::cells)
            .filter(|group| view.epoch(*group).unwrap_or(epoch) < epoch)
            .peekable();
        if stale.peek().is_none() {
            return;
        }
        let Some(entry) = recency.entries.get(slot.pack.id()) else {
            return;
        };
        for group in stale {
            entry.touch(now_ms, group);
            self.counts.stamped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Samples `first_read_seconds` at the tree's first served read: the clock's time since the
    /// provider's Prepare (0 if the clock reads earlier).
    fn served(&self) {
        let Some(touches) = &self.touches else {
            return;
        };
        if self.first_read.swap(true, Ordering::Relaxed) {
            return;
        }
        let ms = touches.clock.now_ms().saturating_sub(touches.prepared_ms);
        touches.families.first_read_seconds.observe_ms((), ms);
    }

    /// Reads `size` bytes at `offset` of file `file` into `stage`, by the reader protocol of 5.1:
    ///
    /// 1. raise the reader counter of every 16-cell group the range covers (`SeqCst`);
    /// 2. load every covered cell's state (`SeqCst`): a `bad` cell fails the read, any other
    ///    state but `present` lowers the counters and parks it;
    /// 3. the stage reads the bytes from the pack's data descriptor;
    /// 4. the post-read recheck loads every covered cell again: if one is no longer `present`,
    ///    the bytes are discarded unserved, the counters lowered, and the read parks;
    /// 5. the bytes are committed, the recency of every covered group stamped ([`Recency`]), then
    ///    the counters lowered.
    ///
    /// A read at or past the end of the file is [`ReadStep::Empty`]; a read past it is cut to it.
    /// Runs inline with no wait and no lock of its own: on a FUSE reader thread, the stage's `pread`
    /// or `splice` of `present` cells is the only I/O. A tree with a [`Recency`] also looks the
    /// pack's entry up in the store (which may lock the store's map) on a read that covers a group
    /// not stamped this second, and writes its stamps.
    pub fn read<S: Stage>(&self, file: NodeIndex, offset: u64, size: u32, stage: S) -> ReadStep<S> {
        if self.is_lost() {
            return ReadStep::Failed(stage, ReadFailure::Lost);
        }
        let Some(node) = self.image.node(file) else {
            return ReadStep::Failed(stage, ReadFailure::NotFound);
        };
        let NodeKind::File {
            pack,
            offset: at,
            size: file_size,
        } = node.kind
        else {
            return ReadStep::Failed(stage, ReadFailure::NotAFile);
        };
        let len = file_size.saturating_sub(offset).min(u64::from(size));
        // A file of size 0 has no pack; any other has one the open checked.
        let (Some(pack), true) = (pack, len > 0) else {
            return ReadStep::Empty(stage);
        };
        let Some(slot) = self.slots.get(pack as usize) else {
            return ReadStep::Failed(stage, ReadFailure::NotFound);
        };
        // The open checked `at + file_size` against the pack; a record changed since may not fit.
        // `offset` is below `file_size` (`len > 0`), so `at + offset` fits when that does.
        let Some(span_end) = at.checked_add(file_size) else {
            return ReadStep::Failed(stage, ReadFailure::NotFound);
        };
        let range = ByteRange {
            offset: at + offset,
            len,
        };
        let wait = Wait {
            pack,
            range,
            span_end,
        };
        if let Some(error) = slot.pack.broken() {
            return ReadStep::Failed(stage, ReadFailure::Broken(error.clone()));
        }
        let guard = match slot.pack.begin_read(range) {
            Attempt::Ready(guard) => guard,
            Attempt::NotReady { bad } => {
                self.touch(slot, range, false);
                return match bad {
                    Some(cell) => ReadStep::Failed(stage, ReadFailure::Bad { cell }),
                    None => {
                        self.counts.parked.fetch_add(1, Ordering::Relaxed);
                        ReadStep::Park(stage, wait)
                    }
                };
            }
        };
        self.touch(slot, range, true);
        // `len` is at most `size`, a u32.
        let staged = match stage.fill(guard.view().data(), range.offset, len as usize) {
            Ok(staged) => staged,
            Err(error) => return ReadStep::FillFailed(error),
        };
        if guard.recheck() {
            let committed = staged.commit();
            self.stamp(slot, guard.view(), range);
            drop(guard);
            self.counts.served.fetch_add(1, Ordering::Relaxed);
            self.served();
            ReadStep::Served(committed)
        } else {
            let stage = staged.discard();
            drop(guard);
            self.counts
                .recheck_discarded
                .fetch_add(1, Ordering::Relaxed);
            self.counts.parked.fetch_add(1, Ordering::Relaxed);
            ReadStep::Park(stage, wait)
        }
    }

    /// Waits for what a parked read needs: sends `wait` for the read's range on the mount
    /// protocol (coalesced by the client with other waits of its 8-cell window, re-sent across
    /// reconnects) and waits for its answer or for the tree to be lost, whichever is first.
    ///
    /// A `lost` answer marks the tree lost, which ends every other parked wait of the tree with
    /// [`Waited::Lost`] too, whatever pack it waits on. The future may be dropped (an
    /// INTERRUPT): the server's wait is left to finish on its own.
    pub async fn wait(&self, wait: &Wait) -> Waited {
        if self.is_lost() {
            return Waited::Lost;
        }
        let Some(slot) = self.slots.get(wait.pack as usize) else {
            return Waited::Lost;
        };
        self.counts.waits.fetch_add(1, Ordering::Relaxed);
        self.counts.waiting.fetch_add(1, Ordering::Relaxed);
        let _waiting = Waiting(&self.counts.waiting);
        let ticket = slot.pack.wait(wait.range, wait.span_end, self.client);
        let answer = tokio::select! {
            answer = ticket => answer,
            () = self.lost() => return Waited::Lost,
        };
        match answer {
            Ok(WaitOutcome::Ready) => Waited::Retry,
            Ok(WaitOutcome::Eio { cell }) => Waited::Eio { cell },
            Ok(WaitOutcome::Lost) => {
                self.mark_lost();
                Waited::Lost
            }
            Err(error) => Waited::Broken(error),
        }
    }
}
