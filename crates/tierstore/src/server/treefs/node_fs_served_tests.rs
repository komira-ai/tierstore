//! `NodeFs` over a placed tree the cache serves from its read path (`local_cache::served`,
//! `core/served.rs`): an open of a file of the tree is answered with no request of the cache, a
//! READ goes through the tree's session with the post-read recheck, a READ that waits counts in
//! `launch_before_ready_total` and is answered `EIO` when the tree is lost, a drain waits for
//! it, and a READ of a handle the process before this one gave out goes through the session too.
//! A READ waits for the fetch engine's answer past `fs.fetch_timeout`, and one answered `EIO` is
//! said on stderr with its file and why.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tierstore_fetch_api::engine::WaitOutcome;
use tierstore_fetch_api::entry::Entry as _;
use tierstore_fetch_api::ids::CellRun;
use tierstore_list::TreeListL2;
use tsfuse::abi::{InHeader, OpenIn, ReadIn};
use tsfuse::{Fs as _, Handled, ReplyConfig, ReplyDevice, ReplyPath, Request, Tokens};

use super::NodeFs;
use crate::Op;
use crate::server::local_cache::large::stack::engine_config;
use crate::server::local_cache::served::Session;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::trees::testing::fs_at;
use crate::server::provider::testing::sidecar_of;
use crate::server::treefs::core::{Core, Opened};
use crate::server::treefs::handle;
use crate::server::treefs::live_testing::{Live, walk};
use crate::server::treefs::testing::{Logged, logged, until};
use crate::server::treefs::tree_fs::TreeReads;

/// `OPEN` and `READ` of the uapi `fuse.h`.
const OPEN: u32 = 14;
const READ: u32 = 15;

/// `EIO`, as a reply carries it: negated.
const EIO: i32 = -5;

/// `EINVAL`, as a reply carries it: negated.
const EINVAL: i32 = -22;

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
            assert!(core.read(fh, 0, 16).is_err());
            let Ok(Opened::Cached(other)) = core.open(tool, false) else {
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
    tokio::task::spawn_blocking(move || draining.fs.drain(true))
        .await
        .unwrap();
    let replies = front.device.take();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].0, EIO);
}

/// Asserts a hand-over's settle over a READ of a served tree parked on a fill that does not come,
/// with the drain's bound made nothing, so that a READ cut by the settle is answered `EIO` at once.
/// Where the kernel sends requests again, the settle returns with the READ still parked and not
/// answered, and the stop leaves it to the successor (counted, still not answered by its wait): it
/// keeps its own bound, and no `EIO` is written while its bytes may come. Where the kernel cannot,
/// the settle answers it `EIO` by the drain's bound before it returns, as every READ must be
/// answered before the readers stop. Catches a hand-over that answers a READ `EIO` at
/// `fs.fetch_timeout` where the successor would have been sent it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_settle_leaves_a_parked_read_its_own_bound_where_the_kernel_resends() {
    for resends in [true, false] {
        let (live, served, session) = served(&format!("nodefs-served-settle-{resends}")).await;
        let pack = session.tree().unwrap().image().packs()[0].id.clone();
        served.engine.park(pack.clone());
        let core = Arc::clone(&live.core);
        let front = live
            .on_core(move |_| {
                let mut front = Front::over(&core);
                let config = ReplyConfig {
                    splice_min: None,
                    max_data: 128 << 10,
                    pool: 2,
                    move_pages: false,
                };
                let path = Arc::new(ReplyPath::new(config).unwrap());
                let (parker, _) = core.parker();
                let bounds = (Some(Duration::from_secs(3600)), Some(Duration::ZERO));
                front.fs.reads = Some(TreeReads::new(path, parker, bounds, None));
                front
            })
            .await;
        let front = Arc::new(front);
        let core = Arc::clone(&live.core);
        let reading = Arc::clone(&front);
        live.on_core(move |_| {
            let tool = walk(&core, &["jobs", "bin", "tool"]);
            let fh = reading.open(tool);
            assert_eq!(reading.read(2, tool, fh, 4096), Handled::Parked);
        })
        .await;
        until(|| served.engine.parked(&pack) == 1);
        let settling = Arc::clone(&front);
        let settled = tokio::task::spawn_blocking(move || settling.fs.settle(resends))
            .await
            .unwrap();
        live.core.leave_errors(false);
        assert!(settled, "resends {resends}");
        if resends {
            assert!(front.device.take().is_empty());
            assert_eq!(front.fs.reads.as_ref().unwrap().answered(), 0);
            assert_eq!(front.fs.leave_parked(), 1);
            assert_eq!(front.fs.reads.as_ref().unwrap().answered(), 0);
        } else {
            assert_eq!(front.device.take(), [(EIO, Vec::new())]);
            assert_eq!(front.fs.reads.as_ref().unwrap().answered(), 1);
            assert_eq!(front.fs.leave_parked(), 0);
        }
    }
}

/// The inode and the offset of a `FUSE_NOTIFY_INVAL_INODE` a [`Recorder`] took: its code (2,
/// where a reply has its error) and its body.
fn dropped((code, body): &(i32, Vec<u8>)) -> (i32, u64, i64) {
    let ino = u64::from_le_bytes(body[..8].try_into().unwrap());
    let off = i64::from_le_bytes(body[8..16].try_into().unwrap());
    (*code, ino, off)
}

/// Asserts that a served READ the fetch engine answers `EIO` (a bad cell) is answered `EIO` with
/// no bytes, never with the bytes before the cell, and that the kernel is told to drop what it
/// keeps of the file: its attributes at the open, the first of the file in the process, and its
/// pages and attributes once the READ failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_served_read_of_a_bad_cell_is_eio_and_has_the_kernel_drop_the_file() {
    let (live, served, session) = served("nodefs-served-bad-cell").await;
    let notified = Arc::new(Recorder::default());
    let device: Arc<dyn ReplyDevice> = notified.clone();
    live.core.pages().notify_through(device).unwrap();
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
    until(|| served.engine.parked(&pack) == 1);
    served.engine.complete(&pack, WaitOutcome::Eio { cell: 0 });
    let draining = Arc::clone(&front);
    tokio::task::spawn_blocking(move || draining.fs.drain(true))
        .await
        .unwrap();
    assert_eq!(front.device.take(), [(EIO, vec![])]);
    live.core.pages().settled();
    let told: Vec<_> = notified.take().iter().map(dropped).collect();
    assert_eq!(told, [(2, tool, -1), (2, tool, 0)]);
}

/// Asserts that a notification of a file's pages asked for while a READ of the file is parked (here
/// a doubt: the open vouched for the pages, so a distrust asks for none) is not written while the
/// READ waits: answered (here `EIO`, a bad cell), the READ lets it be written, once, the doubt its
/// `EIO` asks for being the same; left to a hand-over's successor, it stays unwritten, as is every one asked for after,
/// and the ones kept are written if the process serves on. Catches the hand-over whose old process
/// could not end: its notification waited on the page of a READ it left to the successor, which
/// could not open the pack the old process held until it ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_notification_of_pages_waits_for_the_parked_reads_of_its_file_and_none_is_written_once_left()
 {
    for left in [false, true] {
        let (live, served, session) = served(&format!("nodefs-served-held-{left}")).await;
        let notified = Arc::new(Recorder::default());
        let device: Arc<dyn ReplyDevice> = notified.clone();
        live.core.pages().notify_through(device).unwrap();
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
        until(|| served.engine.parked(&pack) == 1);
        let pages = live.core.pages();
        assert!(pages.doubt(tool));
        pages.settled();
        let told = || notified.take().iter().map(dropped).collect::<Vec<_>>();
        assert_eq!(told(), [(2, tool, -1)], "left {left}");
        if left {
            pages.leave(true);
            assert_eq!(front.fs.leave_parked(), 1);
            pages.distrust(tool + 1);
            pages.settled();
            assert_eq!(told(), []);
            pages.leave(false);
            pages.settled();
            assert_eq!(told(), [(2, tool, 0), (2, tool + 1, 0)]);
        } else {
            served.engine.complete(&pack, WaitOutcome::Eio { cell: 0 });
            let mut written = Vec::new();
            until(|| {
                pages.settled();
                written.extend(told());
                !written.is_empty()
            });
            assert_eq!(written, [(2, tool, 0)]);
            assert_eq!(front.device.take(), [(EIO, vec![])]);
        }
    }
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

/// Asserts that a READ of a handle the process before this one gave out for a file of a served
/// tree is answered through the tree's session with the file's bytes, reading nothing of the pack
/// from the upstream, and that one of a directory is `EINVAL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_of_a_handle_of_the_process_before_goes_through_the_session() {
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
    let gets = live.bench.rig.calls_on(Op::Get, &live.bench.pack.key);
    let next = live.successor();
    let replies = live
        .on_core(move |_| {
            let front = Front::over(&next);
            let tool = walk(&next, &["jobs", "bin", "tool"]);
            let bin = walk(&next, &["jobs", "bin"]);
            let (earlier, other) = (handle::make(1, 5), handle::make(1, 6));
            assert_eq!(front.read(2, tool, earlier, 1 << 16), Handled::Parked);
            assert_eq!(front.read(3, bin, other, 16), Handled::Parked);
            front.fs.drain(true);
            assert!(next.served_open(earlier).is_some());
            front.device.take()
        })
        .await;
    assert_eq!(replies, vec![(0, blob), (EINVAL, Vec::new())]);
    assert_eq!(live.bench.rig.calls_on(Op::Get, &live.bench.pack.key), gets);
}

/// Asserts the bounds the node's mount parks a READ of a served tree with: the bound of its wait
/// is the time the engine keeps asking a store that does not answer (`store.unavailable_wait`)
/// and one `fs.fetch_timeout` more, so a store that answers nothing for
/// longer than `fs.fetch_timeout` delays the READ, and it is the engine that answers it, with its
/// bytes or with `EIO` once the engine gave up; once a drain of the reads began (a hand-over), the
/// READ waits at most `fs.fetch_timeout` more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_served_reads_bounds_are_past_the_engines_unavailable_wait_and_fetch_timeout_in_a_drain()
{
    let (live, _served, _session) = served("nodefs-served-bound").await;
    let (_, (bound, drain)) = live.core.parker();
    let unavailable = Duration::from_millis(engine_config().unavailable_wait_ms);
    assert!(unavailable > live.fetch_timeout());
    assert_eq!(bound, unavailable + live.fetch_timeout());
    assert_eq!(drain, live.fetch_timeout());
}

/// Asserts that a READ of a served tree answered `EIO` is said on stderr with the file's path in
/// its tree and why: here a READ of a tree lost while an earlier READ of it waited, which is
/// answered at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_served_read_answered_eio_is_said_with_its_file_and_why() {
    let (live, served, session) = served("nodefs-served-said").await;
    let pack = session.tree().unwrap().image().packs()[0].id.clone();
    served.engine.park(pack.clone());
    let core = Arc::clone(&live.core);
    let front = Arc::new(live.on_core(move |_| Front::over(&core)).await);
    let core = Arc::clone(&live.core);
    let reading = Arc::clone(&front);
    let (tool, fh) = live
        .on_core(move |_| {
            let tool = walk(&core, &["jobs", "bin", "tool"]);
            let fh = reading.open(tool);
            assert_eq!(reading.read(2, tool, fh, 4096), Handled::Parked);
            (tool, fh)
        })
        .await;
    until(|| served.engine.parked(&pack) == 1);
    served.engine.complete(&pack, WaitOutcome::Lost);
    let draining = Arc::clone(&front);
    tokio::task::spawn_blocking(move || draining.fs.drain(true))
        .await
        .unwrap();
    assert_eq!(front.device.take(), [(EIO, Vec::new())]);
    // The parked READ's line was said on the parker's thread; a tree's next line is said once
    // the interval between two of its lines (`SAY_EVERY_MS`, 10 s) has passed on the core's clock.
    live.clock.advance(Duration::from_secs(60));
    let reading = Arc::clone(&front);
    let said = live
        .on_core(move |_| {
            let log = Logged::default();
            let guard = logged(&log, tracing::Level::WARN);
            assert_eq!(reading.read(3, tool, fh, 4096), Handled::Done);
            drop(guard);
            log.text()
        })
        .await;
    assert_eq!(front.device.take(), [(EIO, Vec::new())]);
    let lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.len(), 1, "{said}");
    let line = lines[0];
    let start = "tierstore fs: cannot read /bin/tool in the tree ";
    assert!(line.starts_with(start), "{said}");
    assert!(line.contains(" at 0: the blob "), "{said}");
    assert!(line.ends_with(": the tree is lost"), "{said}");
}
