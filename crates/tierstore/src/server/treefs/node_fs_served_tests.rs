//! `NodeFs` over a placed tree the cache serves from its read path (`local_cache::served`,
//! `core/served.rs`): an open of a file of the tree is answered with no request of the cache, a
//! READ goes through the tree's session with the post-read recheck, a READ that waits counts in
//! `launch_before_ready_total` and is answered `EIO` when the tree is lost, and a drain waits for
//! it.

use std::sync::{Arc, Mutex};

use tierstore_fetch_api::engine::WaitOutcome;
use tierstore_fetch_api::entry::Entry as _;
use tierstore_fetch_api::ids::CellRun;
use tierstore_list::TreeListL2;
use tsfuse::abi::{InHeader, OpenIn, ReadIn};
use tsfuse::{Fs as _, Handled, ReplyConfig, ReplyDevice, Request, Tokens};

use super::NodeFs;
use crate::server::local_cache::served::Session;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::trees::testing::fs_at;
use crate::server::provider::testing::sidecar_of;
use crate::server::treefs::core::{Core, Errno};
use crate::server::treefs::handle;
use crate::server::treefs::live_testing::{Live, walk};
use crate::server::treefs::testing::until;

/// `OPEN` and `READ` of the uapi `fuse.h`.
const OPEN: u32 = 14;
const READ: u32 = 15;

/// `EIO`, as a reply carries it: negated.
const EIO: i32 = -5;

/// The replies a device was given, each whole.
#[derive(Default)]
struct Recorder(Mutex<Vec<Vec<u8>>>);

impl ReplyDevice for Recorder {
    fn send(&self, parts: &[&[u8]]) -> std::io::Result<()> {
        self.0.lock().unwrap().push(parts.concat());
        Ok(())
    }
}

impl Recorder {
    /// How many replies are waiting to be taken.
    fn pending(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    /// The replies so far, taken: each its error and its payload.
    fn take(&self) -> Vec<(i32, Vec<u8>)> {
        std::mem::take(&mut *self.0.lock().unwrap())
            .into_iter()
            .map(|reply| {
                let error = i32::from_le_bytes(reply[4..8].try_into().unwrap());
                (error, reply[16..].to_vec())
            })
            .collect()
    }
}

/// A live core with the bench's small tree placed at `jobs`, served from a read path with a fake
/// engine through the mount protocol, and the tree's session.
async fn served(name: &str) -> (Live, Served, Arc<Session>) {
    served_by(name, Served::new).await
}

/// [`served`], with the trees served by `make`.
async fn served_by(name: &str, make: fn(&str, u64, u64) -> Served) -> (Live, Served, Arc<Session>) {
    let live = Live::new(name).await;
    let served = make(&format!("{name}-served"), 1 << 30, 1 << 40);
    assert!(live.cache.serve_trees(served.trees.clone()));
    let request = live.bench.image_request(vec![fs_at("jobs")]);
    let digest = request.digest;
    live.bench.store.create_image(request).expect("placed");
    let v2 = live.bench.image_bytes();
    let list = TreeListL2::open(sidecar_of(&live.bench.pack, &v2)).expect("a list");
    served.trees.known(digest, "jobs", Arc::new(list));
    let session = served.trees.open(&digest).await.expect("a session");
    (live, served, session)
}

/// A frontend over `core` that reads served trees, and a device to answer on.
struct Front {
    fs: NodeFs,
    device: Arc<Recorder>,
    tokens: Tokens,
}

impl Front {
    fn over(core: &Arc<Core>) -> Self {
        let config = ReplyConfig {
            splice_min: None,
            max_data: 128 << 10,
            pool: 2,
            move_pages: false,
        };
        let fs = NodeFs::new(Arc::clone(core), std::num::NonZeroUsize::MIN)
            .unwrap()
            .reading_trees(config)
            .unwrap();
        Self {
            fs,
            device: Arc::default(),
            tokens: Tokens::new(),
        }
    }

    /// Hands `opcode` on `nodeid` with `body` to the frontend, as request `unique`.
    fn submit(&self, unique: u64, opcode: u32, nodeid: u64, body: &[u8]) -> Handled {
        let header = InHeader {
            len: u32::try_from(InHeader::SIZE + body.len()).unwrap(),
            opcode,
            unique,
            nodeid,
            uid: 0,
            gid: 0,
            pid: 1,
            total_extlen: 0,
            padding: 0,
        };
        let bytes = [header.as_bytes(), body].concat();
        let req = Request::parse(&bytes).unwrap();
        let device: Arc<dyn ReplyDevice> = self.device.clone();
        self.fs.handle(req, self.tokens.register(unique, device))
    }

    /// The handle of an OPEN of `ino`, answered at once.
    fn open(&self, ino: u64) -> u64 {
        let body = OpenIn {
            flags: 0,
            open_flags: 0,
        };
        assert_eq!(self.submit(1, OPEN, ino, body.as_bytes()), Handled::Done);
        let replies = self.device.take();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].0, 0);
        u64::from_le_bytes(replies[0].1[..8].try_into().unwrap())
    }

    /// READ of `size` bytes at 0 of the open `fh` of `ino`, as request `unique`.
    fn read(&self, unique: u64, ino: u64, fh: u64, size: u32) -> Handled {
        let body = ReadIn {
            fh,
            size,
            ..ReadIn::default()
        };
        self.submit(unique, READ, ino, body.as_bytes())
    }
}

/// Asserts that a file of a served tree opens with no request of the cache, both by the open
/// answered at once and by the open a parked request makes, that a READ of its present cells is
/// answered at once through the session with the file's bytes, and that the core refuses to read
/// such a handle itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_served_file_is_opened_with_no_cache_request_and_read_through_its_session() {
    let (live, served, session) = served("nodefs-served-read").await;
    let pack = session.tree().unwrap().image().packs()[0].id.clone();
    let entry = served.store.entry(&pack).expect("the pack's entry");
    for cell in entry.claim(CellRun { first: 0, count: 1 }) {
        entry
            .publish(cell, live.bench.pack.bytes())
            .expect("published");
    }
    let (_, offset, size) = live.bench.pack.blobs[0].clone();
    let blob = live.bench.pack.bytes()[offset as usize..(offset + size) as usize].to_vec();
    let core = Arc::clone(&live.core);
    let read = live
        .on_core(move |_| {
            let tool = walk(&core, &["jobs", "bin", "tool"]);
            let front = Front::over(&core);
            let fh = front.open(tool);
            assert!(core.served_open(fh).is_some());
            assert!(core.read(fh, 0).is_err());
            let Ok(other) = core.open(tool, false) else {
                panic!("an open of a served file");
            };
            assert!(core.served_open(other).is_some());
            assert_eq!(front.read(2, tool, fh, 1 << 16), Handled::Done);
            front.device.take()
        })
        .await;
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].0, 0);
    assert_eq!(read[0].1, blob);
    assert_eq!(served.launched_before_ready(), 0);
}

/// Asserts that a file of a tree placed in the tree store that the read path of this process
/// does not know (as a tree the instance it took over from placed) is not opened on the reader:
/// the OPEN is parked, takes the tree over on a thread of the fetches (its L2 sidecar read through
/// the cache, the source held with a session), and is answered with a handle that names the new
/// session; and that before the store has the tree's sidecar, an open is `EIO` and leaves the
/// source unknown. Catches a successor whose opens of the files of the trees placed before the
/// update are all `EIO`, or a reader that waits on the cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_of_a_placed_tree_with_no_session_takes_the_tree_over_off_the_reader() {
    let (live, served, session) = served("nodefs-served-adopt").await;
    assert!(served.trees.release("jobs"));
    drop(session);
    let core = Arc::clone(&live.core);
    let refused = live
        .on_core(move |_| {
            let tool = walk(&core, &["jobs", "bin", "tool"]);
            core.open(tool, false)
        })
        .await;
    assert_eq!(refused, Err(Errno::Io));
    assert!(!served.trees.holds("jobs"), "nothing is known of it");

    let v2 = live.bench.image_bytes();
    let digest = crate::TreeDigest::of(&v2);
    let key = live
        .cache
        .config()
        .content_addressed
        .cell_index_key(&digest);
    let sidecar = sidecar_of(&live.bench.pack, &v2);
    live.bench.rig.put(&key, &sidecar).await;
    let core = Arc::clone(&live.core);
    let opened = live
        .on_core(move |_| {
            let tool = walk(&core, &["jobs", "bin", "tool"]);
            let front = Front::over(&core);
            let body = OpenIn {
                flags: 0,
                open_flags: 0,
            };
            let handled = front.submit(1, OPEN, tool, body.as_bytes());
            front.fs.drain();
            let replies = front.device.take();
            assert_eq!(replies.len(), 1);
            assert_eq!(replies[0].0, 0);
            let fh = u64::from_le_bytes(replies[0].1[..8].try_into().unwrap());
            (handled, core.served_open(fh).is_some())
        })
        .await;
    assert_eq!(opened, (Handled::Parked, true));
    assert!(served.trees.at("jobs").is_some(), "the tree has a session");
}

/// Asserts that a file with bytes of a served tree has the session and the index it is read
/// through by its inode (as the NFS front opens no handle), and an empty file of it has none: it
/// reads as no bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_file_of_a_served_tree_is_read_through_no_session() {
    let (live, _served, _session) = served("nodefs-served-empty").await;
    let core = Arc::clone(&live.core);
    live.on_core(move |_| {
        let tool = walk(&core, &["jobs", "bin", "tool"]);
        assert!(core.served_file(tool).is_some());
        let zero = walk(&core, &["jobs", "zero"]);
        assert!(core.served_file(zero).is_none());
    })
    .await;
}

/// Asserts that a READ of cells not present parks, counts once in `launch_before_ready_total`
/// while Prepare's runs are not present, is answered `EIO` once the tree is lost, and that a
/// drain of the frontend returns once it is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_served_read_that_waits_counts_before_prepare_and_is_eio_once_the_tree_is_lost() {
    let (live, served, session) = served("nodefs-served-lost").await;
    let digest = crate::TreeDigest::of(&live.bench.image_bytes());
    assert!(served.trees.prepare(&digest, &session) > 0);
    let pack = session.tree().unwrap().image().packs()[0].id.clone();
    served.engine.park(pack.clone());
    let core = Arc::clone(&live.core);
    let front = Arc::new(live.on_core(move |_| Front::over(&core)).await);
    let core = Arc::clone(&live.core);
    let reading = Arc::clone(&front);
    let tool = live
        .on_core(move |_| {
            let tool = walk(&core, &["jobs", "bin", "tool"]);
            let fh = reading.open(tool);
            assert_eq!(reading.read(2, tool, fh, 4096), Handled::Parked);
            tool
        })
        .await;
    assert!(tool > 0);
    assert_eq!(served.launched_before_ready(), 1);
    until(|| served.engine.parked(&pack) == 1);
    served.engine.complete(&pack, WaitOutcome::Lost);
    let draining = Arc::clone(&front);
    tokio::task::spawn_blocking(move || draining.fs.drain())
        .await
        .unwrap();
    let replies = front.device.take();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].0, EIO);
}

/// Asserts that the node's mount does not read a file of a tree whose session reads in this
/// process (the NFS front's): the open names the session, and the READ is answered `EIO` by the
/// core, as any READ of a served file that does not go through a session of the mount protocol.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_of_a_tree_read_in_this_process_is_eio_on_the_fuse_front() {
    let (live, _served, session) = served_by("nodefs-served-in-process", Served::in_process).await;
    assert!(session.tree().is_none());
    let core = Arc::clone(&live.core);
    let read = live
        .on_core(move |_| {
            let tool = walk(&core, &["jobs", "bin", "tool"]);
            let front = Front::over(&core);
            let fh = front.open(tool);
            assert!(core.served_open(fh).is_some());
            assert_eq!(front.read(2, tool, fh, 4096), Handled::Done);
            front.device.take()
        })
        .await;
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].0, EIO);
}

/// Asserts that an OPEN of a file with bytes of a placed tree whose list the read path knows but
/// whose session was never opened (a tree prepared with `trees.prepare_prefetch = "none"` that no
/// `Mount` opened yet) is not answered on the reader: it is parked, opens the tree's session on a
/// thread of the fetches with no read of its sidecar, and is answered with a handle that names
/// that session. Catches an open that fails `EIO` while the tree could be served, or a reader that
/// waits on the cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_of_a_tree_with_no_open_session_opens_the_session_off_the_reader() {
    let live = Live::new("nodefs-served-no-session").await;
    let served = Served::new("nodefs-served-no-session-served", 1 << 30, 1 << 40);
    assert!(live.cache.serve_trees(served.trees.clone()));
    let request = live.bench.image_request(vec![fs_at("jobs")]);
    let digest = request.digest;
    live.bench.store.create_image(request).expect("placed");
    let v2 = live.bench.image_bytes();
    let list = TreeListL2::open(sidecar_of(&live.bench.pack, &v2)).expect("a list");
    served.trees.known(digest, "jobs", Arc::new(list));
    assert!(served.trees.at("jobs").is_none(), "no session is open");
    let core = Arc::clone(&live.core);
    let (handled, replies, served_open) = live
        .on_core(move |_| {
            let tool = walk(&core, &["jobs", "bin", "tool"]);
            let front = Front::over(&core);
            let body = OpenIn {
                flags: 0,
                open_flags: 0,
            };
            let handled = front.submit(1, OPEN, tool, body.as_bytes());
            front.fs.drain();
            let replies = front.device.take();
            let fh = replies
                .first()
                .filter(|reply| reply.0 == 0)
                .map(|reply| u64::from_le_bytes(reply.1[..8].try_into().unwrap()));
            let served_open = fh.is_some_and(|fh| core.served_open(fh).is_some());
            (handled, replies.len(), served_open)
        })
        .await;
    assert_eq!(handled, Handled::Parked);
    assert_eq!(replies, 1);
    assert!(served_open, "the open names the tree's session");
    assert!(served.trees.at("jobs").is_some(), "the session is open");
}

/// Asserts that a READ that names a handle an earlier process gave out, of a file of a tree served
/// from the read path, makes the open again as one that names the tree's session and is answered
/// with the file's bytes through it: the handle is then a served open, and a file of a tree whose
/// session is gone is `EIO` (`core/adopt.rs`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_of_a_handle_an_earlier_process_gave_out_is_made_again_through_the_session() {
    let (live, served, session) = served("nodefs-served-foreign").await;
    let pack = session.tree().unwrap().image().packs()[0].id.clone();
    let entry = served.store.entry(&pack).expect("the pack's entry");
    for cell in entry.claim(CellRun { first: 0, count: 1 }) {
        entry
            .publish(cell, live.bench.pack.bytes())
            .expect("published");
    }
    let (_, offset, size) = live.bench.pack.blobs[0].clone();
    let blob = live.bench.pack.bytes()[offset as usize..(offset + size) as usize].to_vec();
    let core = Arc::clone(&live.core);
    let front = Arc::new(live.on_core(move |_| Front::over(&core)).await);
    let core = Arc::clone(&live.core);
    let reading = Arc::clone(&front);
    let foreign = handle::make(7, 3);
    let tool = live
        .on_core(move |_| {
            let tool = walk(&core, &["jobs", "bin", "tool"]);
            assert!(core.served_open(foreign).is_none());
            assert_eq!(reading.read(2, tool, foreign, 1 << 16), Handled::Parked);
            tool
        })
        .await;
    until(|| front.device.pending() == 1);
    let replies = front.device.take();
    assert_eq!((replies[0].0, replies[0].1.clone()), (0, blob));
    assert!(live.core.served_open(foreign).is_some());
    assert_eq!(live.core.open_files(), 1);
    live.core.release(foreign);
    assert!(tool > 0);
}
