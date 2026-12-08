//! Proves the bytes of every reply payload the library writes, as they reach the device through a
//! `Replier`: the out header with the payload's length, and each reply struct field for field.
//! Proves that the READDIR and READDIRPLUS lists pad each record to 8 bytes, stop at the
//! request's size, and refuse a name the kernel would refuse.
//!
//! Ports the tests of `src/ll/reply.rs` of fuser 0.18.0 (MIT; notice in `crates/tsfuse/FUSER-LICENSE.md`) byte for byte, with their Linux
//! vectors: empty, error, data, entry, attr, open, write, statfs, create and directory (its
//! lock, bmap, xattr_size and xattr_data tests are dropped: those opcodes are not implemented).
//!
//! Catches:
//! - a reply header whose length leaves out the payload, or an errno not negated;
//! - an entry or attribute reply with a validity's seconds and nanoseconds swapped, or a field
//!   of `fuse_attr` out of place;
//! - a directory record not padded to 8 bytes, with the wrong `DT_*` type, or a record that
//!   overflows the request's size or is half written;
//! - a `FUSE_NOTIFY_INVAL_INODE` message with a unique, a length or a code other than the
//!   kernel's, or its inode, offset and length out of place;
//! - an empty name, one with `/` or NUL, or one longer than the kernel's limit, written to a
//!   list (the kernel fails the whole READDIR on it).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

mod common;

use std::time::{Duration, UNIX_EPOCH};

use common::FakeDevice;
use tsfuse::abi::{
    Attr, AttrOut, DirPushError, Dirent, DirentBuf, DirentPlus, DirentPlusBuf, EntryKind, EntryOut,
    Kstatfs, NAME_MAX, OpenOut, StatfsOut, Timestamp, WriteOut,
};
use tsfuse::{Completion, Errno, Replier, Tokens};

/// The bytes one reply to request `0xdeadbeef` writes.
fn reply(answer: impl FnOnce(Replier) -> Completion) -> Vec<u8> {
    let tokens = Tokens::new();
    let device = FakeDevice::new();
    let done = answer(tokens.register(0xdead_beef, device.clone()));
    assert!(matches!(done, Completion::Written), "{done:?}");
    let raw = device.raw();
    assert_eq!(raw.len(), 1);
    raw[0].clone()
}

/// The attributes of fuser's reply tests: times `0x1234` s and `0x5678` ns, a regular file of
/// mode 0644.
fn attr(blksize: u32) -> Attr {
    let time = Timestamp::from_system_time(UNIX_EPOCH + Duration::new(0x1234, 0x5678));
    Attr {
        ino: 0x11,
        size: 0x22,
        blocks: 0x33,
        atime: time.wire_secs(),
        mtime: time.wire_secs(),
        ctime: time.wire_secs(),
        atimensec: time.nsecs,
        mtimensec: time.nsecs,
        ctimensec: time.nsecs,
        mode: 0o100_644,
        nlink: 0x55,
        uid: 0x66,
        gid: 0x77,
        rdev: 0x88,
        blksize,
        flags: 0,
    }
}

const TTL: Duration = Duration::new(0x8765, 0x4321);

#[test]
fn reply_empty() {
    assert_eq!(
        reply(|r| r.ok(&[])),
        vec![
            0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x00, 0x00,
            0x00, 0x00,
        ],
    );
}

#[test]
fn reply_error() {
    assert_eq!(
        reply(|r| r.error(Errno(66))),
        vec![
            0x10, 0x00, 0x00, 0x00, 0xbe, 0xff, 0xff, 0xff, 0xef, 0xbe, 0xad, 0xde, 0x00, 0x00,
            0x00, 0x00,
        ],
    );
}

#[test]
fn reply_data() {
    assert_eq!(
        reply(|r| r.ok(&[&[0xde, 0xad, 0xbe, 0xef]])),
        vec![
            0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x00, 0x00,
            0x00, 0x00, 0xde, 0xad, 0xbe, 0xef,
        ],
    );
}

#[test]
fn reply_entry() {
    let mut expected = vec![
        0x88, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x00, 0x00, 0x00,
        0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xaa, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x65, 0x87, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x65, 0x87, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x21, 0x43, 0x00, 0x00, 0x21, 0x43, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x22, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x33, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x34, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x34, 0x12,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x34, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x78,
        0x56, 0x00, 0x00, 0x78, 0x56, 0x00, 0x00, 0x78, 0x56, 0x00, 0x00, 0xa4, 0x81, 0x00, 0x00,
        0x55, 0x00, 0x00, 0x00, 0x66, 0x00, 0x00, 0x00, 0x77, 0x00, 0x00, 0x00, 0x88, 0x00, 0x00,
        0x00,
    ];
    expected.extend([0xbb, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    expected[0] = expected.len() as u8;

    let entry = EntryOut::new(0x11, 0xaa, TTL, TTL, attr(0xbb));
    assert_eq!(reply(|r| r.ok(&[entry.as_bytes()])), expected);
}

#[test]
fn reply_attr() {
    let mut expected = vec![
        0x70, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x00, 0x00, 0x00,
        0x00, 0x65, 0x87, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x21, 0x43, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x22, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x33, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x34, 0x12, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x34, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x34, 0x12, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x78, 0x56, 0x00, 0x00, 0x78, 0x56, 0x00, 0x00, 0x78, 0x56,
        0x00, 0x00, 0xa4, 0x81, 0x00, 0x00, 0x55, 0x00, 0x00, 0x00, 0x66, 0x00, 0x00, 0x00, 0x77,
        0x00, 0x00, 0x00, 0x88, 0x00, 0x00, 0x00,
    ];
    expected.extend_from_slice(&[0xbb, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    expected[0] = expected.len() as u8;

    let out = AttrOut::new(TTL, attr(0xbb));
    assert_eq!(reply(|r| r.ok(&[out.as_bytes()])), expected);
}

#[test]
fn reply_open() {
    let expected = vec![
        0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x00, 0x00, 0x00,
        0x00, 0x22, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x33, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ];
    let out = OpenOut {
        fh: 0x1122,
        open_flags: 0x33,
        backing_id: 0,
    };
    assert_eq!(reply(|r| r.ok(&[out.as_bytes()])), expected);
}

#[test]
fn reply_write() {
    let expected = vec![
        0x18, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x00, 0x00, 0x00,
        0x00, 0x22, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    let out = WriteOut {
        size: 0x1122,
        padding: 0,
    };
    assert_eq!(reply(|r| r.ok(&[out.as_bytes()])), expected);
}

#[test]
fn reply_statfs() {
    let expected = vec![
        0x60, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x00, 0x00, 0x00,
        0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x22, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x33, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x55, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x66, 0x00, 0x00, 0x00,
        0x77, 0x00, 0x00, 0x00, 0x88, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    let out = StatfsOut {
        st: Kstatfs {
            blocks: 0x11,
            bfree: 0x22,
            bavail: 0x33,
            files: 0x44,
            ffree: 0x55,
            bsize: 0x66,
            namelen: 0x77,
            frsize: 0x88,
            ..Kstatfs::default()
        },
    };
    assert_eq!(reply(|r| r.ok(&[out.as_bytes()])), expected);
}

#[test]
fn reply_create() {
    let mut expected = vec![
        0x98, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x00, 0x00, 0x00,
        0x00, 0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xaa, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x65, 0x87, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x65, 0x87, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x21, 0x43, 0x00, 0x00, 0x21, 0x43, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x22, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x33, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x34, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x34, 0x12,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x34, 0x12, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x78,
        0x56, 0x00, 0x00, 0x78, 0x56, 0x00, 0x00, 0x78, 0x56, 0x00, 0x00, 0xa4, 0x81, 0x00, 0x00,
        0x55, 0x00, 0x00, 0x00, 0x66, 0x00, 0x00, 0x00, 0x77, 0x00, 0x00, 0x00, 0x88, 0x00, 0x00,
        0x00, 0xbb, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xcc, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ];
    let insert_at = expected.len() - 16;
    expected.splice(
        insert_at..insert_at,
        vec![0xdd, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    );
    expected[0] = expected.len() as u8;

    let entry = EntryOut::new(0x11, 0xaa, TTL, TTL, attr(0xdd));
    let open = OpenOut {
        fh: 0xbb,
        open_flags: 0xcc,
        backing_id: 0,
    };
    assert_eq!(
        reply(|r| r.ok(&[entry.as_bytes(), open.as_bytes()])),
        expected
    );
}

#[test]
fn reply_directory() {
    let expected = vec![
        0x50, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xef, 0xbe, 0xad, 0xde, 0x00, 0x00, 0x00,
        0x00, 0xbb, 0xaa, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x68, 0x65, 0x6c, 0x6c, 0x6f,
        0x00, 0x00, 0x00, 0xdd, 0xcc, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x77, 0x6f, 0x72,
        0x6c, 0x64, 0x2e, 0x72, 0x73,
    ];
    let mut buf = DirentBuf::new(4096);
    buf.push(0xaabb, 1, EntryKind::Directory, b"hello").unwrap();
    buf.push(0xccdd, 2, EntryKind::File, b"world.rs").unwrap();
    assert_eq!(reply(|r| r.ok(&[buf.as_bytes()])), expected);
}

#[test]
fn entry_kinds_are_their_dt_values() {
    assert_eq!(EntryKind::Directory.dtype(), 4);
    assert_eq!(EntryKind::File.dtype(), 8);
    assert_eq!(EntryKind::Symlink.dtype(), 10);
}

#[test]
fn a_directory_list_stops_at_the_request_size_and_is_left_whole() {
    // Two records of 32 bytes fit 64 exactly; a third does not fit, and the list is unchanged.
    let mut buf = DirentBuf::new(64);
    assert!(buf.as_bytes().is_empty());
    buf.push(1, 1, EntryKind::File, b"a").unwrap();
    buf.push(2, 2, EntryKind::Symlink, b"12345678").unwrap();
    assert_eq!(buf.as_bytes().len(), 64);
    let before = buf.clone();
    assert_eq!(
        buf.push(3, 3, EntryKind::File, b"c"),
        Err(DirPushError::Full)
    );
    assert_eq!(buf, before);
    // A record of 33 bytes is padded to 40, and does not fit 39.
    let mut small = DirentBuf::new(39);
    assert_eq!(
        small.push(1, 1, EntryKind::File, b"123456789"),
        Err(DirPushError::Full)
    );
    let mut fits = DirentBuf::new(40);
    fits.push(1, 1, EntryKind::File, b"123456789").unwrap();
    let rec = fits.as_bytes();
    assert_eq!(rec.len(), 40);
    let (head, rest) = Dirent::read_prefix(rec).unwrap();
    assert_eq!(
        head,
        Dirent {
            ino: 1,
            off: 1,
            namelen: 9,
            typ: 8
        }
    );
    assert_eq!(rest, b"123456789\0\0\0\0\0\0\0");
    // A size below one record holds nothing.
    assert_eq!(
        DirentBuf::new(0).push(1, 1, EntryKind::File, b"a"),
        Err(DirPushError::Full)
    );
}

#[test]
fn a_name_the_kernel_refuses_is_not_written() {
    let long = vec![b'x'; NAME_MAX + 1];
    let longest = vec![b'x'; NAME_MAX];
    for (name, ok) in [
        (&b""[..], false),
        (&b"a/b"[..], false),
        (&b"a\0b"[..], false),
        (&long[..], false),
        (&longest[..], true),
        (&b".."[..], true),
    ] {
        let mut buf = DirentBuf::new(1 << 16);
        let mut plus = DirentPlusBuf::new(1 << 16);
        let want = if ok {
            Ok(())
        } else {
            Err(DirPushError::InvalidName)
        };
        assert_eq!(buf.push(1, 1, EntryKind::File, name), want);
        assert_eq!(
            plus.push(1, 1, EntryKind::File, name, EntryOut::default()),
            want
        );
        assert_eq!(buf.as_bytes().is_empty(), !ok);
        assert_eq!(plus.as_bytes().is_empty(), !ok);
    }
    assert_eq!(NAME_MAX, 1024);
    assert_eq!(
        DirPushError::InvalidName.to_string(),
        "the directory entry's name is empty, too long, or holds '/' or NUL"
    );
    assert_eq!(
        DirPushError::Full.to_string(),
        "the directory entry does not fit in the reply"
    );
}

#[test]
fn a_readdirplus_record_is_the_entry_then_the_dirent_then_the_padded_name() {
    let entry = EntryOut::new(
        0x42,
        7,
        Duration::from_secs(3600),
        Duration::new(1, 5),
        attr(4096),
    );
    let dot = EntryOut::default(); // nodeid 0: the name only
    let mut buf = DirentPlusBuf::new(4096);
    buf.push(0x42, 1, EntryKind::Directory, b"sub", entry)
        .unwrap();
    buf.push(1, 2, EntryKind::Directory, b"..", dot).unwrap();
    let bytes = buf.as_bytes();
    // 152 + 3 = 155, padded to 160; 152 + 2 = 154, padded to 160.
    assert_eq!(bytes.len(), 320);
    let (first, rest) = DirentPlus::read_prefix(bytes).unwrap();
    assert_eq!(first.entry_out, entry);
    assert_eq!(
        (
            first.entry_out.entry_valid,
            first.entry_out.entry_valid_nsec
        ),
        (3600, 0)
    );
    assert_eq!(
        (first.entry_out.attr_valid, first.entry_out.attr_valid_nsec),
        (1, 5)
    );
    assert_eq!(
        first.dirent,
        Dirent {
            ino: 0x42,
            off: 1,
            namelen: 3,
            typ: 4
        }
    );
    assert_eq!(&rest[..8], b"sub\0\0\0\0\0");
    let (second, rest) = DirentPlus::read_prefix(&rest[8..]).unwrap();
    assert_eq!(second.entry_out.nodeid, 0);
    assert_eq!((second.dirent.ino, second.dirent.off), (1, 2));
    assert_eq!(rest, b"..\0\0\0\0\0\0");

    // A third does not fit 320 + 160 in 479 bytes, and the list is unchanged.
    let mut tight = DirentPlusBuf::new(479);
    tight
        .push(0x42, 1, EntryKind::Directory, b"sub", entry)
        .unwrap();
    tight.push(1, 2, EntryKind::Directory, b"..", dot).unwrap();
    let before = tight.clone();
    assert_eq!(
        tight.push(5, 3, EntryKind::File, b"x", entry),
        Err(DirPushError::Full)
    );
    assert_eq!(tight, before);
}

/// A `FUSE_NOTIFY_INVAL_INODE` message is the out header (length 40, the code 2 where a reply has
/// its error, unique 0) and the inode, the offset and the length, each 64 bits little-endian; a
/// negative offset (the attributes alone) is written as itself.
#[test]
fn an_inval_inode_notification_is_its_header_and_three_words() {
    let message = tsfuse::abi::inval_inode(0x0102_0304_0506_0708, 4096, 0);
    let mut want = vec![40, 0, 0, 0, 2, 0, 0, 0];
    want.extend_from_slice(&[0; 8]);
    want.extend_from_slice(&[8, 7, 6, 5, 4, 3, 2, 1]);
    want.extend_from_slice(&[0, 16, 0, 0, 0, 0, 0, 0]);
    want.extend_from_slice(&[0; 8]);
    assert_eq!(message.to_vec(), want);
    let attrs = tsfuse::abi::inval_inode(7, -1, 0);
    assert_eq!(attrs[24..32], [0xff; 8]);
    assert_eq!(tsfuse::abi::notify::INVAL_INODE, 2);
}
