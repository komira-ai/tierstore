//! The NFS front over a placed tree the cache serves from its read path in this process
//! (`local_cache::served`, `docs/design/fetch-cache-serve.md` 5.6): a READ of a file of the tree
//! reads the entry of its pack in the in-process entry store, awaits the engine for cells that are
//! not present, and answers when they land; a lost fill, a `bad` cell and a wait answered `eio`
//! answer `NFS3ERR_IO`, the lost fill also marking the tree; a cell evicted between the wait and
//! the read is waited for again; and LOOKUP, GETATTR and READDIR answer the tree.
//!
//! The tree is the live bench's (`bin/tool`, `bin/other`, `lib/deep/data` in the pack
//! `cas/pack/one`, a directory, a link and an empty file) with one more file, `two/file`, in a
//! second pack, `cas/pack/two`, placed at `jobs`.

use std::sync::Arc;

use bytes::Bytes;
use nfsserve::nfs::{ftype3, nfsstat3};
use nfsserve::vfs::NFSFileSystem as _;
use tierstore_fetch_api::TREE_LOST_CAUSE;
use tierstore_fetch_api::engine::WaitOutcome;
use tierstore_fetch_api::entry::{Entry as _, EntryStore as _, EvictStep};
use tierstore_fetch_api::ids::{ByteRange, CellRun, PackId};
use tierstore_fetch_api::list::{ListL2 as _, NodeIndex};
use tierstore_list::{NodeKind, TreeListL2};

use super::{Patience, TreeNfs};
use crate::server::local_cache::pack_testing::fills;
use crate::server::local_cache::served::Session;
use crate::server::local_cache::served::testing::Served;
use crate::server::local_cache::trees::ImageRequest;
use crate::server::local_cache::trees::testing::{fs_at, open_image};
use crate::server::provider::testing::sidecar_of;
use crate::server::treefs::ino;
use crate::server::treefs::live_testing::Live;
use crate::server::treefs::nfs::fixtures::{endless, fs_over, none};
use crate::server::treefs::testing::until;
use crate::{BlobSource, ListEntry, ListKind, Mode, TreeDigest};

/// The key of the second pack of the tree, which holds `two/file`.
const TWO: &str = "cas/pack/two";

/// The size of `two/file`.
const TWO_SIZE: u64 = 100;

/// A live core with the tree placed at `jobs` and served in this process with a fake engine, the
/// tree's open session, and the NFS front over the core.
struct Rig {
    live: Live,
    served: Served,
    list: Arc<TreeListL2<Vec<u8>>>,
    digest: TreeDigest,
    /// The tree's L2 sidecar, which the test puts in the upstream when it wants it there.
    sidecar: Vec<u8>,
    session: Arc<Session>,
    fs: Arc<TreeNfs>,
}

impl Rig {
    /// The rig called `name`, whose front answers `NFS3ERR_JUKEBOX` when `patience` is ready.
    async fn new(name: &str, patience: Patience) -> Self {
        let live = Live::new(name).await;
        let served = Served::in_process(&format!("{name}-served"), 1 << 30, 1 << 40);
        assert!(live.cache.serve_trees(served.trees.clone()));
        let mut tree = live.bench.list();
        tree.entries.push(ListEntry {
            path: "two/file".to_owned(),
            kind: ListKind::File {
                mode: Mode::new(0o644).unwrap(),
                size: TWO_SIZE,
                source: Some(BlobSource {
                    key: Arc::from(TWO),
                    offset: 0,
                }),
                sha256: Some(TreeDigest::of(&[0u8; TWO_SIZE as usize])),
            },
        });
        let v2 = Bytes::from(tree.encode_v2().unwrap());
        let digest = TreeDigest::of(&v2);
        live.bench
            .store
            .create_image(ImageRequest {
                digest,
                image: open_image(v2.clone()),
                at: vec![fs_at("jobs")],
                ttl: None,
                staged: None,
            })
            .expect("placed");
        let sidecar = sidecar_of(&live.bench.pack, &v2);
        let list = Arc::new(TreeListL2::open(sidecar.clone()).unwrap());
        served.trees.known(digest, "jobs", list.clone());
        let session = served.trees.open(&digest).await.expect("a session");
        let fs = Arc::new(fs_over(Arc::clone(&live.core), patience));
        Self {
            live,
            served,
            list,
            digest,
            sidecar,
            session,
            fs,
        }
    }

    /// The pack of the tree whose key is `key`.
    fn pack(&self, key: &str) -> PackId {
        (0..self.list.pack_count())
            .find_map(|pack| {
                let record = self.list.pack_record(pack)?;
                (record.key.0 == key).then(|| PackId {
                    key: record.key,
                    root: self.list.pack_root(pack).unwrap(),
                })
            })
            .unwrap()
    }

    /// The first pack, `cas/pack/one`.
    fn one(&self) -> PackId {
        self.pack(&self.live.bench.pack.key)
    }

    /// Publishes the one cell of the first pack: the whole pack.
    fn publish_one(&self) {
        let entry = self.served.store.entry(&self.one()).unwrap();
        for cell in entry.claim(CellRun { first: 0, count: 1 }) {
            entry.publish(cell, self.live.bench.pack.bytes()).unwrap();
        }
    }

    /// The inode at `path` below the mount's root, looked up name by name.
    async fn at(&self, path: &[&str]) -> u64 {
        let mut here = ino::ROOT;
        for part in path {
            here = self.fs.lookup(here, &part.as_bytes().into()).await.unwrap();
        }
        here
    }

    /// A READ of `count` bytes at `offset` of `id`, on a task of its own.
    fn reading(
        &self,
        id: u64,
        offset: u64,
        count: u32,
    ) -> tokio::task::JoinHandle<Result<(Vec<u8>, bool), nfsstat3>> {
        let fs = Arc::clone(&self.fs);
        tokio::spawn(async move { fs.read(id, offset, count).await })
    }

    /// The bytes of `bin/tool`, the blob 0 of the first pack.
    fn tool(&self) -> Vec<u8> {
        self.live.bench.pack.content(0).to_vec()
    }
}

/// Whether `status` is `NFS3ERR_IO`.
fn is_io(status: &nfsstat3) -> bool {
    matches!(status, nfsstat3::NFS3ERR_IO)
}

/// Asserts that a READ of a file whose cell is not present is pending on the engine, with one
/// wait for the file's span of its pack, and is answered with the file's bytes once the cell is
/// published and the wait answered; the cache filled nothing (the old path was not taken).
#[tokio::test(flavor = "multi_thread")]
async fn an_nfs_read_of_a_cell_not_present_awaits_the_engine_and_answers_when_it_lands() {
    let rig = Rig::new("nfs-engine-awaits", endless()).await;
    let one = rig.one();
    rig.served.engine.park(one.clone());
    let tool = rig.at(&["jobs", "bin", "tool"]).await;
    let reading = rig.reading(tool, 0, 1 << 16);
    until(|| rig.served.engine.parked(&one) == 1);
    assert!(!reading.is_finished());
    let (_, offset, size) = rig.live.bench.pack.blobs[0].clone();
    let waits = rig.served.engine.waits();
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].0, one);
    assert_eq!(waits[0].1, ByteRange { offset, len: size });
    rig.publish_one();
    assert_eq!(rig.served.engine.complete(&one, WaitOutcome::Ready), 1);
    let (data, eof) = reading.await.unwrap().unwrap();
    assert_eq!(data, rig.tool());
    assert!(eof);
    assert_eq!(fills(&rig.live.cache), 0);
    assert_eq!(rig.served.launched_before_ready(), 0);
}

/// Asserts that a READ of a file of a tree placed in the tree store that the read path of this
/// process does not know (as a tree the instance it took over from placed) takes the tree over:
/// its L2 sidecar is read through the cache, the source `jobs` is held with a session, and the
/// READ is answered with the file's bytes; and that before the store has the tree's sidecar, a
/// READ is `NFS3ERR_IO` and leaves the source unknown. Catches a successor whose READs of the
/// files of the trees placed before the update are all `NFS3ERR_IO`.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_of_a_placed_tree_with_no_session_takes_the_tree_over() {
    let rig = Rig::new("nfs-engine-adopt", endless()).await;
    rig.publish_one();
    assert!(rig.served.trees.release("jobs"));
    let tool = rig.at(&["jobs", "bin", "tool"]).await;
    assert!(is_io(&rig.fs.read(tool, 0, 1 << 16).await.unwrap_err()));
    assert!(!rig.served.trees.holds("jobs"), "nothing is known of it");

    let config = rig.live.cache.config();
    let key = config.content_addressed.cell_index_key(&rig.digest);
    rig.live.bench.rig.put(&key, &rig.sidecar).await;
    let (data, eof) = rig.fs.read(tool, 0, 1 << 16).await.unwrap();
    assert_eq!(data, rig.tool());
    assert!(eof);
    assert!(
        rig.served.trees.at("jobs").is_some(),
        "the tree has a session"
    );
}

/// Asserts that a READ waiting while Prepare's cells are not present counts once in
/// `launch_before_ready_total`, that a wait answered `lost` answers it `NFS3ERR_IO`, marks the tree
/// lost, fails the source with `tree-lost` and counts `store_pack_lost_total{phase="mid_job"}`;
/// that every later READ of the tree answers `NFS3ERR_IO` at once, even of a published cell, with
/// no wait; and that LOOKUP, GETATTR and READDIR still answer the tree.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_fill_answers_an_io_error_and_marks_the_tree() {
    let rig = Rig::new("nfs-engine-lost", endless()).await;
    assert!(rig.served.trees.prepare(&rig.digest, &rig.session) > 0);
    let one = rig.one();
    rig.served.engine.park(one.clone());
    let tool = rig.at(&["jobs", "bin", "tool"]).await;
    let reading = rig.reading(tool, 0, 4096);
    until(|| rig.served.engine.parked(&one) == 1);
    assert_eq!(rig.served.launched_before_ready(), 1);
    assert_eq!(rig.served.engine.complete(&one, WaitOutcome::Lost), 1);
    assert!(is_io(&reading.await.unwrap().unwrap_err()));
    assert!(rig.session.is_lost());
    // The watch fails the sources, then counts the loss.
    until(|| rig.served.lost_mid_job() == 1);
    assert_eq!(rig.served.trees.failed("jobs"), Some(TREE_LOST_CAUSE));
    rig.publish_one();
    let waits = rig.served.engine.waits().len();
    let other = rig.at(&["jobs", "bin", "other"]).await;
    assert!(is_io(&rig.fs.read(other, 0, 16).await.unwrap_err()));
    assert!(is_io(&rig.fs.read(tool, 0, 16).await.unwrap_err()));
    assert_eq!(rig.served.engine.waits().len(), waits);
    let attr = rig.fs.getattr(tool).await.unwrap();
    assert_eq!(attr.size, rig.tool().len() as u64);
    let bin = rig.at(&["jobs", "bin"]).await;
    let listed = rig.fs.readdir(bin, 0, 16).await.unwrap();
    assert_eq!(listed.entries.len(), 2);
}

/// Asserts that a fill lost on one pack ends a READ that waits on another pack of the same tree,
/// whose own wait was never answered, with `NFS3ERR_IO`.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_fill_of_one_pack_ends_the_reads_that_wait_on_another() {
    let rig = Rig::new("nfs-engine-lost-other", endless()).await;
    let (one, two) = (rig.one(), rig.pack(TWO));
    rig.served.engine.park(one.clone());
    rig.served.engine.park(two.clone());
    let tool = rig.at(&["jobs", "bin", "tool"]).await;
    let file = rig.at(&["jobs", "two", "file"]).await;
    let on_one = rig.reading(tool, 0, 4096);
    let on_two = rig.reading(file, 0, 4096);
    until(|| rig.served.engine.parked(&one) == 1 && rig.served.engine.parked(&two) == 1);
    assert_eq!(rig.served.engine.complete(&two, WaitOutcome::Lost), 1);
    assert!(is_io(&on_two.await.unwrap().unwrap_err()));
    assert!(is_io(&on_one.await.unwrap().unwrap_err()));
    assert!(rig.session.is_lost());
}

/// Asserts that a READ whose wait is answered ready, but whose cell was evicted between the
/// wait's answer and the read, does not answer: it waits again, and answers the file's bytes once
/// the cell lands again.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_whose_cell_is_evicted_between_the_wait_and_the_read_waits_again() {
    let rig = Rig::new("nfs-engine-evicted", endless()).await;
    let one = rig.one();
    rig.served.engine.park(one.clone());
    let tool = rig.at(&["jobs", "bin", "tool"]).await;
    let reading = rig.reading(tool, 0, 4096);
    until(|| rig.served.engine.parked(&one) == 1);
    rig.publish_one();
    let entry = rig.served.store.entry(&one).unwrap();
    assert!(entry.evict_cell_cas(0, EvictStep::Begin));
    assert!(entry.evict_cell_cas(0, EvictStep::Finish));
    assert_eq!(rig.served.engine.answer_parked(&one, WaitOutcome::Ready), 1);
    until(|| rig.served.engine.parked(&one) == 1);
    assert!(!reading.is_finished());
    assert_eq!(rig.served.engine.waits().len(), 2);
    rig.publish_one();
    assert_eq!(rig.served.engine.complete(&one, WaitOutcome::Ready), 1);
    let (data, eof) = reading.await.unwrap().unwrap();
    assert_eq!(data, rig.tool());
    assert!(eof);
    assert!(!rig.session.is_lost());
}

/// Asserts that a READ over a `bad` cell answers `NFS3ERR_IO` at once, with no wait on the engine,
/// and leaves the tree served: not lost, its source not failed.
#[tokio::test(flavor = "multi_thread")]
async fn a_bad_cell_answers_an_io_error_and_leaves_the_tree_served() {
    let rig = Rig::new("nfs-engine-bad", endless()).await;
    let entry = rig.served.store.entry(&rig.one()).unwrap();
    for cell in entry.claim(CellRun { first: 0, count: 1 }) {
        entry.mark_bad(cell);
    }
    let tool = rig.at(&["jobs", "bin", "tool"]).await;
    assert!(is_io(&rig.fs.read(tool, 0, 16).await.unwrap_err()));
    assert!(rig.served.engine.waits().is_empty());
    assert!(!rig.session.is_lost());
    assert_eq!(rig.served.trees.failed("jobs"), None);
}

/// Asserts that a READ whose wait is answered `eio` (a cell that failed on every copy) answers
/// `NFS3ERR_IO`, and leaves the tree served: not lost, its source not failed.
#[tokio::test(flavor = "multi_thread")]
async fn a_wait_answered_eio_answers_an_io_error_and_leaves_the_tree_served() {
    let rig = Rig::new("nfs-engine-eio", endless()).await;
    let one = rig.one();
    rig.served.engine.park(one.clone());
    let tool = rig.at(&["jobs", "bin", "tool"]).await;
    let reading = rig.reading(tool, 0, 16);
    until(|| rig.served.engine.parked(&one) == 1);
    assert_eq!(
        rig.served
            .engine
            .complete(&one, WaitOutcome::Eio { cell: 0 }),
        1
    );
    assert!(is_io(&reading.await.unwrap().unwrap_err()));
    assert!(!rig.session.is_lost());
    assert_eq!(rig.served.trees.failed("jobs"), None);
}

/// The names of the children of `dir` in `list`, in name order.
fn children(list: &TreeListL2<Vec<u8>>, dir: NodeIndex) -> Vec<Vec<u8>> {
    list.children(dir)
        .unwrap()
        .map(|child| list.node(NodeIndex(child)).unwrap().name.to_vec())
        .collect()
}

/// Asserts that READDIR of every directory of a served tree lists the names of its children in
/// the tree's L2 list, each with the attributes the list gives it (a file's size and kind, a
/// directory, a link), and that a LOOKUP of each name finds the entry READDIR listed.
#[tokio::test(flavor = "multi_thread")]
async fn readdir_of_a_served_tree_equals_the_tree() {
    let rig = Rig::new("nfs-engine-readdir", endless()).await;
    let mut dirs = vec![(NodeIndex(0), vec!["jobs".to_owned()])];
    let mut listed_dirs = 0;
    while let Some((dir, path)) = dirs.pop() {
        let names: Vec<&str> = path.iter().map(String::as_str).collect();
        let id = rig.at(&names).await;
        let listed = rig.fs.readdir(id, 0, 64).await.unwrap();
        assert!(listed.end);
        let mut got: Vec<(Vec<u8>, u64, ftype3, u64)> = listed
            .entries
            .iter()
            .map(|entry| {
                let name = entry.name.as_ref().to_vec();
                (name, entry.fileid, entry.attr.ftype, entry.attr.size)
            })
            .collect();
        got.sort_by(|a, b| a.0.cmp(&b.0));
        let want = children(&rig.list, dir);
        let names_got: Vec<Vec<u8>> = got.iter().map(|entry| entry.0.clone()).collect();
        assert_eq!(names_got, want, "{path:?}");
        for ((name, fileid, ftype, size), child) in
            got.into_iter().zip(rig.list.children(dir).unwrap())
        {
            let node = rig.list.node(NodeIndex(child)).unwrap();
            let found = rig.fs.lookup(id, &name.as_slice().into()).await.unwrap();
            assert_eq!(found, fileid);
            match node.kind {
                NodeKind::Dir { .. } => {
                    assert!(matches!(ftype, ftype3::NF3DIR));
                    let mut below = path.clone();
                    below.push(String::from_utf8(name).unwrap());
                    dirs.push((NodeIndex(child), below));
                }
                NodeKind::File { size: want, .. } => {
                    assert!(matches!(ftype, ftype3::NF3REG));
                    assert_eq!(size, want);
                }
                NodeKind::Symlink { .. } => assert!(matches!(ftype, ftype3::NF3LNK)),
            }
        }
        listed_dirs += 1;
    }
    // The root, bin, empty, lib, lib/deep and two.
    assert_eq!(listed_dirs, 6);
}

/// Asserts the bounds of a READ of a served file with its cell present: one inside the file
/// answers its bytes with no end of file; one across the end is cut to it and says the end; one
/// at or past the end answers no bytes and the end; an empty file answers no bytes; and none of
/// them waits on the engine.
#[tokio::test(flavor = "multi_thread")]
async fn a_served_read_is_cut_at_the_end_of_its_file_and_empty_past_it() {
    let rig = Rig::new("nfs-engine-bounds", endless()).await;
    rig.publish_one();
    let tool = rig.at(&["jobs", "bin", "tool"]).await;
    let bytes = rig.tool();
    let len = bytes.len() as u64;
    assert_eq!(
        rig.fs.read(tool, 1, 2).await.unwrap(),
        (bytes[1..3].to_vec(), false)
    );
    assert_eq!(
        rig.fs.read(tool, len - 10, 100).await.unwrap(),
        (bytes[bytes.len() - 10..].to_vec(), true)
    );
    assert_eq!(
        rig.fs.read(tool, len, 10).await.unwrap(),
        (Vec::new(), true)
    );
    assert_eq!(
        rig.fs.read(tool, len + 5, 10).await.unwrap(),
        (Vec::new(), true)
    );
    let zero = rig.at(&["jobs", "zero"]).await;
    assert_eq!(rig.fs.read(zero, 0, 10).await.unwrap(), (Vec::new(), true));
    assert!(rig.served.engine.waits().is_empty());
}

/// Asserts that a READ that waits longer than the patience answers `NFS3ERR_JUKEBOX` and leaves
/// its demand with the engine, and that the client's next READ, once the cell has landed, answers
/// the file's bytes, whatever the patience.
#[tokio::test(flavor = "multi_thread")]
async fn a_served_read_that_outwaits_the_patience_is_jukebox_and_the_next_answers() {
    let rig = Rig::new("nfs-engine-jukebox", none()).await;
    let one = rig.one();
    rig.served.engine.park(one.clone());
    let tool = rig.at(&["jobs", "bin", "tool"]).await;
    let answer = rig.fs.read(tool, 0, 4096).await.unwrap_err();
    assert!(matches!(answer, nfsstat3::NFS3ERR_JUKEBOX));
    assert_eq!(rig.served.engine.waits().len(), 1);
    rig.publish_one();
    let _ = rig.served.engine.complete(&one, WaitOutcome::Ready);
    assert_eq!(
        rig.fs.read(tool, 0, 4096).await.unwrap(),
        (rig.tool(), true)
    );
    assert_eq!(fills(&rig.live.cache), 0);
}

/// Asserts that a READ of a file of a tree whose L2 list is known but whose session was never
/// opened (a tree prepared with `prepare_prefetch = "none"`, not yet mounted) opens the session,
/// with no read of the sidecar: the entry of the tree's pack is opened in the read path's store,
/// the READ waits on the engine for the file's cell, and is answered with the file's bytes once
/// the cell lands; the cache is not asked for the bytes. Catches a READ that fails `NFS3ERR_IO`
/// while the tree could be served.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_of_a_tree_with_no_open_session_opens_the_session_at_the_read() {
    let live = Live::new("nfs-engine-no-session").await;
    let served = Served::in_process("nfs-engine-no-session-served", 1 << 30, 1 << 40);
    assert!(live.cache.serve_trees(served.trees.clone()));
    let request = live.bench.image_request(vec![fs_at("jobs")]);
    let digest = request.digest;
    live.bench.store.create_image(request).expect("placed");
    let v2 = live.bench.image_bytes();
    let list = Arc::new(TreeListL2::open(sidecar_of(&live.bench.pack, &v2)).unwrap());
    served.trees.known(digest, "jobs", Arc::clone(&list));
    assert!(served.trees.at("jobs").is_none(), "no session is open");
    let pack = PackId {
        key: list.pack_record(0).unwrap().key,
        root: list.pack_root(0).unwrap(),
    };
    served.engine.park(pack.clone());
    let fs = Arc::new(fs_over(Arc::clone(&live.core), endless()));
    let mut here = ino::ROOT;
    for part in ["jobs", "bin", "tool"] {
        here = fs.lookup(here, &part.as_bytes().into()).await.unwrap();
    }
    let reading = tokio::spawn({
        let fs = Arc::clone(&fs);
        async move { fs.read(here, 0, 1 << 16).await }
    });
    until(|| served.engine.parked(&pack) == 1);
    assert!(served.trees.at("jobs").is_some(), "the session is open");
    assert_eq!(served.store.packs(), vec![pack.clone()]);
    let entry = served.store.entry(&pack).expect("the pack's entry");
    for cell in entry.claim(CellRun { first: 0, count: 1 }) {
        entry.publish(cell, live.bench.pack.bytes()).unwrap();
    }
    assert_eq!(served.engine.complete(&pack, WaitOutcome::Ready), 1);
    let (data, eof) = reading.await.unwrap().unwrap();
    assert_eq!(data, live.bench.pack.content(0).to_vec());
    assert!(eof);
    assert_eq!(fills(&live.cache), 0);
}
