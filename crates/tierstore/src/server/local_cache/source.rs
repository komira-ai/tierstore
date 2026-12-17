//! What the cache says of the objects it keeps to the callers that are not the S3 front's reads:
//! the status that stands for a failure of the upstream ([`status_of`]), the name an object of the
//! upstream is kept under for the S3 front ([`Inner::served_name`]), whether an object is in the
//! cache ([`Inner::present`]), and the mode of the cache ([`LocalCache::watch_mode`]).
//!
//! An entry of origin `span`, a blob cut out of a larger object, is not served as an object; this
//! release writes none, and reads those an earlier release wrote.

use std::sync::Arc;

use tokio::sync::watch;

use crate::Error;

use super::layout::{Name, Origin, data_path};
use super::loaded::Checked;
use super::scrub::identity;
use super::{Inner, LocalCache, Mode, locked};

/// The HTTP status that stands for `error` of the upstream.
pub(super) fn status_of(error: &Error) -> u16 {
    match error {
        Error::NotFound(_) => 404,
        Error::Reserved(_) | Error::Denied(_) => 403,
        Error::InvalidKey(_) | Error::InvalidSegment(_) => 400,
        Error::Unsupported(_) => 501,
        Error::Unavailable(_) | Error::SlowDown(_) => 503,
        _ => 500,
    }
}

impl Inner {
    /// The on-disk name of `key` as the S3 front serves it: none if the cache does not keep the
    /// key, or if the entry of that name is a `span` cut out of a pack, which is no object of the
    /// upstream (the client decides by an object's presence whether it has to be written, so a
    /// blob that is only a span must not look written). The read goes to the upstream instead.
    pub(super) fn served_name(&self, key: &str) -> Option<Name> {
        let span = |name: &Name| {
            let index = locked(&self.index);
            index
                .get(&name.hex)
                .is_some_and(|entry| entry.origin == Origin::Span)
        };
        self.cacheable(key).filter(|name| !span(name))
    }

    /// Whether the object is in the cache, counted as used. An entry whose file is not there (an
    /// eviction removed it while a fill linked it) or is not the size recorded for it (a power cut
    /// left it short) is dropped, so that the fill makes it again: only while no fill of the name
    /// runs and the name is still the file that was found (or still none), so that an object a
    /// fill put again since the size was read is kept (see `drop_if_unchanged`).
    pub(super) async fn present(self: &Arc<Self>, name: &Name) -> bool {
        // An entry loaded from the saved index is checked at its first use (`loaded`).
        if self.check_loaded_name(name).await == Checked::Bad {
            return false;
        }
        let Some(size) = locked(&self.index).get(&name.hex).map(|entry| entry.size) else {
            return false;
        };
        // The size of the file is the size recorded when it was kept: the filesystem process
        // opens the file as it is, so a file a power cut left short must not be answered `ok`.
        // The file is held open until the drop has looked at the name again, so that its inode
        // number cannot have been given to a file put on the name meanwhile.
        let path = data_path(&self.config.path, &name.hex);
        #[cfg(test)]
        let busy = crate::blocking::busy::Busy::start();
        let found = match tokio::fs::File::open(&path).await {
            Ok(file) => file.metadata().await.map(|meta| (file, meta)),
            Err(error) => Err(error),
        };
        #[cfg(test)]
        drop(busy);
        let lost = match &found {
            Ok((_, meta)) if meta.len() == size => None,
            Ok((_, meta)) => Some(Some(identity(meta))),
            Err(_) => Some(None),
        };
        if let Some(found_identity) = lost {
            #[cfg(test)]
            self.trace_before_lost_drop();
            let _ = self.drop_if_unchanged(&name.hex, found_identity);
            drop(found);
            return false;
        }
        let _ = locked(&self.index).used(&name.hex, self.clock.now());
        true
    }
}

impl LocalCache {
    /// The mode of the cache now, and each time it changes: the put ingest serves while the cache
    /// is read-write and only then; the mount provider's socket as
    /// [`LocalCache::provider_socket`] says.
    pub(in crate::server) fn watch_mode(&self) -> watch::Receiver<Mode> {
        self.inner.hold.subscribe()
    }

    /// The receivers [`LocalCache::watch_mode`] made that are not dropped: for a test that waits
    /// for a request to watch the mode.
    #[cfg(test)]
    pub(in crate::server) fn mode_watchers(&self) -> usize {
        self.inner.hold.watchers()
    }
}
