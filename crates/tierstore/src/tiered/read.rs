//! The read of one object as one call: the object's meta and a body that is given as it arrives,
//! which is what a hot hit costs, one request to the hot tier.

use std::sync::Arc;

use bytes::Bytes;

use super::mark_reads::Missed;
use super::{Inner, Level, refuse_reserved};
use crate::metrics::{Read, Skipped, Tier};
use crate::{ByteRange, Error, Meta, Opened, ReadBody, Span, Window};
use futures::StreamExt;

impl Inner {
    /// Opens the read of `span` of the object `key` (all of it without one). A key under a
    /// reserved prefix is refused with [`Error::Reserved`] before any tier is asked, as a get is.
    ///
    /// The hot tier is asked once, with [`Backend::open_read`](crate::Backend::open_read), and a
    /// hit is the answer as it comes: its body is the hot tier's own stream, never collected, and
    /// no HEAD is made. Bytes are counted when the read opens, from the window, and not as the
    /// body is read.
    ///
    /// A miss goes to the cold tier. A read of a span is the cold tier's own stream of that span
    /// and asks for no copy-back. A read of the whole object is one read of the cold tier, whose
    /// body is given to the caller as it arrives and, unless the hot tier is at its critical mark
    /// (or the format is not active), followed by an ask for the copy-back on the entry of the key
    /// (see `copy_back.rs`): the cold object is read once, nothing is held whole, and the ask
    /// neither delays nor fails the read. Bytes of the cold read are counted when it opens, from the meta, and a body that
    /// fails later counts an error as well.
    ///
    /// Where markers may be in force (see `mark_reads.rs`) a miss reads the marker of the key in
    /// parallel with the cold open, and a marker that says the key is deleted makes the answer the
    /// hot tier's second read or `NotFound`, whatever the cold tier gave; the ask for the copy-back
    /// is then the creation of a `WANT` marker, not an entry.
    ///
    /// The hot tier's level is looked at only once the cold tier has opened the read, since only a
    /// cold hit has a use for it (to count the skipped copy-back and to decide the ask): a key
    /// that neither tier has costs the two reads and no read of the usage object.
    pub(super) async fn open_object(
        self: &Arc<Self>,
        key: &str,
        span: Option<Span>,
    ) -> Result<Opened, Error> {
        refuse_reserved(key)?;
        match self.hot_open(key, span).await {
            Ok(opened) => {
                self.count_hot_open(&opened);
                return Ok(opened);
            }
            Err(Error::NotFound(_)) => self.counters.miss(Tier::Hot, Read::Get),
            Err(error) => {
                self.counters.error(Tier::Hot, Read::Get);
                return Err(error);
            }
        }
        let cold = move || self.cold_open(key, span);
        let hot_again = move || self.hot_open(key, span);
        let (cold, copy_back) = match self.miss_read(key, cold, hot_again).await? {
            Missed::Hot(opened) => {
                self.count_hot_open(&opened);
                return Ok(opened);
            }
            Missed::Cold { found, copy_back } => (found, copy_back),
        };
        let Opened { meta, window, body } = cold;
        if span.is_some() {
            // A read of a part asks the cold tier for that part alone and asks for no copy-back: a
            // whole read per chunk of a long blob would be quadratic, and the memory of a read is
            // its range.
            self.note_critical().await;
            let served = window.bytes(meta.size) as usize;
            self.counters.hit(Tier::Cold, Read::Get);
            self.counters.bytes_read(Tier::Cold, served);
            self.counters.served(Tier::Cold, served);
            return Ok(Opened {
                meta,
                window,
                body: self.counting_errors(body),
            });
        }
        self.counters.hit(Tier::Cold, Read::Get);
        self.counters.bytes_read(Tier::Cold, meta.size as usize);
        self.counters.served(Tier::Cold, meta.size as usize);
        if !self.note_critical().await {
            self.ask_copy_back_of(copy_back, key, meta.size).await;
        }
        Ok(Opened {
            meta,
            window: Window::Whole,
            body: self.counting_errors(body),
        })
    }

    /// A get of the hot tier, where a stub is a miss ([`Error::NotFound`]). A get gives no
    /// metadata, so a zero-byte answer, or a ranged one the store refused (a range past the end of
    /// a zero-byte stub), is followed by one HEAD where the hot tier may hold stubs.
    pub(super) async fn hot_get(
        &self,
        key: &str,
        range: Option<ByteRange>,
    ) -> Result<Bytes, Error> {
        let read = self.hot.get(key, range).await;
        let stub = |body: &Bytes| (!body.is_empty()).then_some(false);
        self.unstubbed(key, read, stub, range.is_some()).await
    }

    /// A HEAD of the hot tier, where a stub is a miss ([`Error::NotFound`]).
    pub(super) async fn hot_head(&self, key: &str) -> Result<Meta, Error> {
        let read = self.hot.head(key).await;
        self.unstubbed(key, read, |meta| Some(meta.stub.is_some()), false)
            .await
    }

    /// An open read of the hot tier, where a stub is a miss ([`Error::NotFound`]). An answer whose
    /// meta names a stub is one; a zero-byte answer whose meta does not say (a GET's answer
    /// carries no metadata on S3), or a ranged one the store refused, is followed by one HEAD where
    /// the hot tier may hold stubs.
    pub(super) async fn hot_open(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        let read = self.hot.open_read(key, span).await;
        let stub = |opened: &Opened| match (&opened.meta.stub, opened.meta.size) {
            (Some(_), _) => Some(true),
            (None, 0) => None,
            (None, _) => Some(false),
        };
        self.unstubbed(key, read, stub, span.is_some()).await
    }

    /// `read` of `key` from the hot tier, with a stub taken for a miss. `stub` says from what was
    /// read whether it is a stub, if that can be told without a HEAD; `ranged` says the read was
    /// of a range, whose refusal ([`Error::Other`]) may be a range past the end of a stub. A HEAD
    /// is sent only by a proxy with a marks bucket, the only one whose hot tier may hold stubs
    /// (a leader on markers writes them; one whose hot tier stopped writing them keeps those it
    /// wrote), and only for a zero-byte answer or a refused range: an evicted key, or a rare empty
    /// object.
    async fn unstubbed<T>(
        &self,
        key: &str,
        read: Result<T, Error>,
        stub: impl FnOnce(&T) -> Option<bool>,
        ranged: bool,
    ) -> Result<T, Error> {
        let missing = || Error::NotFound(key.to_owned());
        let stubs = self.may_hold_stubs();
        match read {
            Ok(found) => match stub(&found) {
                Some(false) => Ok(found),
                Some(true) => Err(missing()),
                None if !stubs => Ok(found),
                None => match self.hot.head(key).await?.stub {
                    Some(_) => Err(missing()),
                    None => Ok(found),
                },
            },
            Err(error @ Error::Other(_)) if ranged && stubs => match self.hot.head(key).await {
                Ok(meta) if meta.stub.is_some() => Err(missing()),
                _ => Err(error),
            },
            Err(error) => Err(error),
        }
    }

    /// Whether the hot tier may hold stubs: the proxy has a marks bucket.
    pub(super) fn may_hold_stubs(&self) -> bool {
        self.config.marks.is_some()
    }

    /// Counts a read the hot tier opened: a hit, and the bytes of its window.
    fn count_hot_open(&self, opened: &Opened) {
        let served = opened.served() as usize;
        self.counters.hit(Tier::Hot, Read::Get);
        self.counters.bytes_read(Tier::Hot, served);
        self.counters.served(Tier::Hot, served);
    }

    /// Whether the hot tier is at its critical mark, counted as a read for which no copy-back is
    /// asked when it is. It is asked only of a cold read that opened: a read the cold tier does not
    /// have, or fails, has no use for the level, and the level can cost a read of the usage object.
    pub(super) async fn note_critical(&self) -> bool {
        let critical = self.level().await >= Level::Critical;
        if critical {
            self.counters.skipped(Skipped::Critical);
        }
        critical
    }

    /// The body of a cold read, which counts an error of the cold tier each time it ends with one.
    fn counting_errors(self: &Arc<Self>, body: ReadBody) -> ReadBody {
        let inner = Arc::clone(self);
        body.inspect(move |piece| {
            if piece.is_err() {
                inner.counters.error(Tier::Cold, Read::Get);
            }
        })
        .boxed()
    }

    /// The cold tier's open read of `span`, with the counting of a miss or an error that an
    /// object that is not there or a failed call is.
    async fn cold_open(&self, key: &str, span: Option<Span>) -> Result<Opened, Error> {
        match self.cold.open_read(key, span).await {
            Ok(opened) => Ok(opened),
            Err(error @ Error::NotFound(_)) => {
                self.counters.miss(Tier::Cold, Read::Get);
                Err(error)
            }
            Err(error) => {
                self.counters.error(Tier::Cold, Read::Get);
                Err(error)
            }
        }
    }

    pub(super) async fn head_object(&self, key: &str) -> Result<Meta, Error> {
        refuse_reserved(key)?;
        match self.hot_head(key).await {
            Ok(meta) => {
                self.counters.hit(Tier::Hot, Read::Head);
                return Ok(meta);
            }
            Err(Error::NotFound(_)) => self.counters.miss(Tier::Hot, Read::Head),
            Err(error) => {
                self.counters.error(Tier::Hot, Read::Head);
                return Err(error);
            }
        }
        let cold = || self.cold_head(key);
        let hot_again = || self.hot_head(key);
        match self.miss_read(key, cold, hot_again).await? {
            Missed::Hot(meta) => {
                self.counters.hit(Tier::Hot, Read::Head);
                Ok(meta)
            }
            Missed::Cold { found, .. } => Ok(found),
        }
    }

    /// A head of the cold tier, counted as a hit, a miss or an error of it.
    async fn cold_head(&self, key: &str) -> Result<Meta, Error> {
        match self.cold.head(key).await {
            Ok(meta) => {
                self.counters.hit(Tier::Cold, Read::Head);
                Ok(meta)
            }
            Err(error @ Error::NotFound(_)) => {
                self.counters.miss(Tier::Cold, Read::Head);
                Err(error)
            }
            Err(error) => {
                self.counters.error(Tier::Cold, Read::Head);
                Err(error)
            }
        }
    }
}

#[cfg(test)]
#[path = "read_stub_tests.rs"]
mod stub_tests;
