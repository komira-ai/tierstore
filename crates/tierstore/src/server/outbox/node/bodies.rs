//! The bodies of an outbox's records, read back from their lanes: for a read of a live record,
//! whole or by its window, and for the copier, which sends a put record's body upstream.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{StreamExt as _, stream};
use tokio::sync::mpsc;

use super::Shared;
use crate::outbox_copier::{Bodies, Record};
use crate::server::outbox::lanes::Stored;
use crate::{Error, PartBody, blocking};

/// The body of `stored`, or its window, read on a thread of the wait lane into a queue of two
/// chunks; `hold` is dropped when the read ends.
pub(super) fn read_body<H: Send + 'static>(
    shared: &Shared,
    stored: Stored,
    window: Option<(u64, u64)>,
    hold: Option<H>,
) -> PartBody<'static> {
    let (sender, receiver) = mpsc::channel::<Result<Bytes, Error>>(2);
    let lanes = shared.lanes_now();
    let reading = blocking::spawn_wait(move || {
        let _hold = hold;
        let Some(lanes) = lanes else {
            let gone = Error::Other("outbox: the record's lanes are not open".to_owned());
            let _ = sender.blocking_send(Err(gone));
            return;
        };
        let mut reader = match window {
            Some((first, len)) => lanes.body_window(&stored, first, len),
            None => lanes.body(&stored),
        };
        loop {
            let next = match reader.next_chunk() {
                Ok(Some(chunk)) => Ok(Bytes::from(chunk)),
                Ok(None) => return,
                Err(error) => Err(Error::Other(error.to_string())),
            };
            let failed = next.is_err();
            if sender.blocking_send(next).is_err() || failed {
                return;
            }
        }
    });
    drop(reading);
    stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|item| (item, receiver))
    })
    .boxed()
}

/// Where the copier reads a put record's body back from: its lane.
pub(super) struct LaneBodies(pub(super) Arc<Shared>);

#[async_trait]
impl Bodies for LaneBodies {
    async fn open(&self, record: &Record) -> Result<PartBody<'static>, Error> {
        let stored = self
            .0
            .state()
            .held
            .get(&record.seq.0)
            .map(|held| held.stored);
        let stored = stored
            .ok_or_else(|| Error::Other(format!("outbox: record {} has passed", record.seq.0)))?;
        Ok(read_body::<()>(&self.0, stored, None, None))
    }
}
