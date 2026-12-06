//! A read of a large object served from the cells of its pack's entry (section 9). A present
//! cell is read at once; the others are ensured at `demand` class a window ahead of the read and
//! waited for. Each cell is checked again after its read (the reader protocol of 5.1), and the
//! cells go out in order. The entry is held while the read runs. A present cell is read into a
//! buffer of the path's pool ([`crate::server::read_buffers`]): the read takes a lane of
//! [`LANE`] buffers at its first read of a cell and keeps it to its end, and each piece it gives
//! holds its buffer until the piece's last bytes are dropped.

use std::sync::Arc;

use bytes::Bytes;
use futures::stream::{self, StreamExt as _};
use tierstore_fetch_api::cell::CellByte;
use tierstore_fetch_api::engine::{PackSpec, WaitOutcome};
use tierstore_fetch_api::entry::Entry;
use tierstore_fetch_api::ids::{ByteRange as PackRange, CellRun, Class, ClientId, Rank};

use super::{AHEAD_CELLS, CELL, CELL_SHIFT, LargeObjects, READ_TRIES, bump};
use crate::server::read_buffers::Lane;
use crate::{Error, ReadBody};

/// The buffers a read holds at once: the piece the S3 front's body holds back until the next comes
/// (`server/reply.rs`), and the next, being read.
pub(super) const LANE: usize = 2;

/// The state of one read.
pub(super) struct Cells {
    large: Arc<LargeObjects>,
    spec: PackSpec,
    client: ClientId,
    /// The next byte to give.
    next: u64,
    /// The end of the read (exclusive).
    end: u64,
    /// The cells before this one are ensured (or before the read).
    ensured: u32,
    /// The cell past the read's last.
    last: u32,
    /// The entry, held by the front's holder, once a wait has found it open.
    entry: Option<Arc<dyn Entry>>,
    /// The read's buffers of the pool, from its first read of a cell to its end.
    lane: Option<Lane>,
}

/// The cell of byte `offset`. An offset inside a pack whose cells the engine counts fits.
fn cell_of(offset: u64) -> u32 {
    u32::try_from(offset >> CELL_SHIFT).unwrap_or(u32::MAX)
}

impl Cells {
    /// The read `start..end` (not empty) of `spec`, for `client`: its first window is ensured now.
    pub fn new(
        large: Arc<LargeObjects>,
        spec: PackSpec,
        (start, end): (u64, u64),
        client: ClientId,
    ) -> Self {
        let first = cell_of(start);
        let mut cells = Self {
            large,
            spec,
            client,
            next: start,
            end,
            ensured: first,
            last: cell_of(end - 1).saturating_add(1),
            entry: None,
            lane: None,
        };
        cells.ensure_ahead(first);
        cells
    }

    /// The read as a body.
    pub fn stream(self) -> ReadBody {
        stream::unfold(self, |mut cells| async move {
            let piece = cells.piece().await?;
            Some((piece, cells))
        })
        .boxed()
    }

    /// Asks the engine for the cells up to [`AHEAD_CELLS`] past `cell` that are not `present`,
    /// once the read is within half a window of the cells it looked at: cells already present
    /// cost the engine nothing (no fill starts for them, and no `LOCATE`).
    fn ensure_ahead(&mut self, cell: u32) {
        if cell.saturating_add(AHEAD_CELLS / 2) < self.ensured {
            return;
        }
        let from = self.ensured.max(cell);
        let to = cell.saturating_add(AHEAD_CELLS).min(self.last);
        self.ensured = self.ensured.max(to);
        let entry = self.entry();
        let present = |c: u32| {
            let state = entry.as_ref().and_then(|entry| entry.state().load(c));
            state.is_some_and(CellByte::servable)
        };
        let mut runs: Vec<CellRun> = Vec::new();
        for c in (from..to).filter(|&c| !present(c)) {
            match runs.last_mut() {
                Some(run) if run.first + run.count == c => run.count += 1,
                _ => runs.push(CellRun { first: c, count: 1 }),
            }
        }
        if !runs.is_empty() {
            let engine = &self.large.parts.engine;
            engine.ensure(&self.spec, &runs, Class::Demand, self.client, Rank(0));
        }
    }

    /// The entry, held by the front's holder from the first time it is found open.
    fn entry(&mut self) -> Option<Arc<dyn Entry>> {
        if self.entry.is_none() {
            let entry = self.large.parts.store.get(&self.spec.id)?;
            entry.hold(self.large.parts.holder);
            self.entry = Some(entry);
        }
        self.entry.clone()
    }

    /// Whether `cell` is `present` in the entry now.
    fn present(&mut self, cell: u32) -> bool {
        self.entry()
            .is_some_and(|entry| entry.state().load(cell).is_some_and(CellByte::servable))
    }

    /// The bytes of `cell` in the pack.
    fn range_of(&self, cell: u32) -> PackRange {
        let offset = u64::from(cell) << CELL_SHIFT;
        PackRange {
            offset,
            len: CELL.min(self.spec.size - offset),
        }
    }

    /// The next piece of the read: the part of one cell it wants, or the error that ends it.
    async fn piece(&mut self) -> Option<Result<Bytes, Error>> {
        if self.next >= self.end {
            return None;
        }
        let cell = cell_of(self.next);
        self.ensure_ahead(cell);
        let range = self.range_of(cell);
        for _ in 0..READ_TRIES {
            // A present cell is read at once; any other is waited for (a `demand` of it).
            if !self.present(cell) {
                let engine = self.large.parts.engine.clone();
                match engine.wait(&self.spec, range, self.client).await {
                    WaitOutcome::Ready => {}
                    WaitOutcome::Eio { cell } => {
                        return Some(Err(self.failed(&format!("cell {cell} failed"))));
                    }
                    WaitOutcome::Lost => return Some(Err(self.failed("the fill is lost"))),
                }
            }
            let Some(bytes) = self.read(cell, range.len).await else {
                continue;
            };
            // Both are inside the cell, whose length is at most 1 MiB.
            let from = (self.next - range.offset) as usize;
            let to = (self.end.min(range.offset + range.len) - range.offset) as usize;
            self.next = range.offset + to as u64;
            return Some(Ok(bytes.slice(from..to)));
        }
        Some(Err(self.failed(&format!(
            "cell {cell} went away {READ_TRIES} times"
        ))))
    }

    /// The bytes of `cell` (`len` of them), if it is `present` before and after they are read;
    /// none if the entry is not open or the cell went away.
    #[expect(
        clippy::expect_used,
        reason = "a blocking task's panic is a bug, passed on"
    )]
    async fn read(&mut self, cell: u32, len: u64) -> Option<Bytes> {
        let entry = self.entry()?;
        let lane = match self.lane.take() {
            Some(lane) => lane,
            None => self.large.buffers.lane(LANE).await,
        };
        let mut buffer = self.lane.insert(lane).take().await;
        let reading = crate::blocking::work(move || {
            let read = entry
                .read_cell_into(cell, buffer.fill(1 << CELL_SHIFT))
                .ok()?;
            buffer.truncate(read);
            let still = entry.state().load(cell).is_some_and(CellByte::servable);
            (still && read as u64 == len).then_some(buffer)
        });
        let buffer = reading.await.expect("a read of a cell does not panic")?;
        Some(buffer.into_bytes())
    }

    /// Ends the read: the book forgets the object, so the next read asks what it is again.
    fn failed(&mut self, what: &str) -> Error {
        self.next = self.end;
        let key = &self.spec.id.key.0;
        self.large.forget(key);
        bump(&self.large.counters.fill_failures);
        Error::Unavailable(format!("{key}: {what}"))
    }
}

impl Drop for Cells {
    fn drop(&mut self) {
        if let Some(entry) = self.entry.take() {
            entry.release(self.large.parts.holder);
        }
    }
}
