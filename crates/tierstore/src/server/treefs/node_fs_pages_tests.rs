//! What `NodeFs` keeps of the pages the kernel holds of a file (`pages.rs`): the first open of a
//! file in a process drops them, a READ or an open answered `EIO` has the kernel drop them and
//! is said once for the file, and a READ is never answered with fewer bytes than it asks for
//! inside the file.

use super::*;
use crate::server::treefs::testing::{Logged, Node, logged};

/// A descriptor of the connection that records the notifications written to it, each as the
/// inode and the offset it drops from (negative: the attributes alone).
#[derive(Default)]
struct Told(Mutex<Vec<(u64, i64)>>);

impl ReplyDevice for Told {
    fn send(&self, parts: &[&[u8]]) -> std::io::Result<()> {
        let message = parts.concat();
        let word = |at: usize| u64::from_le_bytes(message[at..at + 8].try_into().unwrap());
        // `fuse_out_header`: the length, the notification's code where a reply has its error, and
        // unique 0; then `fuse_notify_inval_inode_out`, to the end of the file.
        assert_eq!(message.len(), 40);
        assert_eq!(message[..8], [40, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!((word(8), word(32)), (0, 0));
        let off = i64::from_le_bytes(message[24..32].try_into().unwrap());
        self.0.lock().unwrap().push((word(16), off));
        Ok(())
    }
}

impl Told {
    /// The notifications written so far, taken.
    fn take(&self) -> Vec<(u64, i64)> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// Has the core of `wire` tell its notifications to a [`Told`].
fn told(wire: &Wire) -> Arc<Told> {
    let told = Arc::new(Told::default());
    let device: Arc<dyn ReplyDevice> = told.clone();
    wire.rig.core.pages().notify_through(device).unwrap();
    told
}

/// A file of `content`, packed: a span of the cache file of the pack.
fn whole(content: &[u8]) -> Node {
    Node::File {
        content: content.to_vec(),
        exec: false,
        packed: true,
    }
}

/// The flags of the answer to an OPEN of `index`.
fn open_flags(wire: &Wire, index: u32) -> u32 {
    open_out(&wire.ask(op::OPEN, node(index), &open_in(0))).open_flags
}

/// Cuts the cache file of the pack to the first `len` bytes of the blob `bytes` in it: the file
/// ends there, so this blob ends at `len` and every blob after it is gone.
fn cut(wire: &Wire, bytes: &[u8], len: u64) {
    use std::os::unix::fs::PermissionsExt as _;
    let at = wire.rig.upstream.built.lock().unwrap().offsets[&sha(bytes)];
    let path = crate::server::local_cache::ranged_path(
        &wire.rig.cache,
        crate::server::treefs::testing::PACK,
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(at + len)
        .unwrap();
}

/// Asserts that the first open of a file in a process is answered without `FOPEN_KEEP_CACHE`,
/// after the kernel was told, inline, to drop the file's attributes (a notification of the
/// attributes alone), and that every later open of it keeps the cache and tells nothing: what
/// the kernel kept from before this process is dropped once, and what this process served is
/// kept. Each file is its own.
#[test]
fn the_first_open_of_a_file_drops_what_the_kernel_kept_and_later_opens_keep_it() {
    let wire = Wire::new("nodefs-pages-first");
    let told = told(&wire);
    assert_eq!(open_flags(&wire, TOOL), 0);
    assert_eq!(told.take(), [(node(TOOL), -1)]);
    assert_eq!(open_flags(&wire, TOOL), fopen::KEEP_CACHE);
    assert_eq!(open_flags(&wire, TOOL), fopen::KEEP_CACHE);
    assert_eq!(open_flags(&wire, CC), 0);
    wire.rig.core.pages().settled();
    assert_eq!(told.take(), [(node(CC), -1)]);
}

/// A device on which the kernel, as soon as it takes the answer to an OPEN, has the opener open
/// the file again through `fs`, as a process that reads a file whole, closes it and opens it again
/// does before the thread that wrote the answer goes on. It keeps the flags of both answers.
struct Reopening {
    fs: NodeFs,
    tokens: Tokens,
    first: Mutex<Vec<u32>>,
    again: Arc<Recorder>,
}

impl ReplyDevice for Reopening {
    fn send(&self, parts: &[&[u8]]) -> std::io::Result<()> {
        let reply = parse_reply(&parts.concat());
        self.first.lock().unwrap().push(open_out(&reply).open_flags);
        let bytes = request(op::OPEN, reply.unique + 1, node(TOOL), &open_in(0));
        let replier = self.tokens.register(reply.unique + 1, self.again.clone());
        if self.fs.handle(Request::parse(&bytes).unwrap(), replier) == Handled::Parked {
            until(|| self.fs.parked() == 0);
        }
        Ok(())
    }
}

/// Asserts that an open that keeps a file's pages may follow at once the answer to the open that
/// had the kernel drop them: when the opener opens the file again as soon as the kernel took the
/// first answer (here from inside its write, on the first open of the file, parked for its span),
/// the first is answered without `FOPEN_KEEP_CACHE` and the second with it, and the kernel is told
/// to drop the file's attributes once.
#[test]
fn an_open_right_after_the_answer_that_dropped_the_pages_keeps_them() {
    let wire = Wire::new("nodefs-pages-reopen");
    let told = told(&wire);
    let device = Arc::new(Reopening {
        fs: NodeFs::new(Arc::clone(&wire.rig.core), FETCHERS).unwrap(),
        tokens: Tokens::new(),
        first: Mutex::new(Vec::new()),
        again: Arc::new(Recorder::default()),
    });
    let bytes = request(op::OPEN, 1, node(TOOL), &open_in(0));
    let replier = wire.tokens.register(1, device.clone());
    if wire.fs.handle(Request::parse(&bytes).unwrap(), replier) == Handled::Parked {
        until(|| wire.fs.parked() == 0);
    }
    let again = std::mem::take(&mut *device.again.0.lock().unwrap());
    let flags: Vec<u32> = again
        .iter()
        .map(|reply| open_out(reply).open_flags)
        .collect();
    assert_eq!(*device.first.lock().unwrap(), [0]);
    assert_eq!(flags, [fopen::KEEP_CACHE]);
    assert_eq!(told.take(), [(node(TOOL), -1)]);
}

/// Asserts that an open whose answer the kernel did not take (the connection is gone) leaves the
/// file not vouched for: the kernel dropped nothing, so the next open is answered without
/// `FOPEN_KEEP_CACHE` and has the kernel drop the attributes again, and the one after it keeps
/// the pages.
#[test]
fn an_open_whose_answer_is_not_taken_leaves_the_file_not_vouched_for() {
    let wire = Wire::new("nodefs-pages-gone");
    let told = told(&wire);
    let lost = wire.deliver(Delivery::Gone, op::OPEN, node(TOOL), &open_in(0));
    assert!(lost.is_empty(), "{lost:?}");
    assert_eq!(told.take(), [(node(TOOL), -1)]);
    assert_eq!(open_flags(&wire, TOOL), 0);
    assert_eq!(told.take(), [(node(TOOL), -1)]);
    assert_eq!(open_flags(&wire, TOOL), fopen::KEEP_CACHE);
}

/// Asserts that a READ whose cache file ends before the bytes it asks for (cut to 4 of its 10
/// bytes after the open) is `EIO` with no bytes, never the 4 bytes the file has: that the kernel
/// is told to drop the file's pages and attributes once, at the first such READ; that the next
/// open of the file is answered without `FOPEN_KEEP_CACHE` and the one after it keeps it again;
/// and that the bytes the file still has read whole.
#[test]
fn a_read_that_cannot_be_answered_whole_is_eio_and_drops_what_the_kernel_kept() {
    let wire = Wire::new("nodefs-pages-short");
    let told = told(&wire);
    assert_eq!(open_flags(&wire, TOOL), 0);
    let fh = open_out(&wire.ask(op::OPEN, node(TOOL), &open_in(0))).fh;
    let _ = told.take();
    cut(&wire, b"tool bytes", 4);
    for (offset, size) in [(0, 10), (6, 4), (0, 4096)] {
        let read = wire.ask(op::READ, node(TOOL), &read_in(fh, offset, size));
        assert_eq!(
            (read.error, read.body),
            (reads(rustix::io::Errno::IO), vec![])
        );
    }
    wire.rig.core.pages().settled();
    assert_eq!(told.take(), [(node(TOOL), 0)]);
    let read = wire.ask(op::READ, node(TOOL), &read_in(fh, 0, 4));
    assert_eq!((read.error, read.body), (0, b"tool".to_vec()));
    assert_eq!(open_flags(&wire, TOOL), 0);
    assert_eq!(told.take(), [(node(TOOL), -1)]);
    assert_eq!(open_flags(&wire, TOOL), fopen::KEEP_CACHE);
}

/// Asserts that the first READ of each file answered `EIO` is said, though its tree has said a
/// failed read in the same second (the test's clock stands still) and the tree's other failed reads
/// are not: of two files of one tree whose pack is cut at the 4th byte of the first, the first READ
/// of `/one` is said, the second is not, and the first of `/two` is said, with its own file (which
/// the cut left none of), each at the pack offset of its file; and that the kernel is told to drop
/// each file once.
#[test]
fn the_first_read_of_each_file_answered_eio_is_said_whatever_its_tree_said() {
    let wire = Wire::over(
        "nodefs-pages-said",
        Built::of(vec![
            ("one", whole(b"one bytes")),
            ("two", whole(b"two bytes")),
        ]),
        false,
    );
    let told = told(&wire);
    let fhs = [1, 2].map(|index| open_out(&wire.ask(op::OPEN, node(index), &open_in(0))).fh);
    let _ = told.take();
    cut(&wire, b"one bytes", 4);
    let log = Logged::default();
    let guard = logged(&log, tracing::Level::WARN);
    for (index, fh) in [(1, fhs[0]), (1, fhs[0]), (2, fhs[1])] {
        let read = wire.ask(op::READ, node(index), &read_in(fh, 0, 9));
        assert_eq!(
            (read.error, read.body),
            (reads(rustix::io::Errno::IO), vec![])
        );
    }
    drop(guard);
    let text = log.text();
    let said: Vec<&str> = text.lines().collect();
    assert_eq!(said.len(), 2, "{text}");
    let at = |bytes: &[u8]| wire.rig.upstream.built.lock().unwrap().offsets[&sha(bytes)];
    for (line, path, had, from) in [
        (said[0], "/one", 4, at(b"one bytes")),
        (said[1], "/two", 0, at(b"two bytes")),
    ] {
        assert!(
            line.contains(&format!("tierstore fs: cannot read {path} in the tree ")),
            "{line}"
        );
        assert!(
            line.ends_with(&format!(
                ": the file ended at {had} of the 9 bytes asked for at {from}"
            )),
            "{line}"
        );
    }
    wire.rig.core.pages().settled();
    let mut dropped = told.take();
    dropped.sort_unstable();
    assert_eq!(dropped, [(node(1), 0), (node(2), 0)]);
}

/// Asserts that a READ of a handle the process before gave out whose fill the cache refuses for
/// space (a whole blob of 200,000 bytes, a cache of 100,000) is `EIO` with no bytes; that the
/// kernel is told at that READ to drop the file's pages and attributes, and not again when an
/// OPEN of it fails the same way after; and that a READ of a handle of the process before that is made again has the
/// kernel drop what it kept of that file, which this process did not serve.
#[test]
fn a_read_whose_fill_is_refused_for_space_is_eio_and_drops_what_the_kernel_kept() {
    let name = "nodefs-pages-space";
    let built = Built::of(vec![
        ("big", whole(&[7; 200_000])),
        ("small", whole(b"small")),
    ]);
    let wire = Wire::on(Rig::budgeted(name, built, 100_000), name, false);
    let told = told(&wire);
    let read = wire.ask(op::READ, node(1), &read_in(handle::make(7, 3), 0, 4096));
    assert_eq!(
        (read.error, read.body),
        (reads(rustix::io::Errno::IO), vec![])
    );
    wire.rig.core.pages().settled();
    assert_eq!(told.take(), [(node(1), 0)]);
    let refused = wire.error(op::OPEN, node(1), &open_in(0));
    assert_eq!(refused, reads(rustix::io::Errno::IO));
    wire.rig.core.pages().settled();
    assert_eq!(told.take(), []);
    let read = wire.ask(op::READ, node(2), &read_in(handle::make(7, 4), 0, 100));
    assert_eq!((read.error, read.body), (0, b"small".to_vec()));
    wire.rig.core.pages().settled();
    assert_eq!(told.take(), [(node(2), 0)]);
}
