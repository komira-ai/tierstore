# tierstore_fs

The FUSE adapter of the node's mount in the Mojo tierstore
(docs/design/mojo-tierstore.md, step T13 of section 6). It answers the
kernel's requests for the mount from the tree core of src/tierstore_trees, on
komira's `fuse`, as the Rust release's
`crates/tierstore/src/server/treefs/node_fs.rs` does.

- `NodeFs` answers one request on the descriptor that read it. LOOKUP,
  GETATTR, READLINK, OPENDIR, READDIR, READDIRPLUS, OPEN, READ, RELEASE and
  RELEASEDIR are the core's answers. A name that is not there is a negative
  entry, valid for as long as the core says. Every request that would change
  a tree gets `EROFS`. FLUSH, FSYNC and anything else get `ENOSYS`.
- An OPEN keeps the pages the kernel holds of a file (`FOPEN_KEEP_CACHE`)
  only where this process vouches for them (`Pages`). The first open of a
  file in a process, and the first one after an `EIO`, has the kernel drop
  the file's attributes first.
- `answer_init` agrees the INIT terms (komira's put terms, as the Rust mount
  asks for). `serve_reader` reads and answers one descriptor until the
  kernel sends DESTROY or the mount ends. `Readers` runs `fs.threads` of them,
  one thread each, on the mount's descriptor and clones of it.
- `FsMount.start` mounts `tierstore-fs` at `fs.mountpoint` with `nosuid`,
  `nodev` and `default_permissions`, and with `allow_other` only for jobs of
  another user. It answers INIT and starts the readers. `stop` unmounts and
  joins the readers.

The mount lock and the hand-over of a live mount (step T20), the put
directory (T14), the opens that wait on a fill, and the counts and metrics
come with the steps that port them.

A LOOKUP of `cc` in `bin` of the tests' sample tree, sent on a fake channel
(a socket pair in place of `/dev/fuse`), is answered with the entry the core
gives:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from fuse import EntryOut, Opcode
from tierstore_fs.testing import Rig, name_body

var rig = Rig("readme-lookup")
var reply = rig.ask(Opcode.LOOKUP.code(), rig.ino("files/bin"), name_body("cc"))
assert_equal(reply.errno, 0)
var entry = EntryOut.decode(reply.body)
assert_equal(entry.nodeid, rig.ino("files/bin/cc"))
assert_equal(entry.attr.mode, 0o100755)
assert_equal(entry.attr.size, 3000)
```

`buck2 build //src/tierstore_fs:tierstore_fs` runs every test of
`test_srcs` and the example above, and makes the package only once they all
pass.
