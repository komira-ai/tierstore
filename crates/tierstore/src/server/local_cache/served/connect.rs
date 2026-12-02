//! How a tree's mount client reaches the mount protocol server of this process: a socket pair,
//! whose other end the server serves on its runtime, and the counter memfds the server maps.

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream as StdStream;
use std::sync::Arc;

use tierstore_entry::MemfdCounters;
use tierstore_fetch_api::entry::{EntryError, HolderCounters};
use tierstore_fetch_api::ids::HolderId;
use tierstore_mount_client::Connector;
use tierstore_mount_server::{CounterMapper, MountServer};
use tokio::net::UnixStream;

/// A connection to `server`, served on `runtime`.
pub(super) struct InProcess {
    pub runtime: tokio::runtime::Handle,
    pub server: MountServer,
}

#[async_trait::async_trait]
impl Connector for InProcess {
    async fn connect(&self) -> std::io::Result<UnixStream> {
        let (mine, theirs) = StdStream::pair()?;
        mine.set_nonblocking(true)?;
        theirs.set_nonblocking(true)?;
        let server = self.server.clone();
        // The server's end is made a tokio stream on its own runtime.
        self.runtime.spawn(async move {
            match UnixStream::from_std(theirs) {
                Ok(stream) => server.serve_connection(stream).await,
                Err(error) => tracing::warn!("tierstore: a mount connection: {error}"),
            }
        });
        UnixStream::from_std(mine)
    }
}

/// The server's read-only mapping of each holder's counter memfd.
pub(super) struct Mapper;

impl CounterMapper for Mapper {
    fn map(
        &self,
        _holder: HolderId,
        memfd: OwnedFd,
    ) -> Result<Arc<dyn HolderCounters>, EntryError> {
        let counters = MemfdCounters::new(memfd).map_err(|error| EntryError::CountersMap {
            len: 0,
            source: std::io::Error::other(error),
        })?;
        Ok(Arc::new(counters))
    }
}
