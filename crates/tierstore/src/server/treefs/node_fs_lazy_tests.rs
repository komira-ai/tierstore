//! The FUSE frontend over a tree of TSTR folder records mounted lazily (`core/lazy.rs`).

use super::{
    Wire, attr_out, cstr, entry_out, listing, names, op, open_in, open_out, read_in, reads,
};
use crate::server::treefs::ino;
use crate::server::treefs::testing_records::{self, C, asked_for};

/// Asserts that the FUSE frontend serves a tree of folder records beside a tree of manifests (the
/// one of [`Wire`], tree 1): a LOOKUP of `trees/<digest>`, then of `a`, `b` and `c`, each fetching
/// the record of its directory alone and answering the mode the record stores (`a` 0700, a
/// directory with a link count of 1); GETATTR, READDIR (by name), OPEN and READ of its entries; and
/// `ESTALE` for a node id of an entry this process was not told of, for GETATTR and LOOKUP, so
/// that the kernel looks its path up again.
#[test]
fn a_tree_of_folder_records_is_served_lazily() {
    let wire = Wire::new("nodefs-lazy");
    let tree = testing_records::sample(&wire.rig);
    let digest = tree.root.to_string();
    let root = entry_out(&wire.ask(op::LOOKUP, ino::TREES, &cstr(digest.as_bytes())));
    assert_eq!((root.nodeid, root.attr.mode), (ino::of(2, 0), 0o040_750));
    let a = entry_out(&wire.ask(op::LOOKUP, root.nodeid, &cstr(b"a")));
    assert_eq!((a.attr.mode, a.attr.nlink), (0o040_700, 1));
    let b = entry_out(&wire.ask(op::LOOKUP, a.nodeid, &cstr(b"b"))).nodeid;
    let c = entry_out(&wire.ask(op::LOOKUP, b, &cstr(b"c")));
    assert_eq!((c.attr.mode, c.attr.size), (0o100_644, C.len() as u64));
    let records: Vec<String> = [&tree.root, &tree.a, &tree.b].map(asked_for).into();
    assert_eq!(wire.rig.upstream.records(), records);
    let stat = attr_out(&wire.ask(op::GETATTR, c.nodeid, &[0; 16]));
    assert_eq!(stat.attr.ino, c.nodeid);

    let listed = wire.ask(op::READDIR, root.nodeid, &read_in(0, 0, 4096));
    let listed = listing(&listed.body, false);
    assert_eq!(names(&listed), [".", "..", "a", "e", "one.txt", "two.sh"]);
    assert_eq!((listed[1].ino, listed[2].ino), (ino::TREES, a.nodeid));

    let opened = open_out(&wire.ask(op::OPEN, c.nodeid, &open_in(0)));
    let read = wire.ask(op::READ, c.nodeid, &read_in(opened.fh, 0, 64));
    assert_eq!((read.error, read.body), (0, C.to_vec()));

    let unknown = ino::lazy(2, 7);
    let stale = reads(rustix::io::Errno::STALE);
    assert_eq!(wire.error(op::GETATTR, unknown, &[0; 16]), stale);
    assert_eq!(wire.error(op::LOOKUP, unknown, &cstr(b"x")), stale);
}
