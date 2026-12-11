//! `TreeFs`: a tree mount on `tsfuse` (`docs/design/fetch-cache-serve.md`, 5.2 and 5.3, section
//! 18 row T-F8), the adapter of a [`Tree`] of `tierstore-tree` onto [`tsfuse::Fs`]. One mount
//! serves one tree: the mount's root is the tree's root, and an inode number is the entry's index
//! in the image plus one (the root is index 0, FUSE's root inode 1), so FORGET and BATCH_FORGET
//! change nothing and need no answer (the session does not pass them on).
//!
//! The opcodes (5.2, "Tree mount"):
//! - LOOKUP, GETATTR, READLINK: from the mapped image, inline. A name that is not there is a
//!   lookup answered with inode 0, which the kernel keeps as a negative entry; every entry and
//!   attribute is valid for [`TREE_TTL`] (the tree is immutable), with one size and one mtime
//!   ([`FIXED_MTIME`]) per node, so the kernel never drops the page cache of a file (K19).
//! - READDIR, READDIRPLUS: `.`, `..`, then the directory's children in name order, encoded
//!   straight from their records; the offset of an entry is its position plus one.
//! - OPEN and OPENDIR: `ENOSYS`, every one. The session negotiated `NO_OPEN_SUPPORT` and
//!   `NO_OPENDIR_SUPPORT`, so the first `ENOSYS` stops the kernel sending them; every one that
//!   arrives before it lands is answered the same (K18). The kernel then keeps a file's page cache
//!   across opens and sends no RELEASE; RELEASE and RELEASEDIR are answered if they come. FLUSH
//!   and FSYNC are `ENOSYS` (the kernel stops sending them too).
//! - READ: the reader protocol of 5.1 through [`Tree::read`], the bytes staged by the session's
//!   [`ReplyPath`] (splice above its threshold, `pread` below), committed only after the
//!   post-read recheck. A read whose cells are not all `present` (or changed while read) is
//!   [`Handled::Parked`]: a task on the parker runtime waits ([`Tree::wait`]) and reads again
//!   from the start, and its reply goes to the request's own device. An INTERRUPT ends the wait
//!   (the session answered `EINTR`). A READ answered `EIO`, at once or after its wait, is handed
//!   with why to the mount's hook, if it has one: the node's mount says it on stderr
//!   (`node_fs.rs`), where a parked READ waits for the fetch engine's answer within the bounds of
//!   `InProcess::parker`; a tree mount has no hook and no bound. A hand-over cuts a parked READ to
//!   `fs.fetch_timeout` only where the kernel cannot send requests again; where it can, the READ
//!   keeps its bound and the successor parks it again with its own.
//! - The lost path (4.6): a wait answered `lost` marks the tree lost; every parked read of the
//!   tree, whatever pack it waits on, is answered `EIO`, and from then on every READ, STATFS,
//!   READDIR and READDIRPLUS is answered `EIO` until the mount is released (the tree dropped).
//!   A job's after-exit check reads that `EIO` as an unreadable input, and the job is retried.
//!   LOOKUP, GETATTR and READLINK keep answering from the image, which is intact.
//! - STATFS: what the tree mount on fuser answers (no blocks, blocks of 512, names of 255).
//! - SETATTR, MKDIR, UNLINK, RENAME, WRITE, CREATE: `EROFS`. Anything else: `ENOSYS`.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tierstore_fetch_api::list::NodeIndex;
use tierstore_tree::{
    NAME_MAX, Node, NodeKind, ReadFailure, ReadStep, Stage, Staged, Tree, Wait, Waited,
};
use tsfuse::abi::{
    Attr, AttrOut, DirentBuf, DirentPlusBuf, EntryKind, EntryOut, Kstatfs, Operation, ReadIn,
    StatfsOut,
};
use tsfuse::{
    CancelToken, Completion, Errno, FillFailed, Filled, Fs, Handled, Replier, ReplyPath, Request,
};

use super::core::{FIXED_MTIME, TREE_TTL};
use super::pages::{Hold, Holds};

/// `ENOENT`.
const ENOENT: Errno = Errno(2);
/// `ENOTDIR`.
const ENOTDIR: Errno = Errno(20);
/// `EISDIR`.
const EISDIR: Errno = Errno(21);
/// `EINVAL`.
const EINVAL: Errno = Errno(22);
/// `EROFS`.
const EROFS: Errno = Errno(30);

/// `S_IFDIR`, `S_IFREG` and `S_IFLNK`: the type bits of `st_mode`.
const S_IFDIR: u32 = 0o040_000;
const S_IFREG: u32 = 0o100_000;
const S_IFLNK: u32 = 0o120_000;

/// The counts of a tree mount's answers that the tree's own counts do not have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::server) struct TreeFsStats {
    /// OPEN and OPENDIR answered `ENOSYS`.
    pub opens_refused: u64,
    /// READs answered from the parker runtime, after a wait.
    pub parked_answered: u64,
}

/// A tree mount: the adapter of a [`Tree`] onto [`Fs`].
#[derive(Debug)]
pub(in crate::server) struct TreeFs {
    tree: Arc<Tree>,
    reads: TreeReads,
    owner: (u32, u32),
    opens_refused: AtomicU64,
}

/// What the READs of a session do with a READ answered `EIO`: called with the file's inode, the
/// READ's offset and why. The node's mount says it on stderr (`Core::unreadable`); a tree mount
/// does nothing with it.
pub(in crate::server) type SayEio = Arc<dyn Fn(u64, u64, &str) + Send + Sync>;

/// The READs of a session's trees: their replies go through the session's reply path, and a READ
/// that waits for its cells is parked on the parker runtime until its wait ends, or, with a
/// bound, at most that long, and then answered `EIO`. The node's mount reads the files of the
/// trees served from the read path through it (`node_fs.rs`), with a bound past the time the
/// fetch engine keeps asking an unavailable store for the cells (`InProcess::parker`), so that it
/// is the engine's answer that ends the wait; a tree mount has none. Every READ answered `EIO`, at
/// once or after its wait, is handed to `say` with why, if there is one.
#[derive(Clone)]
pub(in crate::server) struct TreeReads {
    reply: Arc<ReplyPath>,
    parker: tokio::runtime::Handle,
    bounds: Bounds,
    say: Option<SayEio>,
    answered: Arc<AtomicU64>,
    parked: Arc<Parked>,
    /// When the drain or the settle that runs began ([`TreeReads::drain`],
    /// [`TreeReads::settle_begins`]); none while none runs.
    draining: Arc<tokio::sync::watch::Sender<Option<tokio::time::Instant>>>,
    /// Whether the READs parked are left to a hand-over's successor ([`TreeReads::leave`]).
    leaving: Arc<tokio::sync::watch::Sender<bool>>,
    /// What holds the notifications of a file's pages while a READ of it is parked, if any
    /// ([`TreeReads::holding`]).
    holds: Option<Holds>,
}

/// The bounds of a parked READ's wait: the longest from when it parked, and the longest once a
/// drain began (a hand-over on a connection that cannot send requests again), from when it parked
/// or from the drain's start if it parked after it (`TreeReads::drain`); none, no bound.
pub(in crate::server) type Bounds = (Option<std::time::Duration>, Option<std::time::Duration>);

impl std::fmt::Debug for TreeReads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TreeReads")
            .field("bounds", &self.bounds)
            .field("answered", &self.answered)
            .finish_non_exhaustive()
    }
}

/// The READs parked now, which a drain waits for.
#[derive(Debug, Default)]
struct Parked {
    count: std::sync::Mutex<u64>,
    none: std::sync::Condvar,
}

/// One READ parked: counted while it lives.
struct ParkedGuard(Arc<Parked>);

impl Parked {
    fn enter(self: &Arc<Self>) -> ParkedGuard {
        *self
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
        ParkedGuard(Arc::clone(self))
    }
}

impl Drop for ParkedGuard {
    fn drop(&mut self) {
        let mut count = self
            .0
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *count -= 1;
        self.0.none.notify_all();
    }
}

impl TreeReads {
    /// The READs of a session whose replies go through `reply`, parked on `parker`, each waiting
    /// within its `bounds`, and each answered `EIO` handed to `say`, if one is given.
    pub(in crate::server) fn new(
        reply: Arc<ReplyPath>,
        parker: tokio::runtime::Handle,
        bounds: Bounds,
        say: Option<SayEio>,
    ) -> Self {
        Self {
            reply,
            parker,
            bounds,
            say,
            answered: Arc::new(AtomicU64::new(0)),
            parked: Arc::new(Parked::default()),
            draining: Arc::new(tokio::sync::watch::Sender::new(None)),
            leaving: Arc::new(tokio::sync::watch::Sender::new(false)),
            holds: None,
        }
    }

    /// These READs, each parked one holding the notifications of its file's pages through `holds`
    /// (`pages.rs`): the node's mount's, whose core has the kernel drop pages.
    pub(super) fn holding(mut self, holds: Holds) -> Self {
        self.holds = Some(holds);
        self
    }

    /// READ of `arg` of the file `node` of `tree` (inode `ino`), answered now or parked.
    pub(in crate::server) fn read(
        &self,
        tree: &Arc<Tree>,
        (node, ino): (NodeIndex, u64),
        arg: ReadIn,
        replier: Replier,
    ) -> Handled {
        let cancel = replier.cancel_token();
        match read_once(tree, &self.reply, node, &arg, replier) {
            Next::Done => Handled::Done,
            Next::Failed(why) => {
                say(self.say.as_ref(), (ino, arg.offset), &why);
                Handled::Done
            }
            Next::Park(replier, wait) => {
                let read = ParkedRead {
                    tree: Arc::clone(tree),
                    path: Arc::clone(&self.reply),
                    node,
                    ino,
                    arg,
                    cancel,
                    answered: Arc::clone(&self.answered),
                    bounds: self.bounds,
                    draining: self.draining.subscribe(),
                    leaving: self.leaving.subscribe(),
                    say: self.say.clone(),
                    _held: self.holds.as_ref().map(|holds| holds.hold(ino)),
                    _parked: self.parked.enter(),
                };
                self.parker.spawn(parked(read, replier, wait));
                Handled::Parked
            }
        }
    }

    /// The parked READs answered.
    pub(in crate::server) fn answered(&self) -> u64 {
        self.answered.load(Ordering::Relaxed)
    }

    /// Begins a hand-over's settle on a connection that cannot send requests again: from now each
    /// READ parked is answered by its drain's bound from when it parked, or from now if it parks
    /// later, if not sooner by its own bound, until [`TreeReads::settle`] returns. Where the kernel
    /// can, the settle does not call it and the READs keep their own bound.
    pub(in crate::server) fn settle_begins(&self) -> &Self {
        self.draining
            .send_replace(Some(tokio::time::Instant::now()));
        self
    }

    /// Waits, on a connection that cannot send requests again, until no READ is parked, or until
    /// `rest`, the time left of the hand-over's settle ([`TreeReads::settle_begins`]), is none:
    /// whether none is parked. A READ parked after this
    /// returns waits by its first bound again.
    pub(in crate::server) fn settle(&self, rest: &dyn Fn() -> std::time::Duration) -> bool {
        let mut count = self
            .parked
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let settled = loop {
            if *count == 0 {
                break true;
            }
            let left = rest();
            if left.is_zero() {
                break false;
            }
            count = self
                .parked
                .none
                .wait_timeout(count, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        };
        drop(count);
        self.draining.send_replace(None);
        settled
    }

    /// Returns once no READ is parked, on a connection that cannot send requests again: each is
    /// answered by its bound or by its drain's bound, whichever is sooner, both from when it
    /// parked. A READ parked after this returns waits by
    /// its first bound again.
    pub(in crate::server) fn drain(&self) {
        self.draining
            .send_replace(Some(tokio::time::Instant::now()));
        let mut count = self
            .parked
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *count > 0 {
            count = self
                .parked
                .none
                .wait(count)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        drop(count);
        self.draining.send_replace(None);
    }

    /// Ends every READ parked now, unanswered, and returns how many: for a hand-over's successor
    /// that asks the kernel to send them again, once the readers stopped, after which a READ
    /// dropped unanswered writes nothing (`tsfuse::Replier`). Waiting on here by its own bound, a
    /// READ would hold the session of its tree, and with it the hand-off of the trees and of the
    /// cache's write role, which the successor's lookups of placements wait for.
    pub(in crate::server) fn leave(&self) -> u64 {
        let mut count = self
            .parked
            .count
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let left = *count;
        self.leaving.send_replace(true);
        while *count > 0 {
            count = self
                .parked
                .none
                .wait(count)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        drop(count);
        self.leaving.send_replace(false);
        left
    }
}

/// A READ's reply being built: the session's reply path and the request's replier.
struct Reply<'p> {
    path: &'p ReplyPath,
    replier: Replier,
}

/// The bytes of a READ staged in the reply path, not yet written to the device.
struct Filling<'p> {
    path: &'p ReplyPath,
    filled: Filled<'p>,
}

impl<'p> Stage for Reply<'p> {
    type Staged = Filling<'p>;
    type Error = FillFailed;

    fn fill(
        self,
        data: std::os::fd::BorrowedFd<'_>,
        offset: u64,
        len: usize,
    ) -> Result<Filling<'p>, FillFailed> {
        let path = self.path;
        let filled = path.fill(self.replier, data, offset, len)?;
        // The reader asks only for bytes its cells say are in the data file: one that ends first
        // is failed, since a short reply inside the file's size is taken by the kernel as the end
        // of the file and the rest of its page is read as zeros.
        let got = filled.len();
        if got < len {
            return Err(FillFailed {
                replier: filled.discard(),
                error: std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    format!(
                        "the data file ended at {got} of the {len} bytes asked for at {offset}"
                    ),
                ),
            });
        }
        Ok(Filling { path, filled })
    }
}

impl<'p> Staged for Filling<'p> {
    type Back = Reply<'p>;
    type Committed = Completion;

    fn commit(self) -> Completion {
        self.filled.commit()
    }

    fn discard(self) -> Reply<'p> {
        Reply {
            path: self.path,
            replier: self.filled.discard(),
        }
    }
}

/// The errno of a failed read, and why for one answered `EIO`.
fn read_errno(failure: &ReadFailure) -> (Errno, Option<String>) {
    match failure {
        ReadFailure::NotFound => (ENOENT, None),
        ReadFailure::NotAFile => (EISDIR, None),
        ReadFailure::Bad { cell } => (Errno::EIO, Some(format!("its cell {cell} is bad"))),
        ReadFailure::Lost => (Errno::EIO, Some(LOST.to_owned())),
        ReadFailure::Broken(error) => (Errno::EIO, Some(broken(error))),
    }
}

/// Why a READ of a tree that is lost is answered `EIO`.
const LOST: &str = "the tree is lost";

/// Why a READ whose bytes could not be staged for its reply is answered `EIO`.
const UNSTAGED: &str = "its bytes could not be staged for the reply";

/// Why a READ of a pack that cannot be read is answered `EIO`: `error`.
fn broken(error: &impl std::fmt::Display) -> String {
    format!("its pack cannot be read: {error}")
}

/// Why a parked READ whose wait was answered `waited` is answered `EIO`; none for
/// [`Waited::Retry`], when it reads again.
fn waited_why(waited: &Waited) -> Option<String> {
    match waited {
        Waited::Retry => None,
        Waited::Eio { cell } => Some(format!("the fill of its cell {cell} failed")),
        Waited::Lost => Some(LOST.to_owned()),
        Waited::Broken(error) => Some(broken(error)),
    }
}

/// Hands the READ at `offset` of the file `ino`, answered `EIO` for `why`, to `say`, if any.
fn say(say: Option<&SayEio>, (ino, offset): (u64, u64), why: &str) {
    if let Some(say) = say {
        say(ino, offset, why);
    }
}

/// Answers with `result`'s payload, or its errno. A device error is a connection that is gone:
/// there is no one to tell.
fn answer(replier: Replier, result: Result<&[u8], Errno>) {
    let _ = match result {
        Ok(payload) => replier.ok(&[payload]),
        Err(errno) => replier.error(errno),
    };
}

/// What one step of a READ leaves to do.
enum Next {
    /// Answered.
    Done,
    /// Answered `EIO`, for this reason.
    Failed(String),
    /// Wait, then read again.
    Park(Replier, Wait),
}

/// Runs [`Tree::read`] once and answers whatever it ends in but a park.
fn read_once(
    tree: &Tree,
    path: &ReplyPath,
    node: NodeIndex,
    arg: &ReadIn,
    replier: Replier,
) -> Next {
    settle(tree.read(node, arg.offset, arg.size, Reply { path, replier }))
}

/// Answers what a [`Tree::read`] ended in but a park, and hands a park on.
fn settle(step: ReadStep<Reply<'_>>) -> Next {
    match step {
        ReadStep::Served(_) => Next::Done,
        ReadStep::Empty(reply) => {
            answer(reply.replier, Ok(&[]));
            Next::Done
        }
        ReadStep::Failed(reply, failure) => {
            let (errno, why) = read_errno(&failure);
            answer(reply.replier, Err(errno));
            why.map_or(Next::Done, Next::Failed)
        }
        ReadStep::FillFailed(failed) => {
            answer(failed.replier, Err(Errno::EIO));
            Next::Failed(format!("{UNSTAGED}: {}", failed.error))
        }
        ReadStep::Park(reply, wait) => Next::Park(reply.replier, wait),
    }
}

/// What a parked READ keeps while it waits: no buffer and no counter (4.8).
struct ParkedRead {
    tree: Arc<Tree>,
    path: Arc<ReplyPath>,
    node: NodeIndex,
    /// The file's inode, which a READ answered `EIO` is said with.
    ino: u64,
    arg: ReadIn,
    cancel: CancelToken,
    answered: Arc<AtomicU64>,
    /// The longest it waits, if it has a bound, and the longest once a drain began.
    bounds: Bounds,
    /// When the drain of the reads that runs began, if one does.
    draining: tokio::sync::watch::Receiver<Option<tokio::time::Instant>>,
    /// Whether the READs parked are left to a hand-over's successor.
    leaving: tokio::sync::watch::Receiver<bool>,
    say: Option<SayEio>,
    /// Kept until the READ was answered or left, after its answer: the notifications of its file's
    /// pages wait for it.
    _held: Option<Hold>,
    _parked: ParkedGuard,
}

/// A parked READ: waits, reads again, until it is answered, interrupted, the tree is lost or its
/// bound (if it has one) passes, when it is answered `EIO`; every `EIO` is handed to `say` with
/// why.
async fn parked(read: ParkedRead, mut replier: Replier, mut wait: Wait) {
    let ParkedRead {
        tree,
        path,
        node,
        ino,
        arg,
        cancel,
        answered,
        bounds,
        mut draining,
        mut leaving,
        say: said,
        _parked,
        // Bound after the guard of the count, so dropped before it: a notification its file's
        // READ held is asked for by the time a drain or a leave sees none parked.
        _held,
    } = read;
    let at = (ino, arg.offset);
    let mut end = End::of(bounds.0);
    let mut drained = false;
    loop {
        let waited = {
            let waiting = tree.wait(&wait);
            tokio::pin!(waiting);
            loop {
                tokio::select! {
                    waited = &mut waiting => break waited,
                    // The session answered the INTERRUPT with `EINTR`; the replier writes nothing
                    // more.
                    () = cancel.cancelled() => return,
                    // Left to the successor, which the kernel sends the READ to again: the
                    // replier, dropped, writes nothing.
                    _ = leaving.wait_for(|left| *left) => return,
                    // The end passed: the READ is answered as a fill that failed.
                    () = until(end.at) => {
                        answer(replier, Err(Errno::EIO));
                        say(said.as_ref(), at, &end.why());
                        answered.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    // A drain began, before the READ parked or since (or the reads went): the READ
                    // waits at most the drain's bound from when it parked, or from the drain's
                    // start if it parked after it.
                    began = draining.wait_for(Option::is_some), if !drained => {
                        drained = true;
                        end.drain(bounds.1, began.ok().and_then(|began| *began));
                    }
                }
            }
        };
        if let Some(why) = waited_why(&waited) {
            answer(replier, Err(Errno::EIO));
            say(said.as_ref(), at, &why);
            answered.fetch_add(1, Ordering::Relaxed);
            return;
        }
        match read_once(&tree, &path, node, &arg, replier) {
            Next::Done => {
                answered.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Next::Failed(why) => {
                say(said.as_ref(), at, &why);
                answered.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Next::Park(back, again) => {
                replier = back;
                wait = again;
            }
        }
    }
}

/// Resolves at `at`; never, with none.
async fn until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending::<()>().await,
    }
}

/// When a parked READ is answered `EIO` if its wait has not ended, and why: its bound after it
/// parked, or once a drain began (a hand-over on a connection that cannot send requests again) the
/// drain's bound after it parked (after the drain's start, if it parked after it), whichever is
/// sooner; never, with neither.
struct End {
    /// When the READ parked.
    parked: tokio::time::Instant,
    at: Option<tokio::time::Instant>,
    /// The bound that set `at`, and whether it is the drain's.
    by: (std::time::Duration, bool),
}

impl End {
    /// The end of a READ parked now with `bound`, if it has one.
    fn of(bound: Option<std::time::Duration>) -> Self {
        let now = tokio::time::Instant::now();
        Self {
            parked: now,
            at: bound.map(|bound| now + bound),
            by: (bound.unwrap_or_default(), false),
        }
    }

    /// A drain began at `began`: the end is `bound` from when the READ parked, or from `began` if
    /// it parked after it, if there is a bound and that is sooner. A READ that has waited `bound`
    /// already is answered at once. A hand-over cuts READs so only on a connection that cannot send
    /// requests again.
    fn drain(&mut self, bound: Option<std::time::Duration>, began: Option<tokio::time::Instant>) {
        let (Some(bound), Some(began)) = (bound, began) else {
            return;
        };
        let at = self.parked.min(began) + bound;
        if self.at.is_none_or(|end| at < end) {
            self.at = Some(at);
            self.by = (bound, true);
        }
    }

    /// Why a READ is answered `EIO` at the end.
    fn why(&self) -> String {
        let (bound, drain) = self.by;
        let of_drain = if drain {
            " of the drain of the reads"
        } else {
            ""
        };
        format!("the fetch of its cells did not answer within {bound:?}{of_drain}")
    }
}

impl TreeFs {
    /// The mount of `tree`: READ replies go through `reply` (the session's reply path), parked
    /// READs wait on `parker` (a runtime of the mount process, not a reader thread), and every
    /// node is owned by `owner` (uid, gid).
    pub(in crate::server) fn new(
        tree: Arc<Tree>,
        reply: Arc<ReplyPath>,
        parker: tokio::runtime::Handle,
        owner: (u32, u32),
    ) -> Self {
        Self {
            tree,
            reads: TreeReads::new(reply, parker, (None, None), None),
            owner,
            opens_refused: AtomicU64::new(0),
        }
    }

    /// Makes this mount's parked READs wait within `bounds` (none: no bound) and hand every READ
    /// answered `EIO` to `say`, as the node's mount reads the trees served from the read path.
    #[cfg(test)]
    pub(in crate::server) fn say_into(&mut self, bounds: Bounds, say: SayEio) {
        self.reads.bounds = bounds;
        self.reads.say = Some(say);
    }

    /// [`TreeReads::drain`] of this mount's READs.
    #[cfg(test)]
    pub(in crate::server) fn drain(&self) {
        self.reads.drain();
    }

    /// The counts of the mount's answers.
    pub(in crate::server) fn stats(&self) -> TreeFsStats {
        TreeFsStats {
            opens_refused: self.opens_refused.load(Ordering::Relaxed),
            parked_answered: self.reads.answered(),
        }
    }

    /// The entry of inode `nodeid`: index `nodeid - 1` of the image.
    fn node(&self, nodeid: u64) -> Result<Node, Errno> {
        nodeid
            .checked_sub(1)
            .and_then(|index| self.tree.image().node(NodeIndex(index)))
            .ok_or(ENOENT)
    }

    /// The number of `node`'s subdirectories.
    fn subdirs(&self, first: u64, count: u64) -> u32 {
        let image = self.tree.image();
        let dirs = (first..first.saturating_add(count))
            .filter_map(|child| image.node(NodeIndex(child)))
            .filter(|child| matches!(child.kind, NodeKind::Dir { .. }))
            .count();
        u32::try_from(dirs).unwrap_or(u32::MAX)
    }

    /// The attributes of `node`.
    fn attr(&self, node: &Node) -> Attr {
        let (kind, perm, size, nlink) = match node.kind {
            NodeKind::Dir { first, count } => (
                S_IFDIR,
                u32::from(node.mode),
                0,
                self.subdirs(first, count).saturating_add(2),
            ),
            NodeKind::File { size, .. } => (S_IFREG, u32::from(node.mode), size, 1),
            NodeKind::Symlink { len } => (S_IFLNK, 0o777, len, 1),
        };
        Attr {
            ino: node.index.0 + 1,
            size,
            blocks: size.div_ceil(512),
            atime: FIXED_MTIME,
            mtime: FIXED_MTIME,
            ctime: FIXED_MTIME,
            atimensec: 0,
            mtimensec: 0,
            ctimensec: 0,
            mode: kind | perm,
            nlink,
            uid: self.owner.0,
            gid: self.owner.1,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    /// The lookup reply of `node`.
    fn entry(&self, node: &Node) -> EntryOut {
        EntryOut::new(node.index.0 + 1, 0, TREE_TTL, TREE_TTL, self.attr(node))
    }

    fn lookup(&self, parent: u64, name: &[u8]) -> Result<EntryOut, Errno> {
        let parent = self.node(parent)?;
        let image = self.tree.image();
        Ok(
            match image
                .lookup(parent.index, name)
                .and_then(|child| image.node(child))
            {
                Some(child) => self.entry(&child),
                // Inode 0: `ENOENT`, kept by the kernel for the validity, as the tree never changes.
                None => {
                    let mut absent = EntryOut::new(0, 0, TREE_TTL, TREE_TTL, Attr::default());
                    absent.attr.nlink = 0;
                    absent
                }
            },
        )
    }

    fn readlink(&self, nodeid: u64) -> Result<Vec<u8>, Errno> {
        let node = self.node(nodeid)?;
        self.tree.image().read_link(&node).ok_or(EINVAL)
    }

    /// The entries of directory `nodeid` from position `arg.offset`, as many as fit `arg.size`.
    fn readdir(&self, nodeid: u64, arg: &ReadIn, plus: bool) -> Result<Vec<u8>, Errno> {
        if self.tree.is_lost() {
            return Err(Errno::EIO);
        }
        let dir = self.node(nodeid)?;
        let NodeKind::Dir { first, count } = dir.kind else {
            return Err(ENOTDIR);
        };
        let image = self.tree.image();
        let size = arg.size as usize;
        let (mut plain, mut with) = (DirentBuf::new(size), DirentPlusBuf::new(size));
        let end = count.saturating_add(2);
        let mut name = [0u8; NAME_MAX];
        for position in arg.offset..end {
            let (ino, kind, entry, label): (u64, EntryKind, EntryOut, &[u8]) = match position {
                0 => (nodeid, EntryKind::Directory, EntryOut::default(), b"."),
                1 => (
                    dir.parent.0 + 1,
                    EntryKind::Directory,
                    EntryOut::default(),
                    b"..",
                ),
                _ => {
                    let child = first
                        .checked_add(position - 2)
                        .and_then(|child| image.node(NodeIndex(child)))
                        .ok_or(Errno::EIO)?;
                    let kind = match child.kind {
                        NodeKind::Dir { .. } => EntryKind::Directory,
                        NodeKind::File { .. } => EntryKind::File,
                        NodeKind::Symlink { .. } => EntryKind::Symlink,
                    };
                    let label = image.name(&child, &mut name).ok_or(Errno::EIO)?;
                    (child.index.0 + 1, kind, self.entry(&child), label)
                }
            };
            let pushed = if plus {
                with.push(ino, position + 1, kind, label, entry)
            } else {
                plain.push(ino, position + 1, kind, label)
            };
            if pushed.is_err() {
                break;
            }
        }
        Ok(if plus {
            with.as_bytes()
        } else {
            plain.as_bytes()
        }
        .to_vec())
    }

    fn statfs(&self) -> Result<StatfsOut, Errno> {
        if self.tree.is_lost() {
            return Err(Errno::EIO);
        }
        Ok(StatfsOut {
            st: Kstatfs {
                bsize: 512,
                namelen: 255,
                ..Kstatfs::default()
            },
        })
    }

    fn read(&self, nodeid: u64, arg: ReadIn, replier: Replier) -> Handled {
        let Some(node) = nodeid.checked_sub(1).map(NodeIndex) else {
            answer(replier, Err(ENOENT));
            return Handled::Done;
        };
        self.reads.read(&self.tree, (node, nodeid), arg, replier)
    }
}

impl Fs for TreeFs {
    fn handle(&self, req: Request<'_>, replier: Replier) -> Handled {
        let nodeid = req.header.nodeid;
        let op = match Operation::parse(&req) {
            Ok(op) => op,
            Err(error) => {
                answer(replier, Err(error.errno()));
                return Handled::Done;
            }
        };
        match op {
            Operation::Read(arg) => return self.read(nodeid, arg, replier),
            Operation::Lookup { name } => match self.lookup(nodeid, name) {
                Ok(entry) => answer(replier, Ok(entry.as_bytes())),
                Err(errno) => answer(replier, Err(errno)),
            },
            Operation::Getattr(_) => match self.node(nodeid) {
                Ok(node) => answer(
                    replier,
                    Ok(AttrOut::new(TREE_TTL, self.attr(&node)).as_bytes()),
                ),
                Err(errno) => answer(replier, Err(errno)),
            },
            Operation::Readlink => {
                let target = self.readlink(nodeid);
                answer(replier, target.as_deref().map_err(|e| *e));
            }
            Operation::Readdir(arg) | Operation::Readdirplus(arg) => {
                let plus = matches!(op, Operation::Readdirplus(_));
                let listed = self.readdir(nodeid, &arg, plus);
                answer(replier, listed.as_deref().map_err(|e| *e));
            }
            Operation::Statfs => match self.statfs() {
                Ok(out) => answer(replier, Ok(out.as_bytes())),
                Err(errno) => answer(replier, Err(errno)),
            },
            Operation::Open(_) | Operation::Opendir(_) => {
                self.opens_refused.fetch_add(1, Ordering::Relaxed);
                answer(replier, Err(Errno::ENOSYS));
            }
            Operation::Release(_) | Operation::Releasedir(_) => answer(replier, Ok(&[])),
            Operation::Setattr(_)
            | Operation::Mkdir { .. }
            | Operation::Unlink { .. }
            | Operation::Rename { .. }
            | Operation::Write { .. }
            | Operation::Create { .. } => answer(replier, Err(EROFS)),
            _ => answer(replier, Err(Errno::ENOSYS)),
        }
        Handled::Done
    }
}

#[cfg(test)]
#[path = "tree_fs_harness.rs"]
mod tree_fs_harness;

#[cfg(test)]
#[path = "tree_fs_adapter_tests.rs"]
mod tree_fs_adapter_tests;

#[cfg(test)]
#[path = "tree_fs_tests.rs"]
mod tree_fs_tests;

#[cfg(test)]
#[path = "tree_fs_read_tests.rs"]
mod tree_fs_read_tests;

#[cfg(test)]
#[path = "tree_fs_kernel_tests.rs"]
mod kernel_tests;
