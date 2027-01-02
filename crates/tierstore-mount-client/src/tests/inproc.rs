//! The real mount server over the in-process entry store of Linux (5.1, 5.4, 5.6): the store of
//! the daemon's own read path serves the mounts of its process through the mount protocol.
//!
//! Proves: an `open-pack` of a pack of an [`InProcStore`] succeeds (the entry passes its
//! descriptors, the holder attaches and takes a hold), the mount's view of the state memfd shows
//! a cell the entry publishes afterwards as present, and the bytes read from the passed data
//! descriptor are the published ones.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream as StdStream;
use std::sync::Arc;

use crate::tests::common::{
    FakeList, FakeTrees, MIB, Mapper, OPENS_AT_ONCE, PACKS, config, pack_byte, pack_id, run, spec,
    tree,
};
use crate::{Connector, PackClient};
use tierstore_entry::inproc::InProcStore;
use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::clock::ManualClock;
use tierstore_fetch_api::entry::{Entry, StateView};
use tierstore_fetch_api::fake::FakeEngine;
use tierstore_fetch_api::ids::HolderId;
use tierstore_fetch_api::wire::Epoch;
use tierstore_mount_server::{Config as ServerConfig, MountServer, Parts, PoolLane};
use tierstore_testkit::dir::TestDir;
use tokio::net::UnixStream;
use tokio::runtime::Handle;

/// Hands the server end of each new socket pair to the server, on its runtime.
struct Connect {
    server: MountServer,
    handle: Handle,
}

#[async_trait::async_trait]
impl Connector for Connect {
    async fn connect(&self) -> std::io::Result<UnixStream> {
        let (mine, theirs) = StdStream::pair()?;
        mine.set_nonblocking(true)?;
        theirs.set_nonblocking(true)?;
        let server = self.server.clone();
        self.handle.spawn(async move {
            let stream = UnixStream::from_std(theirs).unwrap();
            server.serve_connection(stream).await;
        });
        UnixStream::from_std(mine)
    }
}

#[test]
fn a_mount_opens_a_pack_of_the_in_process_store_and_sees_a_cell_the_entry_publishes_present() {
    let dir = TestDir::under(std::env::temp_dir(), "inproc-open-pack");
    let store = Arc::new(InProcStore::new(dir.path(), None).unwrap());
    let trees = Arc::new(FakeTrees::default());
    trees.set(tree(), FakeList::of(&PACKS.map(|(k, s)| (k.to_owned(), s))));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let server = MountServer::new(
        Parts {
            store: store.clone(),
            engine: Arc::new(FakeEngine::new()),
            trees,
            clock: Arc::new(ManualClock::new()),
            lane: Arc::new(PoolLane::new(OPENS_AT_ONCE)),
            counters: Arc::new(Mapper::default()),
        },
        Epoch(1),
        ServerConfig::default(),
    );
    let connector = Arc::new(Connect {
        server,
        handle: runtime.handle().clone(),
    });
    let client = PackClient::start(
        HolderId(1),
        connector,
        Arc::new(ManualClock::new()),
        config(),
    )
    .unwrap();

    let pack = client.open(spec(0)).wait().unwrap();
    let view = pack.view();
    let entry = store.entry(&pack_id(0)).unwrap();
    assert_eq!(entry.holders(), 1, "the open-pack took the holder's hold");
    assert_eq!(view.load(3).unwrap().state(), Some(CellState::Absent));

    let bytes: Vec<u8> = (3 * MIB..4 * MIB).map(pack_byte).collect();
    let token = entry.claim(run(3, 1)).pop().expect("cell 3 was absent");
    entry.publish(token, &bytes).unwrap();

    assert_eq!(view.load(3).unwrap().state(), Some(CellState::Present));
    assert_eq!(view.load(4).unwrap().state(), Some(CellState::Absent));
    let data = File::from(view.data().try_clone_to_owned().unwrap());
    let mut got = vec![0u8; bytes.len()];
    data.read_exact_at(&mut got, 3 * MIB).unwrap();
    assert_eq!(got, bytes);
}
