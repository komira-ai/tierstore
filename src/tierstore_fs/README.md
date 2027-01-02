# tierstore_fs

The FUSE adapter of the node's mount in the Mojo tierstore
(docs/design/mojo-tierstore.md, step T13 of section 6), with the put
directory and the put ingest (step T14), and its NFS front on macOS (step
T15, at the end of this file). It answers the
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
  A thread that cannot be started has the connection ended (`MountEnd`
  unmounts the mount, or aborts its connection) and the readers started
  joined before the failure is raised.
- `FsMount.start` mounts `tierstore-fs` at `fs.mountpoint` with `nosuid`,
  `nodev` and `default_permissions`, and with `allow_other` only for jobs of
  another user. It answers INIT and starts the readers. `stop` unmounts and
  joins the readers.

Step T14 adds the put directory's store and the put ingest's core:

- `PutStore` (put_store.mojo) holds the staged files and committed names of
  one stage directory, as the Rust release's
  `crates/tierstore/src/server/treefs/put/` does. A job creates a `.part`
  name, writes it (hashed while the writes come in order), renames it to
  another `.part` name (one ending in `.sha256-<hex>.part` expects that
  digest) or to a final name: the commit, which `upload` (put_upload.mojo)
  puts through the cache and `finish` records. Each change is a line of the
  journal (put_journal.mojo, the format of the Rust release's fixtures
  `fs_put_journal*.jsonl`), so that `PutStore.open` over the same stage
  stages the files of the process before again. The quotas, the bounds of
  staged files and committed names, and the sweep (stage TTL, committed TTL,
  files with no entry, journal compaction) follow the Rust store's; the
  header of put_store.mojo lists where they differ. A write that finds the
  volume full asks the cache on the stage's volume for room once
  (`StageDir`'s `CacheRoom`, given by `share_room` only when the stage and
  the cache are on one volume; the start that serves the put directory,
  which comes with the step that composes the serving node, calls it): the cache evicts its least
  recently used unheld entries, never a held one, and the write is made
  again; a volume still full is the write's `ENOSPC`, with the bytes asked
  and freed.
- ingest.mojo is the put ingest's `Layout` (which paths under its root are
  put directories), `name_of` (a part, a declaration or a committed file),
  its `Ledger` and its `scan`.

`tierstore attachments --config <file>` (`attachments_verb.mojo`, step T23)
loads the node file whole, takes the control socket of its fs interface
(`fs.control_socket`; a file with none is refused, exit 2), sends it
`attachments` and a line feed, reads one line of JSON (at most 64 KiB) and
prints `<tree> <run>` on stdout for each element of `attachments`. A socket
that cannot be asked, or that answers `"ok": false`, exits 1 with
`tierstore attachments: the control socket <path>: <why>`. `--help` prints
the page of the command reference. The example asks a control socket of the
test's making (`attachments_verb_testing.mojo`: a thread that answers one
request from a script), through the verb's own client:

<!-- mojo-hidden
from std.testing import assert_equal
from tierstore_trees.testing import scratch
-->
```mojo
from tierstore_fs.attachments_verb import attachments
from tierstore_fs.attachments_verb_testing import answers, serve
from tierstore_trees.seams import LinesSpeaker

var socket = String(scratch("readme-attachments"), "/control.sock")
var server = serve(socket, answers('{"ok":true,"attachments":[{"tree":"ab12","run":"run-a"}]}\n'))
var speaker = LinesSpeaker()
attachments(socket, speaker)
_ = server.join()
assert_equal(len(speaker.out_lines()), 1)
assert_equal(speaker.out_lines()[0], "ab12 run-a")
```

The FUSE frontend of `put/` and the ingest's watcher and serving loop come
with the steps that serve them; the mount lock and the hand-over of a live
mount (step T20), the opens that wait on a fill, and the counts and metrics
come with the steps that port them.

The examples run on the tests' fake kernel (`tierstore_fs.testing`: a socket
pair in place of `/dev/fuse`) and their sample tree, placed at `files`.

`NodeFs` answers a LOOKUP of `cc` in `bin` with the entry the core gives, on
the descriptor that read it:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from fuse import EntryOut, Opcode, parse_request
from tierstore_trees.fs_testing import walk
from tierstore_fs import NodeFs
from tierstore_fs.testing import FakeKernel, name_body, sample_core

var fs = NodeFs(sample_core("readme-node-fs"), 1 << 20)
var bin = walk(fs.core(), "files/bin").attr.ino
var wire = FakeKernel()
_ = wire.send(Opcode.LOOKUP.code(), bin, name_body("cc"))
var buffer = List[UInt8](length=8192, fill=0)
var count = wire.device[].read_frame(Span(buffer))
fs.handle(parse_request(Span(buffer)[0:count]), wire.device)
var reply = wire.reply()
assert_equal(reply.errno, 0)
var entry = EntryOut.decode(reply.body)
assert_equal(entry.nodeid, walk(fs.core(), "files/bin/cc").attr.ino)
assert_equal(entry.attr.mode, 0o100755)
assert_equal(entry.attr.size, 3000)
```

`Pages` marks the files whose pages the kernel may keep. A file is vouched
for once its attributes are dropped. A doubt (an `EIO` from its open or read)
takes the vouch back, and only the first doubt since the vouch answers true:

<!-- mojo-hidden from std.testing import assert_false, assert_true -->
```mojo
from tierstore_fs import Pages

var pages = Pages()
assert_false(pages.keeps(7))
pages.vouch(7)
assert_true(pages.keeps(7))
assert_true(pages.doubt(7))
assert_false(pages.keeps(7))
assert_false(pages.doubt(7))
```

`answer_init` agrees komira's put terms with the kernel (`init_config`).
`read_buffer_len` and `max_read` are the sizes of a reader's buffer and of the
largest READ under those terms:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from fuse import InitFlags, InitIn, Opcode
from tierstore_fs import answer_init, init_config, max_read, read_buffer_len
from tierstore_fs.testing import FakeKernel

var wire = FakeKernel()
var offer = init_config().kind.required().union(InitFlags.INIT_EXT)
_ = wire.send(Opcode.INIT.code(), 0, InitIn(major=7, minor=45, flags=offer.low(), flags2=offer.high()).encode())
var terms = answer_init(wire.device, init_config())
assert_equal(wire.reply().errno, 0)
assert_equal(terms.minor, 45)
assert_equal(read_buffer_len(terms), (1 << 20) + 80)
assert_equal(max_read(terms), 256 * 4096)
```

`serve_connection` answers INIT and starts `Readers`, one thread for each
descriptor of the connection, given how to end the connection should a thread
fail to start (`ConnectionEnd`: for a mount, `MountEnd`; here, where every
reader starts, `KernelEnd.none()` of the tests). `join` waits for each to stop
(here at the kernel's DESTROY) and says why each stopped (`ReaderEnd`):

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from std.memory import ArcPointer
from fuse import FuseDevice, GetattrIn, InitFlags, InitIn, Opcode
from tierstore_trees import VirtualTicks
from tierstore_trees.fs_testing import PackFiles
from tierstore_fs import ReaderEnd, Readers, init_config, serve_connection
from tierstore_fs.testing import FakeKernel, KernelEnd, sample_core

var wire = FakeKernel()
var offer = init_config().kind.required().union(InitFlags.INIT_EXT)
_ = wire.send(Opcode.INIT.code(), 0, InitIn(major=7, minor=45, flags=offer.low(), flags2=offer.high()).encode())
_ = wire.send(Opcode.GETATTR.code(), 1, GetattrIn().encode())
_ = wire.send(Opcode.DESTROY.code(), 0, List[UInt8]())
var readers: Readers[PackFiles, VirtualTicks] = serve_connection(
    sample_core("readme-serve"), wire.device, List[ArcPointer[FuseDevice]](), KernelEnd.none()
)
assert_equal(readers.count(), 1)
var ends = readers.join()
assert_true(ends[0] == ReaderEnd.DESTROYED)
assert_equal(String(ends[0]), "destroyed")
assert_equal(len(wire.messages()), 3)
```

`ConnectionEnd` is how a connection is ended when one of its readers cannot
be started: `end` makes every read of its descriptors return, so the readers
started can be joined before the failure is raised. `MountEnd` ends a mount
(the one `FsMount.serve` just made) by unmounting it, or else by aborting
its connection; it raises both failures when neither works, as here, where
there is no unmount helper and no connection. Passed to `serve_connection`, it
is used only if a reader fails to start: here the one reader starts, and the
mount is left as it is:

<!-- mojo-hidden
from std.testing import assert_raises, assert_true
from tierstore_trees.testing import scratch
-->
```mojo
from std.memory import ArcPointer
from fuse import FuseDevice, InitFlags, InitIn, Mount, MountMethod, Mounter, Opcode
from tierstore_trees import VirtualTicks
from tierstore_trees.fs_testing import PackFiles
from tierstore_fs import MountEnd, ReaderEnd, Readers, init_config, serve_connection
from tierstore_fs.testing import FakeKernel, sample_core

var root = scratch("readme-mount-end")
var tools = Mounter(
    device=String(root, "/no-fuse"), fusermount=String(root, "/no-helper"), connections=String(root, "/none")
)
var mount = Mount(String(root, "/mnt"), MountMethod.FUSERMOUNT, tools)
var wire = FakeKernel()
var offer = init_config().kind.required().union(InitFlags.INIT_EXT)
_ = wire.send(Opcode.INIT.code(), 0, InitIn(major=7, minor=45, flags=offer.low(), flags2=offer.high()).encode())
_ = wire.send(Opcode.DESTROY.code(), 0, List[UInt8]())
var readers: Readers[PackFiles, VirtualTicks] = serve_connection(
    sample_core("readme-mount-end-core"), wire.device, List[ArcPointer[FuseDevice]](), MountEnd(mount.copy())
)
assert_true(readers.join()[0] == ReaderEnd.DESTROYED)
var end = MountEnd(mount.copy())
with assert_raises(contains="tierstore fs: the connection was not ended: the unmount: "):
    end.end()
```

`FsSettings` reads the fs interface of a node file. `mount_options` asks for
`allow_other` only when `lets_others_in` says the jobs run as another user.
`FsMount.start` makes the mount point, mounts and serves the mount, and
`stop` unmounts and joins the readers. `start` cannot run without
`/dev/fuse`, but it refuses a mount point that is a file before it opens
any device:

<!-- mojo-hidden
from std.testing import assert_equal, assert_raises
from tierstore_trees.testing import scratch, write_file
-->
```mojo
from fuse import Mounter
from tierstore_config import Settings
from tierstore_trees import VirtualTicks
from tierstore_trees.fs_testing import PackFiles
from tierstore_fs import FsMount, FsSettings, lets_others_in, mount_options
from tierstore_fs.testing import sample_core

assert_equal(
    mount_options(lets_others_in(1000, 0)).fusermount_options(),
    "nosuid,nodev,default_permissions,allow_other,fsname=tierstore-fs,subtype=tierstore-fs",
)
var root = scratch("readme-mount")
write_file(String(root, "/a-file"), List[UInt8](), 0o644)
var settings = Settings()
settings.put("fs.mountpoint", String(root, "/a-file"))
settings.put("fs.runtime_dir", String(root, "/run"))
settings.put_number("fs.threads", 4)
settings.put("fs.owner", "1000:1001")
var fs = FsSettings.of(settings)
assert_equal(fs.uid, 1000)
assert_equal(fs.threads, 4)
var tools = Mounter(
    device=String(root, "/no-fuse"), fusermount=String(root, "/no-helper"), connections=String(root, "/none")
)
with assert_raises():
    _ = FsMount[PackFiles, VirtualTicks].start(fs, sample_core("readme-mount-core"), tools)
```

A store stages a job's file, commits it once the upstream has its bytes, and
a store opened again over the same stage stages the files of the one before:

<!-- mojo-hidden from std.testing import assert_equal, assert_false, assert_true -->
```mojo
from tierstore_fs.put_testing import START_MS, PutRig, bytes_of, put_dir, sha_hex
from tierstore_fs.put_upload import PutOutcome

var rig = PutRig("readme-put")
var store = rig.open()
var dir = put_dir("cas/b/1/n")
var handle = store.create(dir, "pack.part", START_MS)
_ = store.write(handle, 0, Span(bytes_of("hello")))
_ = store.release(handle)
var commit = store.rename(dir, "pack.part", "pack").value().copy()
assert_equal(commit.sha256.hex(), sha_hex("hello"))
store.finish(commit, PutOutcome.CREATED, START_MS + 1)
assert_true(store.entry(store.find(dir, "pack").value()).value().committed)
_ = store.create(dir, "next.part", START_MS + 2)
var again = rig.open()
assert_equal(again.replayed().staged, 1)
assert_equal(again.replayed().committed, 1)
assert_false(again.entry(again.find(dir, "next.part").value()).value().committed)
```

The put ingest stores a committed file with the digest its marker declared,
and waits a grace for a declaration that has not come:

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from tstr_codec import TreeDigest
from tierstore_fs.ingest import GRACE_MS, Ledger, Name, Verdict, marker_of, name_of

var digest = TreeDigest.of(Span(List[UInt8]()))
var marker = name_of(marker_of("pack", digest))
assert_equal(marker.kind, Name.DECLARES)
var ledger = Ledger()
_ = ledger.declare("cas/b/1/n/pack", marker.sha256.value())
assert_true(ledger.verdict("cas/b/1/n/pack", 0) == Verdict(Verdict.STORE, digest))
assert_true(ledger.verdict("cas/b/1/n/late", 0) == Verdict(Verdict.WAIT, None))
assert_true(ledger.verdict("cas/b/1/n/late", GRACE_MS) == Verdict(Verdict.REFUSE, None))
```

tests/test_mount_integration.mojo runs `start`'s second half (`serve`) and
`stop` with `true` standing in for `fusermount3`.

## The NFS front (macOS)

On macOS the node's mount is an NFS export of the tree core instead
(docs/design/mojo-tierstore.md, step T15; the Rust release's
`crates/tierstore/src/server/treefs/nfs`), served on `fs.nfs.listen` by
komira's `nfs3_server`:

- `NodeNfs` is the file system it serves: the core's answers on NFS's terms.
  A handle is the inode, the epoch of the boot and a spread of the sum of its
  bytes (`handle_of`); the epoch is the FNV-1a hash of the boot's identity
  (`epoch_of`, read through `BootSource`). A call that names no user is
  refused; any uid is served, and no call changes a tree. A tree's modes are
  shown with the owner's read and execute given to everyone. A READ opens
  the file at its first READ and keeps it open, within `fs.nfs.fd_cache_*`.
- `NfsFront` serves it: each connection is a task of a work-stealing runtime
  of `NfsLanes`, and each call is answered on its I/O lane. A READ of a file
  that is not open asks for its fill, which a thread of its own runs while
  every other call is answered; the READ waits for it up to
  `fs.nfs.jukebox_after`, then is answered `NFS3ERR_JUKEBOX` and its client
  asks again. An accept that fails is counted; one that leaves the
  connection waiting (no descriptors left) is said once and no accept is
  asked until a connection ends or a second passes.
- `Mounter` mounts the export with `mount_nfs` (a hard, read-only mount that
  the kernel ends after `fs.nfs.dead_timeout`), as `fs.nfs.mount_user`, and
  unmounts it with `umount`, then `diskutil unmount force`. Its commands run
  through a `Runner`: `SystemRunner` (komira's `supervisor`) or a test's.
- `start_nfs` serves, then mounts (or keeps a mount of this address that is
  there already) and notes the address in `fs.runtime_dir`. A mount that
  fails leaves the front serving, and `NfsServing.problem` says why. `stop`
  unmounts while the front still answers, then stops it.

The watch that mounts the export again, `/readyz` and the hand-over to the
next image come with the process (steps T19 and T20).

`NodeNfs` behind komira's server answers MNT and GETATTR of the sample tree.
`tierstore_fs.nfs_testing` writes the Rust client's calls:

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from tierstore_trees import ROOT
from tierstore_fs import BootSource, NodeNfs, epoch_of, handle_of
from tierstore_fs.nfs_testing import EPOCH, GETATTR, NfsRig, fh
from tierstore_fs.testing import sample_core

var rig = NfsRig(NodeNfs(sample_core("readme-nfs"), EPOCH, 64, 64))
var root = rig.mount("/")
assert_true(root == handle_of(ROOT, EPOCH))
assert_equal(len(root), 64)
var reply = rig.nfs(GETATTR, fh(root))
assert_equal(reply.status(), 0)
assert_equal(reply.body.attr().mode, 0o711)
assert_equal(epoch_of("boot-7"), 0x6D16908D)
assert_equal(BootSource.system().program[2], "kern.bootsessionuuid")
```

`Mounter` makes the command of the mount, and runs it as the mount user:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_trees import LinesSpeaker, SystemSpeaker
from tierstore_fs import Mounter, NfsSettings, SystemRunner
from tierstore_fs.nfs_testing import FakeRunner

var settings = NfsSettings(
    "/Volumes/tierstore", "/var/run/tierstore", "127.0.0.1:12049", True, None, 30000, 500, 64, 64, 20000, 90000, 20000
)
var mounter = Mounter[FakeRunner, LinesSpeaker](FakeRunner(), LinesSpeaker(), settings, 501)
var command = mounter.mount_command("127.0.0.1", 12049)
assert_equal(
    command[2],
    "vers=3,tcp,ro,rdirplus,locallocks,actimeo=3600,hard,intr,mutejukebox,deadtimeout=90,port=12049,mountport=12049",
)
assert_equal(command[3], "127.0.0.1:/")
var system = Mounter[SystemRunner, SystemSpeaker](SystemRunner(), SystemSpeaker(), settings, 501)
assert_equal(system.tries, 60)
```

`start_nfs` with `fs.nfs.mount` off serves on a port the system picks and
runs no command; `stop` ends the front:

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from clock import MonotonicClock
from tierstore_trees import LinesSpeaker, VirtualTicks
from tierstore_trees.fs_testing import PackFiles
from tierstore_fs import Mounter, NfsFront, NfsLanes, NfsSettings, start_nfs
from tierstore_fs.nfs_testing import FakeRunner, answers_null, nfs_of

var settings = NfsSettings("/none", "/none", "127.0.0.1:0", False, None, 30000, 500, 64, 64, 20000, 90000, 20000)
var runner = FakeRunner()
var mounter = Mounter[FakeRunner, LinesSpeaker](runner.copy(), LinesSpeaker(), settings, 501)
var serving = start_nfs(settings, nfs_of("readme-front"), mounter^, NfsLanes(2, 2, 8, 8))
assert_true(answers_null(serving.front().port()))
assert_true(not serving.problem())
var counts = serving^.stop()
assert_equal(counts.served, 1)
assert_equal(len(runner.calls()), 0)
var front = NfsFront[PackFiles, VirtualTicks, LinesSpeaker].serve(
    "127.0.0.1:0", nfs_of("readme-front-2"), NfsLanes(1, 1, 4, 4), 20000, MonotonicClock(), LinesSpeaker()
)
assert_true(answers_null(front.port()))
_ = front^.stop()
```

`buck2 build //src/tierstore_fs:tierstore_fs` runs every test of
`test_srcs` and the examples above, and makes the package only once they all
pass.
