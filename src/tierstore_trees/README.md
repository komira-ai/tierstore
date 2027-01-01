# tierstore_trees

`tierstore tree put <dir>` of the Mojo tierstore (docs/design/mojo-tierstore.md,
step T1 of section 6; docs/design/trees-for-users.md, section 3). It walks a
folder, sends its packs and whole files, its list and its manifest to the
folder of the store that `[content_addressed]` names (`.tierstore/` in the
docs, `cas/` when the node file names none) through the node's S3 front, and
prints the tree id. The ids, keys and bytes are the Rust release's.

- `tree_from_folder(root, prefix)` makes the `FolderTree` of the folder
  `root`: its version 2 list, its id (the SHA-256 of the list), its manifest
  and its objects, and the counts of its files, folders and bytes. An entry
  a tree cannot hold (a FIFO, a socket, a device, a name or link target that
  is not UTF-8, a name, path or target over its bound) or that cannot be
  read is refused naming its path. Nothing is sent and no file is held
  whole.
- `Put` sends a tree to a `TreeStore` under the put lock: each object that
  the store does not hold with its length, then the list and the manifest,
  then the root that says how long the tree is kept. A tree whose manifest is
  there and that has not expired sends nothing but its root.
- `S3TreeStore` is the node's S3 front through komira's `objectstore_s3`;
  `MemoryStore` is a store in memory with a log and scripted answers, for
  tests.
- `tree_main(argv)` is the whole command on this system: its arguments, the
  node file (read by src/tierstore_config), the key, the put, the id on
  stdout and the report on stderr. `tree_main_with` is the same on the
  connections, host, clock, dice and output a test gives.

The id of a folder does not depend on where the folder is: two files, one
of them in a folder, give the same tree at any path, and their tree list is
the object its id names:

<!-- mojo-hidden
from std.os import makedirs
from std.pathlib import Path
from std.testing import assert_equal, assert_true
from tierstore_trees.testing import scratch
-->
```mojo
from tstr_codec import TreeDigest
from tierstore_trees import tree_from_folder

var tmp = scratch("readme")
var names = List[String]()
names.append("one")
names.append("another/place")
for name in names:
    var root = String(tmp, "/readme/", name)
    makedirs(String(root, "/tokenizer"), exist_ok=True)
    Path(String(root, "/config.json")).write_text('{"layers": 2}\n')
    Path(String(root, "/tokenizer/vocab.txt")).write_text("the\nof\n")
var one = tree_from_folder(String(tmp, "/readme/one"), ".tierstore/")
var other = tree_from_folder(String(tmp, "/readme/another/place"), ".tierstore/")
assert_true(one.id == other.id)
assert_true(one.id == TreeDigest.of(Span(one.list)))
assert_equal(one.files, 2)
assert_equal(one.folders, 1)
assert_equal(len(one.objects), 1)
```

A put to a store in memory sends the pack, the list and the manifest, then
the root `never`; a second put of the same tree sends nothing:

<!-- mojo-hidden
from std.os import makedirs
from std.pathlib import Path
from std.testing import assert_equal, assert_true
from tierstore_trees.testing import scratch
-->
```mojo
from tierstore_trees import (
    CountingDice, LinesSpeaker, LockKind, MemoryStore, Put, VirtualTicks, tree_from_folder,
)

var root = scratch("readme_put")
Path(String(root, "/data.txt")).write_text("bytes of a file\n")
var tree = tree_from_folder(root, "cas/")
var put = Put(MemoryStore(), VirtualTicks(0), CountingDice(1), LinesSpeaker(), "cas/", LockKind.PUT)
var first = put.put(root, tree, None)
assert_equal(first.objects, UInt64(3))
assert_true(put.store.holds(String("cas/roots/", tree.id.hex(), "/never")))
var second = put.put(root, tree, None)
assert_equal(second.objects, UInt64(0))
assert_equal(second.bytes, UInt64(0))
```

The command refuses a time to live it cannot read in the Rust release's words:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_trees import parse_ttl

assert_equal(parse_ttl("7d"), UInt64(604_800))
var said = String()
try:
    _ = parse_ttl("7w")
except e:
    said = String(e)
assert_equal(said, '"7w" is not a time to live; use a number above 0 and s, m, h or d, as in 7d')
```

## The parts of a put

The walk's pieces. A path joins its folder with or without the folder's
slash. A tree over the size its caller allows, an entry over its bound, and
an entry a tree cannot hold are refused naming them. A file of no bytes
never ends a pack. The Rust release's golden folder (`make_mixed`) has its
golden id:

<!-- mojo-hidden from std.testing import assert_equal, assert_false, assert_true -->
```mojo
from tierstore_trees import tree_from_folder, tree_within
from tierstore_trees.folder_tree import bounded, ends_pack, join_path, special_kind
from tierstore_trees.testing import fixture_bytes, make_mixed, scratch, write_file

var root = scratch("readme_walk")
var file = join_path(root, "data.bin")
assert_equal(join_path(String(root, "/"), "data.bin"), file)
write_file(file, fixture_bytes(1, 100), 0o644)
assert_equal(tree_within(root, "cas/", 1 << 20).files, 1)
var said = String()
try:
    _ = tree_within(root, "cas/", 10)
except e:
    said = String(e)
assert_true(said.startswith("the tree's list would be "), said)
try:
    bounded("a/b", "name", 300, 255)
except e:
    said = String(e)
assert_equal(said, "a/b: the name is 300 bytes, over 255")
assert_equal(special_kind(0o010644), "a FIFO")
assert_false(ends_pack("data.bin", 0))
var mixed = scratch("readme_mixed")
make_mixed(mixed, False)
assert_equal(
    tree_from_folder(mixed, ".tierstore/").id.hex(),
    "b8790c8c832e922b24ba5bac77b9bd5e21419db14338044a3be46322056e11e5",
)
```

What a put does with an answer of the store: 409, 5xx and no answer at all
(NOT_SENT, STALLED or TRANSPORT, with no status) are tried again, and the
rest are not; a refusal is said by its status. A
root is named `never` or by twenty digits of milliseconds:

<!-- mojo-hidden from std.testing import assert_equal, assert_false, assert_true -->
```mojo
from tierstore_trees.store import already_there, answer_text, store_status, tried_again
from tierstore_trees.tree_put import root_expiry

var busy = String("StoreError[TRANSPORT] PutObject s3://b/k status=503")
assert_equal(store_status(busy), 503)
assert_true(tried_again(busy))
assert_equal(answer_text(busy), "store answered 503")
assert_true(already_there("StoreError[ALREADY_EXISTS] PutObject s3://b/k status=412"))
assert_false(tried_again("StoreError[PERMISSION_DENIED] PutObject s3://b/k status=403"))
assert_true(tried_again("StoreError[NOT_SENT] HEAD s3://b/k: HttpError[CONNECT_FAILED] refused"))
assert_true(tried_again("StoreError[STALLED] PutObject s3://b/k: HttpError[TIMEOUT] no answer"))
assert_equal(root_expiry("never").value(), UInt64.MAX)
assert_equal(root_expiry("00000000000604800000").value(), UInt64(604_800_000))
assert_false(root_expiry("0000000000060480000x"))
```

A lock is named by its kind, its expiry and a random number, and counts from
an hour ahead of now to half an hour past it. A random number is 8 bytes
read least significant first:

<!-- mojo-hidden from std.testing import assert_equal, assert_false, assert_true -->
```mojo
from tierstore_trees import LockKind
from tierstore_trees.seams import little_endian
from tierstore_trees.tree_lock import counts, lock_name, parse_lock

var name = lock_name(LockKind.PUT, 1_800_000, 1)
assert_equal(name, "put-00000000000001800000-0000000000000001")
var lock = parse_lock(name).value()
assert_true(lock.kind == LockKind.PUT)
assert_equal(lock.expiry, UInt64(1_800_000))
assert_false(parse_lock("put-1-2"))
assert_true(counts(1_800_000, 0))
assert_false(counts(0, 1_800_001))
var bytes = List[UInt8]()
for b in range(1, 9):
    bytes.append(UInt8(b))
assert_equal(little_endian(Span(bytes)), UInt64(0x0807060504030201))
```

The command's pieces: a wildcard front is reached on loopback, a time is
said in UTC to the second, and a tree over a `[trees]` limit is warned of
on stderr before the put, which still sends it and prints the id:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_trees import CountingDice, Limits, LinesSpeaker, LockKind, MemoryStore, Put, VirtualTicks, finish_put
from tierstore_trees import tree_from_folder
from tierstore_trees.testing import scratch, write_file
from tierstore_trees.tree_verb import loopback, passed, utc_seconds, warn_limits

assert_equal(loopback("0.0.0.0:9300"), "127.0.0.1:9300")
assert_equal(utc_seconds(1_797_661_815_000), "2026-12-19T06:30:15Z")
var root = scratch("readme_limits")
var data = List[UInt8]()
for _ in range(8):
    data.append(UInt8(97))
write_file(String(root, "/a.txt"), data, 0o644)
var tree = tree_from_folder(root, "cas/")
var tight = Limits(1_000_000, 4096, 1_000_000, 1)
var lines = passed(tree.list, tree.bytes, tight)
assert_equal(len(lines), 1)
assert_equal(
    lines[0],
    "the tree passes the [trees] limit trees.max_bytes = 1: its files are 8 bytes; a node that keeps that limit refuses to mount it",
)
var speaker = LinesSpeaker()
var put = Put(MemoryStore(), VirtualTicks(0), CountingDice(1), speaker.copy(), "cas/", LockKind.PUT)
warn_limits(put.speaker, tree, tight)
assert_equal(finish_put(put, root, tree, None), 0)
assert_equal(speaker.err_lines()[0], String("tierstore tree put: warning: ", lines[0]))
assert_equal(speaker.out_lines()[0], tree.id.hex())
```

The node file gives the put its front, bucket, region, key file and folder
(`cas/` when it names none), and `tree_main` is the command on this process
(here only its help, which reads nothing):

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_config import HostFacts
from tierstore_config.host import effective_uid
from tierstore_trees import read_node, tree_main
from tierstore_trees.testing import scratch, write_file

var dir = scratch("readme_node")
var node = String(dir, "/node.toml")
var text = String(
    '[[interface]]\ntype = "s3"\nparams = { port = 9300 }\n\n[server]\nproxy_id = "node-1"\n',
    'bucket = "tier-bucket"\naccess_key_file = "', dir, '/access.key"\n\n[local_cache]\npath = "',
    dir, '/cache"\nbudget = "1GiB"\n\n[cold_store]\nkind = "s3"\nbucket = "build-cas"\n',
    'endpoint = "http://127.0.0.1:8333"\ncredentials_file = "', dir, '/upstream.key"\n\n',
    '[[policy]]\nprefix = ""\ncache = true\n',
)
var bytes = List[UInt8]()
bytes.extend(Span(text.as_bytes()))
write_file(node, bytes, 0o644)
var read = read_node(node, HostFacts(euid=effective_uid(), memory_bytes=0))
assert_equal(read.endpoint, "http://127.0.0.1:9300")
assert_equal(read.bucket, "tier-bucket")
assert_equal(read.prefix, "cas/")
var argv = List[String]()
argv.append("tierstore")
argv.append("tree")
argv.append("put")
argv.append("--help")
assert_equal(tree_main(argv), 0)
```

## The mount provider

The mount provider (step T11 of docs/design/mojo-tierstore.md; the Rust
release's `crates/tierstore/src/server/provider`) answers the calls a job
agent makes of a node for the trees of its runs, under `tierstore.mount.v1`
and the name before it, `jobscheduler.provider.v1`:

- `Prepare(source, ref, mode)` holds the source with the tree whose list is
  at `ref` (`<folder>l/` and its id) and answers at once; only a read-only
  tree is made. The same source and ref again is a success; another ref is
  refused.
- `Mount(source)` reads the tree's L2 sidecar (or, with none, its list),
  places the tree at `mount-provider/<agent>/<run>[/a<attempt>]/<index>` in
  the tree store (src/tierstore_cache), with the node's longest lease, and
  answers that directory under the mount. A source not held, after a
  restart, is found by its path.
- `Release(source)` takes the source and its placement away; `Sweep(agent,
  keep, keep_attempts)` releases every source of the agent but the runs it
  keeps.

A refusal is INVALID_ARGUMENT (the request is wrong), FAILED_PRECONDITION
(the tree cannot be used) or UNAVAILABLE (ask again), with the Rust
release's reason. `provider_testing.Rig` is a provider over a store in
memory that holds the tree of a small folder:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_trees.provider_testing import Rig, source

var rig = Rig("readme_provider")
rig.provider.prepare(source("js.1", 0), rig.key, 1)
assert_equal(rig.provider.mount(source("js.1", 0)), "/run/tierstore/fs/mount-provider/6167656e742d31/6a732e31/0")
assert_equal(rig.prepare_said(source("js.1", 0), "cas/l/other"), "3 the ref is not the key of a tree list: cas/l/ and 64 lowercase hex digits")
assert_equal(rig.release_said(source("js.1", 0)), "ok")
assert_equal(rig.mount_said(source("js.1", 0)), "14 the source is not prepared here")
```

`ProviderFront` is the provider as a komira `GrpcDispatch`, the shape
komira's `HttpServer` takes; a call of either package name reaches it, and
any other path is UNIMPLEMENTED:

```mojo module
from std.collections import Optional
from std.testing import assert_equal

from connect import grpc_decode_unary, grpc_encode_unary
from http_core.transport.grpc_metadata import GrpcMetadata
from tierstore_cache import TreeStore as NodeTrees, TreesConfig
from tierstore_cache.tree_store_testing import AllHeld
from tierstore_trees import (
    MemoryStore,
    MountProvider,
    MountResponse,
    PrepareRequest,
    ProviderFront,
    ProviderSettings,
    Source,
    SourceRequest,
    VirtualTicks,
    tree_from_folder,
)
from tierstore_trees.provider_testing import make_folder
from tierstore_trees.testing import scratch


def main() raises:
    var root = scratch("readme_front")
    make_folder(String(root, "/folder"))
    var tree = tree_from_folder(String(root, "/folder"), "cas/")
    var key = String("cas/l/", tree.id.hex())
    var store = MemoryStore()
    store.plant(key, tree.list.copy())
    store.plant(String("cas/l2/", tree.id.hex()), tree.manifest.copy())
    var trees = NodeTrees.open(String(root, "/cache"), TreesConfig(), True, 1000, AllHeld())
    var provider = MountProvider[MemoryStore, VirtualTicks](
        store^, trees^, VirtualTicks(1000), ProviderSettings.defaults()
    )
    var front = ProviderFront[MemoryStore, VirtualTicks](provider^)
    var src = Optional[Source](Source("agent-1", "js.1", 0, 0))
    var prepare = PrepareRequest(src.copy(), key, 1, "host-1").encode()
    var prepared = front.dispatch_grpc(
        "/jobscheduler.provider.v1.MountProvider/Prepare", "application/grpc", GrpcMetadata(), grpc_encode_unary(Span(prepare))
    )
    assert_equal(prepared.grpc_status, 0)
    var mount = SourceRequest(src.copy()).encode()
    var mounted = front.dispatch_grpc(
        "/tierstore.mount.v1.MountProvider/Mount", "application/grpc", GrpcMetadata(), grpc_encode_unary(Span(mount))
    )
    var answer = MountResponse.decode(grpc_decode_unary(Span(mounted.body)))
    assert_equal(answer.path, "/run/tierstore/fs/mount-provider/6167656e742d31/6a732e31/0")
    var other = front.dispatch_grpc(
        "/tierstore.mount.v1.MountProvider/Unmount", "application/grpc", GrpcMetadata(), grpc_encode_unary(Span(mount))
    )
    assert_equal(other.grpc_status, 12)
```

`provider_serve.mojo` serves the provider on its Unix socket (the Rust
release's `server/provider/socket.rs` and `listener.rs`).
`ProviderServer[R, T].start(socket, provider, drain_ms)` removes the socket
file an earlier run left at the path, and refuses, by name, a regular file, a
directory or a symbolic link there, leaving it; binds the socket with the mode
0600; and serves the front as gRPC over HTTP/2 with prior knowledge (komira's
`HttpServer` over the listener's descriptor) from a thread named `provider`,
which runs the provider's preparations after each poll, so a Prepare with no
Mount places its tree in the background. `gauges()` is a `ProviderGauges`, a
handle any thread reads without a lock: `preparing()`, `held()` and `budget()`.
`stop()` stops taking connections, lets the running calls finish for `drain_ms`
(then cuts them), joins the thread and removes the socket file if the path
still leads to the file it made. Not ported: the mode 0660 and group of
`params.client_group`, and the rename over the path that a hand-over needs.
`tests/test_provider_serve.mojo` calls it over the real socket with `UnixCalls`.

## The tree core

The tree core of `tierstore fs` (step T12 of docs/design/mojo-tierstore.md;
the Rust release's `crates/tierstore/src/server/treefs`) answers the
operations of a file system on inode numbers, with no protocol in it; the
FUSE adapter of a later step decodes the kernel's requests into them:

- The mount's root and `trees/` are directories 0711 nobody lists. A name in
  the root is asked of the node's tree store (src/tierstore_cache's
  `mount_place`): the fs location of a placement is the root of its tree,
  and a directory above a location is another directory 0711. Each of them
  is answered with a time to keep of 0, so a placement that ends stops
  resolving at the next lookup.
- A placement's tree (an image, or a tree of records the store flattens) is
  numbered under the key of its placement and location in the table of tree
  numbers, `<runtime dir>/trees`; an inode is the tree's number over the
  entry's index (`ino_of`). Below a root every answer is kept by the kernel
  for `TREE_TTL_S`, and every entry has its stored mode.
- `open` asks the node's cache (`PackSpans`) for the span of the file's
  pack, and `read` reads it into the caller's buffer; a write is `EROFS`.
- A name in `trees/` is `ENOENT`: the trees of folder records it shows are
  read through the read path of a later step, as in the Rust release on a
  node without one.
- For the NFS front (step T15): `parent` is the directory that holds an
  inode (NFS's `..`), and `readdir_after` lists a directory's children above
  an inode, with no `.` or `..` (a READDIRPLUS resumed at its cookie, the
  last inode the client saw).

`fs_testing` gives a core over an empty tree store; here a small tree is
placed at `jobs/1/root`:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_cache.tree_store_testing import small_tree
from tierstore_trees import NAMESPACE_MODE, ROOT
from tierstore_trees.fs_testing import Listing, at_paths, empty_core, lookup_said, place, walk

var core = empty_core("readme_core")
_ = place(core, small_tree(), at_paths("jobs/1/root"))
assert_equal(walk(core, "jobs/1").attr.perm, NAMESPACE_MODE)
var root = walk(core, "jobs/1/root")
var listing = Listing()
core.readdir(root.attr.ino, 2, listing)
assert_equal(len(listing.items), 5)
assert_equal(listing.items[0].name, "bin")
assert_equal(walk(core, "jobs/1/root/bin/tool").attr.perm, 0o4755)
assert_equal(lookup_said(core, ROOT, "nothing"), "ENOENT")
var above = Listing()
core.readdir_after(root.attr.ino, 0, above)
assert_equal(above.items[0].name, "bin")
assert_equal(above.nexts[0], walk(core, "jobs/1/root/bin").attr.ino)
assert_equal(core.parent(root.attr.ino), walk(core, "jobs/1").attr.ino)
```

Two examples need a module of their own. A file is read in pieces and
handed to a `Taker`; a file that is not the size its walk read has changed:

```mojo module
from std.testing import assert_equal

from tierstore_trees.folder_tree import Taker, read_file
from tierstore_trees.testing import fixture_bytes, scratch, write_file


struct Counted(Movable, Taker):
    var bytes: Int

    def __init__(out self):
        self.bytes = 0

    def take(mut self, bytes: Span[UInt8, _]):
        self.bytes += len(bytes)


def main() raises:
    var file = String(scratch("readme_read"), "/data.bin")
    write_file(file, fixture_bytes(1, 100), 0o644)
    var buffer = List[UInt8](length=16, fill=0)
    var counted = Counted()
    read_file(file, 100, buffer, counted)
    assert_equal(counted.bytes, 100)
    var said = String()
    try:
        read_file(file, 99, buffer, counted)
    except e:
        said = String(e)
    assert_equal(said, String(file, ": changed while it was being read"))
```

`tree_main_with` runs the whole command on the connections, host, clock,
dice and output it is given; a connector factory and the host are functions
that capture nothing:

```mojo module
from std.testing import assert_equal, assert_true

from http_core.transport.scripted import ScriptedConnector
from tierstore_config import HostFacts
from tierstore_trees import CountingDice, LinesSpeaker, VirtualTicks, tree_main_with


def _no_connection() raises -> ScriptedConnector:
    return ScriptedConnector()


def _host() -> HostFacts:
    return HostFacts(euid=0, memory_bytes=0)


def main() raises:
    var argv = List[String]()
    argv.append("tierstore")
    argv.append("tree")
    argv.append("put")
    argv.append("--help")
    var speaker = LinesSpeaker()
    assert_equal(tree_main_with(argv, _no_connection, _host, VirtualTicks(0), CountingDice(1), speaker.copy()), 0)
    assert_true(speaker.out_lines()[0].startswith("Usage: tierstore tree put"))
```

## The verbs `mount` and `unmount`

`tierstore mount [--config <node file>] <id> <path>` (step T23; the Rust
release's `crates/tierstore/src/server/verbs/mount.rs` and its
`mount_service.rs` and `mount_system.rs`) shows a tree of the node's store
at a path, read-only, and stays in the foreground until Ctrl-C, SIGTERM or
`tierstore unmount <path>`. It reads the node file (`mount_node.mojo`: the
socket of the `mount-provider` interface, `trees.ttl_max` and the
content-addressed folder), asks the node's mount service over that socket
(`mount_grpc.mojo`: `Prepare`, `Mount`, `Release` of the source of the path,
the agent `tierstore-mount` and the run `path.` and the first 32 hex digits
of the SHA-256 of its absolute path), and makes the directory the service
answers appear at the path (`mount_system.mojo`): with CAP_SYS_ADMIN, a
read-only bind (komira's `open_tree`, `mount_setattr`, `move_mount`); with
none, or on macOS, a link. Every third of `trees.ttl_max` it renews the
lease with another `Mount`; one not answered with the directory unmounts,
places the tree again and binds it again. `mount_waits.mojo` is the waits
and the stop (komira's `supervisor` latch of SIGTERM and SIGINT), and
`mount_verb.mojo` the two verbs. Their `--help` is held to their sections of
`crates/tierstore/tests/command_reference.md`.

`tierstore unmount [--config <node file>] <path>` removes the mount made at
the path and releases its tree, and succeeds also when the tree was released
already.

`mount_testing.mojo` is what the tests run on: `Served`, the real provider
over a store with one tree and called in process, a fake mounter, and waits
that never sleep and run what a test registers at their n-th look at the
path. An unknown id is refused in the person's words, binds nothing and
leaves the source released:

<!-- mojo-hidden from std.testing import assert_equal, assert_false -->
```mojo
from tierstore_trees.mount_testing import Fake, Served, Steps, ProviderCalls, STEP_STOP, mounted_line, mounting, unknown

var served = Served("readme_mount_unknown")
var fake = Fake()
var steps = Steps[ProviderCalls, Fake](served.calls.copy(), fake.copy(), served.at)
var said = mounting(served.node(3_600_000), unknown(), served.at, served.calls, fake, steps)
assert_equal(said.done.value(), String("no tree ", unknown(), " in this store"))
assert_equal(len(fake.calls()), 0)
assert_false(Bool(served.released(served.at)))
```

A tree of the store is bound at the path and, at the stop, unbound and
released:

<!-- mojo-hidden from std.testing import assert_equal, assert_false -->
```mojo
from tierstore_trees.mount_testing import Fake, Served, Steps, ProviderCalls, STEP_STOP, dir_of, mounted_line, mounting

var served = Served("readme_mount")
var fake = Fake()
var steps = Steps[ProviderCalls, Fake](served.calls.copy(), fake.copy(), served.at)
steps.at(1, STEP_STOP)
var said = mounting(served.node(3_600_000), served.id, served.at, served.calls, fake, steps)
assert_false(Bool(said.done))
assert_equal(fake.calls()[0], String("Bind ", dir_of(served.at), " ", served.at))
assert_equal(said.err[0], mounted_line(served.id, served.at))
assert_equal(fake.calls()[1], String("Unmount ", served.at))
```
