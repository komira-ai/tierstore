//! The open of a tree's session in its parts, and how long each took ([`OpenTimes`]): the
//! admission of its mount (`reserve.rs`), then, through the mount protocol (the FUSE front,
//! [`ServedTrees::mounted`]), its mount client's handshake, which waits for the server's holder
//! lock, and the opens of its packs, each of which waits for its turn on the work lane
//! (`blocking::OpenLane`) before it runs; in this process (the NFS front), the opens of its
//! packs' entries in the work lane. The mount provider samples them as the parts of the `open`
//! span of a preparation (`provider/serving.rs`, `prepare_times.rs`).

#[cfg(target_os = "linux")]
use std::sync::Arc;

#[cfg(target_os = "linux")]
use tierstore_fetch_api::ids::{ClientId, HolderId};
#[cfg(target_os = "linux")]
use tierstore_list::TreeListL2;
#[cfg(target_os = "linux")]
use tierstore_mount_client::{Config as ClientConfig, PackClient, TokioTimer};
#[cfg(target_os = "linux")]
use tierstore_mount_server::MountServer;
#[cfg(target_os = "linux")]
use tierstore_tree::{Image, ImageOptions, Recency, TouchMetrics, Tree, TreeConfig};

#[cfg(target_os = "linux")]
use super::image::{image_error, image_file};
#[cfg(target_os = "linux")]
use super::{Reader, ServeError, ServedTrees, connect, reserve, tree_ref};
#[cfg(target_os = "linux")]
use crate::TreeDigest;

/// How long the parts of the open of a session took, in milliseconds on the trees' clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::server) struct OpenTimes {
    /// The admission of the tree's mount as a whole: its wait for room in the budgets and the
    /// take of its holds.
    pub admit_ms: u64,
    /// The wait of its mount client's handshake for the mount protocol server's holder lock,
    /// which the handshakes and the ends of holders take in turn (the FUSE front only).
    pub holders_ms: Option<u64>,
    /// The longest wait of one of its pack opens for its turn on the work lane (the FUSE front
    /// only).
    pub turn_ms: Option<u64>,
    /// The opens of all its packs: through the mount protocol, from the start of its mount
    /// client's handshake to the last pack opened, the two waits above included.
    pub packs_ms: u64,
}

#[cfg(target_os = "linux")]
impl ServedTrees {
    /// The tree `digest`, whose list is `list`, opened through the mount protocol by a client of
    /// `holder` for `client`, counting its first touches from the Prepare at `prepared_ms`, once
    /// its mount is admitted as a whole, waiting until `deadline` at most (`reserve.rs`); and how
    /// long the parts of its open took.
    pub(super) async fn mounted(
        &self,
        server: &MountServer,
        digest: &TreeDigest,
        list: &Arc<TreeListL2<Vec<u8>>>,
        (holder, client): (HolderId, ClientId),
        (prepared_ms, deadline): (u64, u64),
        job: Option<&str>,
    ) -> Result<(Reader, reserve::Held, OpenTimes), ServeError> {
        let file = image_file(list).map_err(|error| ServeError::Image(error.to_string()))?;
        let image =
            Image::open(file, list.tree_id(), ImageOptions::default()).map_err(image_error)?;
        let holds = reserve::holds_of(list, &self.plan);
        let admitted_as = (holder, reserve::CLIENT_FDS_PER_PACK, digest);
        let admitting = self.clock.now_ms();
        let (reserved, pool) = self
            .admit_mount(holds, admitted_as, (deadline, job))
            .await?;
        let opening = self.clock.now_ms();
        let pack_client = PackClient::start(
            holder,
            Arc::new(connect::InProcess {
                runtime: self.runtime.clone(),
                server: server.clone(),
            }),
            Arc::new(TokioTimer),
            ClientConfig::default(),
        )
        .map_err(|error| ServeError::Open(error.to_string()))?;
        let config = TreeConfig {
            tree: tree_ref(digest),
            client,
        };
        let opened = Tree::open(image, &pack_client, config).await;
        // What the pool holds past the opens goes back to the budgets.
        drop(pool);
        let tree = opened
            .map_err(|error| ServeError::Open(error.to_string()))?
            .with_touch_metrics(TouchMetrics {
                families: self.touches.clone(),
                clock: self.clock.clone(),
                prepared_ms,
            })
            .with_recency(Recency {
                entries: self.entries.clone(),
                clock: self.clock.clone(),
            });
        // Its holder is live while its client is: every pack is open, so it has handshaken.
        let waited = server.waited(holder);
        let times = OpenTimes {
            admit_ms: opening.saturating_sub(admitting),
            holders_ms: waited.map(|w| w.holders_ms),
            turn_ms: waited.map(|w| w.turn_ms),
            packs_ms: self.clock.now_ms().saturating_sub(opening),
        };
        let reader = Reader::Mount {
            tree: Arc::new(tree),
            _client: pack_client,
        };
        Ok((reader, reserved, times))
    }
}
