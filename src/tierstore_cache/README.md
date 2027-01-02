# tierstore_cache

The local cache of the Mojo tierstore (`docs/design/mojo-tierstore.md`, section 2.3). It is written step by
step, in the order of that page's section 6; today it holds the sidecar of an entry of the cache's `obj/`
directory, read and written with komira's `json` package, the entry store of the cache's `packs-v2/` directory
(step T6), on komira's `libc` and `crypto`, the journal of an entry (step T7), the evictor and admission (step
T8), on komira's `containers`, the hash lane, on komira's `async_rt`, the tree store, on komira's `tstr_codec`
and `tstree_codec`, and the write-behind outbox (step T22): its lane files, its index, its copier, and the
acknowledgement levels and routes of a write, on komira's `libc`, `hashing`, `clock` and `crypto`, and
the verb `tierstore gc legacy` (step T23), on komira's `toml`.

## The sidecar

`obj/<aa>/<bb>/<hex>` holds an object's bytes and `obj/<aa>/<bb>/<hex>.meta` its sidecar, one JSON object
(`docs/stored-formats.md`, "Cache sidecar"). `parse_sidecar` reads it and `Sidecar.to_json` writes it, byte for
byte as the Rust release does, so a cache directory either release wrote reads the same in the other.

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from tierstore_cache import Origin, Sidecar, parse_sidecar

var text = String('{"key":"models/a.bin","size":5,"sha256":"2c","tag":"2c","modified":1790000000000}')
var sidecar = parse_sidecar(text)
assert_equal(sidecar.key, "models/a.bin")
assert_equal(sidecar.size, UInt64(5))
assert_true(sidecar.origin == Origin.OBJECT)
assert_equal(sidecar.to_json(), text)
```

An entry cut out of a pack says so, and a later release's member is ignored:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_cache import Origin, Sidecar, parse_sidecar

var span = Sidecar(String("k"), UInt64(1), String("h"), String("t"), UInt64(2), Origin.SPAN)
var text = span.to_json()
assert_equal(text, '{"key":"k","size":1,"sha256":"h","tag":"t","modified":2,"origin":"span"}')
var newer = String('{"key":"k","size":1,"sha256":"h","tag":"t","modified":2,"origin":"span","added_later":true}')
assert_equal(parse_sidecar(newer).to_json(), text)
```

A sidecar the Rust release would not read is refused, naming why:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_cache import parse_sidecar

var message = String()
try:
    _ = parse_sidecar('{"key":"k","bytes":5,"sha256":"h","tag":"t","modified":7}')
except e:
    message = String(e)
assert_equal(message, "SidecarError: missing field `size`")
```

## The entries of `packs-v2/`

A pack (an object the cache keeps cell by cell) has one entry: the sparse data file
`<cache>/packs-v2/<aa>/<bb>/<hash>.pack` of the pack's size, with its journal (`.jnl`) and snapshot (`.meta`)
named beside it (`docs/stored-formats.md`, "Cache entry"). `<hash>` hashes the pack's key and root as the Rust
release does, so both releases name an entry by the same file. `EntryStore.open` locks the data file, which
keeps one open entry per pack, empties it and sets it to the pack's size. A cell (1 MiB; the last one has
what is left) is claimed, published and then read; a held entry is not removed:

<!-- mojo-hidden from std.testing import assert_equal, assert_false, assert_true -->
```mojo
from std.os import rmdir
from std.tempfile import mkdtemp
from tierstore_cache import EntryStore, HolderId, PackId, PackRoot

var cache = mkdtemp()
var store = EntryStore(cache)
var pack = PackId("models/a.bin", PackRoot.digest(List[UInt8](length=32, fill=UInt8(2))))
var entry = store.open(pack, UInt64((1 << 20) + 5))  # two cells: 1 MiB, then 5 bytes
var hash = "ca0ad7f4424df218e020a432027658da4aef07dbd851ba8b1d71f5d5274bca1b"
assert_equal(entry.paths.data(), String(cache, "/packs-v2/ca/0a/", hash, ".pack"))

assert_true(entry.claim(1))
assert_false(entry.claim(1))  # one claim wins
var bytes = List[UInt8](length=5, fill=UInt8(0x61))
entry.publish(1, Span(bytes))
var buf = List[UInt8](length=1 << 20, fill=UInt8(0))
assert_equal(entry.read_cell_into(1, Span(buf)), 5)

entry.hold(HolderId(1))
assert_false(entry.remove())  # held: its files stay
assert_true(entry.release(HolderId(1)))
assert_true(entry.remove())  # unlinked
_ = entry^
rmdir(String(cache, "/packs-v2/ca/0a"))
rmdir(String(cache, "/packs-v2/ca"))
rmdir(store.dir)
rmdir(cache)
```

A second open of a pack that is open, in this process or in another, is refused, and a cell that is not
`present` is not read:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from std.os import remove, rmdir
from std.tempfile import mkdtemp
from tierstore_cache import EntryStore, PackId, PackRoot

var cache = mkdtemp()
var store = EntryStore(cache)
var root = List[UInt8](length=16, fill=UInt8(2))
var entry = store.open(PackId("p", PackRoot.etag(root^)), UInt64(1 << 20))
var second = String()
try:
    _ = store.open(PackId("p", PackRoot.etag(List[UInt8](length=16, fill=UInt8(2)))), UInt64(1 << 20))
except e:
    second = String(e)
assert_equal(
    second,
    "EntryError: pack `p`: not opened: another process holds its entry (its data file is locked); ask again once it lets go",
)
var buf = List[UInt8](length=1 << 20, fill=UInt8(0))
var unread = String()
try:
    _ = entry.read_cell_into(0, Span(buf))
except e:
    unread = String(e)
assert_equal(unread, "EntryError: pack `p`: cell 0 is absent, not present")
var dir = entry.paths.dir
remove(entry.paths.data())
_ = entry^
rmdir(dir)
rmdir(String(cache, "/packs-v2/7e"))
rmdir(store.dir)
rmdir(cache)
```

## The journal of an entry

`EntryJournal` keeps which cells of an entry are on disk, in its journal (`.jnl`) and snapshot (`.meta`), in the
bytes the Rust release writes (`crates/tierstore-journal`). A commit syncs the data file, then sets each cell's
`durable` bit, then appends one record per run of cells and syncs the journal; a punch journals its runs before it
releases their bytes; a fold writes a new snapshot and starts the next journal. An open replays what reached the
disk: cells committed in this boot come back `present`, cells of another boot `recheck`. It runs over any
`EntryFiles`; `MemFs` is one in memory that keeps what a crash would keep, and `FsEntry` an entry over it:

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from tierstore_cache import BootId, CellRun, CellState, Crash, FsEntry, Keep, MemFs, PackId, PackRoot

var fs = MemFs()
var pack = PackId("p", PackRoot.digest(List[UInt8](length=32, fill=UInt8(7))))
var boot = BootId.filled(UInt8(0x5A))
var entry = FsEntry.open(fs, pack, UInt64(3 << 20), boot)
_ = entry.claim(CellRun(0, 2))
entry.publish(0, List[UInt8](length=1 << 20, fill=UInt8(1)))
entry.publish(1, List[UInt8](length=1 << 20, fill=UInt8(2)))
assert_equal(entry.commit_batch().cells_durable, 2)

# The power goes out; the same boot comes back: both cells are present.
var after = FsEntry.open(fs.crash(Crash.power(Keep.NOTHING)), pack, UInt64(3 << 20), boot)
assert_true(after.state(0).value() == CellState.PRESENT)
assert_true(after.state(1).value() == CellState.PRESENT)
assert_true(after.state(2).value() == CellState.ABSENT)
```

## Eviction and admission

`ObjIndex` holds the objects of `obj/` in the order of their last use, on komira's `LruIndex`: a byte budget (the
cache's) and a count budget (the bound on objects, 16,777,216 unless lowered) hold after every call. An insert past
either evicts the least recently used objects and names them, oldest first, so the caller removes their files; an
object larger than the whole budget is refused. `evict_pass` removes the oldest down to the low water mark once the
bytes or the objects are past the high one:

<!-- mojo-hidden from std.testing import assert_equal, assert_false, assert_true -->
```mojo
from tierstore_cache import ObjEntry, ObjIndex, Origin

var index = ObjIndex(UInt64(100), 3)  # 100 bytes, 3 objects
var evicted = List[String]()
for name in ["a", "b", "c"]:
    _ = index.insert(ObjEntry(String(name), UInt64(30), String("t"), UInt64(1), Origin.OBJECT, UInt64(0), True), evicted)
_ = index.used("a")  # "a" is now the most recently used
assert_true(index.insert(ObjEntry(String("d"), UInt64(30), String("t"), UInt64(1), Origin.OBJECT, UInt64(0), True), evicted))
assert_equal(evicted[0], "b")  # the count budget: the oldest goes
assert_equal(len(index), 3)
assert_false(index.insert(ObjEntry(String("e"), UInt64(101), String("t"), UInt64(1), Origin.OBJECT, UInt64(0), True), evicted))
```

`decode_saved_index` reads the saved index `index` that the Rust release writes (`docs/stored-formats.md`, "Cache
saved index"), and `load_held` loads it only when `.stage/` still has the stamp the file says. An entry by extents
is checked and counted, not kept: this cache has no `extents-v1/`.

`Evictor.evict` brings the use of the open `packs-v2/` entries (`OpenEntries`) down to a target: whole unheld
entries, least recently used first. An entry a holder holds is never removed, and nothing is evicted in the grace
window after the evictor is made. Making an evictor takes `EvictorLock`, the `flock` on `packs-v2/.lock`.
`Evictor.make_room` is the same order for room: it removes whole unheld entries until those removed had at least
the bytes asked. `CacheRoom` is that room for a writer beside the cache, the put directory's stage on the cache's
volume: it shares the cache's open entries and evictor (`ArcPointer`), so a hold a reader or a fill takes keeps its
entry, and `free` gives the bytes it removed. Its evictor is made on komira's `MonotonicClock`, in milliseconds:

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from std.memory import ArcPointer
from std.tempfile import mkdtemp
from tierstore_cache import CacheRoom, EntryStore, EvictConfig, Evictor, EvictorLock, HolderId, OpenEntries, PackId
from tierstore_cache import PackRoot

var dir = mkdtemp()
var store = EntryStore(dir)
var entries = ArcPointer[OpenEntries](OpenEntries())
var root = PackRoot.digest(List[UInt8](length=32, fill=UInt8(1)))
var old = entries[].add(store.open(PackId(String("old"), root.copy()), UInt64(1 << 20)))
_ = old[].claim(UInt32(0))
var held = entries[].add(store.open(PackId(String("held"), root.copy()), UInt64(1 << 20)))
_ = held[].claim(UInt32(0))
held[].hold(HolderId(1))
var evictor = ArcPointer[Evictor](Evictor(EvictorLock.acquire(dir), EvictConfig(budget_bytes=0, grace_ms=0), 0))
var room = CacheRoom(dir, entries, evictor)
assert_equal(room.free(UInt64(1)), UInt64(1 << 20))  # the unheld entry went, whole
assert_equal(room.free(UInt64(1)), UInt64(0))  # the held one stays
assert_equal(len(entries[]), 1)
```

`Admission.reserve` admits a job's bytes when they fit 900 thousandths of the budget beside the bytes already
reserved (else `budget`), the whole budget (else `oversize`), and what the device can give, its free bytes and the
cache's entries (else `enospc`, after the device was asked for room). A `Reservation` gives its bytes back when it is
destroyed.

## The hash lane

`hash_threads` is the Rust rule for how many hash threads a node runs: `ceil(1.2 x target / core)`, the cache write
ceiling over one core's SHA-256 rate, from 1 to the CPUs and at most `QUEUE_CELLS` (32). `HashLane.start(n, ...)`
runs exactly `n` threads, the I/O lane of a komira `PerCoreAsyncRuntime` (`async_rt`), for the life of the lane, and
judges each cell against the SHA-256 it should have. At most 32 cells are held at once, 16 of them recheck cells;
`submit` never waits: it gives a ticket, or hands the job back ("full", "recheck full") for the caller to submit
again. Fills are hashed before recheck cells. The bytes go in and come back with the verdict, never copied:

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from crypto import sha256
from tierstore_cache import (
    BytesPerSec,
    CellJob,
    DEFAULT_TARGET_RATE,
    HashLane,
    Sha256Cells,
    Verdict,
    VerifyPriority,
    hash_threads,
)

var n = hash_threads(DEFAULT_TARGET_RATE, BytesPerSec(UInt64(290_000_000)), 88)
assert_equal(n, 3)  # 500 MB/s on a core without SHA-NI
var lane = HashLane[Sha256Cells].start(n, Sha256Cells())
var bytes = List[UInt8](length=1000, fill=7)
var expected = sha256(Span(bytes))
var sub = lane.submit(CellJob(UInt32(0), expected^, bytes^, VerifyPriority.FILL))
assert_true(sub.accepted())
var done = sub.take_ticket().wait()
assert_true(done.verdict == Verdict.MATCH)
assert_equal(len(done.bytes), 1000)  # the same buffer, back to the caller
lane.shutdown()
```

## The tree store

`TreeStore` keeps the node-local trees beside the cache, in the files the Rust release writes and reads
(`docs/stored-formats.md`, "Tree store files"): `trees/<T>/records` and `sources` for a tree of records (or `image`
for a version 2 tree list), `ready` once its ranges were held, and one JSON file `placements/<id>` per placement, the
tree at a set of locations (a bucket prefix of the S3 front, or a path under the mount). `create` writes a new tree
under `trees/.new-<n>` and renames it whole; the same tree at the same locations again only moves the lease. `open`
reads the directory back and drops, with the Rust reasons (`dropped()`), what does not read or hash to its name, a
placement whose lease ended, and the trees no placement reaches. `release` ends a placement at once (its tree goes
with the last placement that reaches it), `renew` moves the end of its lease (at most `ttl_max_ms` from now, never
earlier), and `fs_paths` lists the paths under the mount that placements are at: what the mount provider asks of the
store. Time is an argument; nothing reads a clock:

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from std.tempfile import mkdtemp
from tstr_codec import NewEntry, TreeDigest, TreeLimits, build_tree
from tierstore_cache import Location, TreesConfig, TreeStore
from tierstore_cache.tree_store_testing import AllHeld

var root = mkdtemp()
var entries = List[NewEntry]()
entries.append(NewEntry.file("bin/cc", TreeDigest.of("cc".as_bytes()), 2))
var built = build_tree(None, entries, TreeLimits())
var at = List[Location]()
at.append(Location.s3("build-cas", "rec/"))
var store = TreeStore.open(root, TreesConfig(), True, UInt64(1000), AllHeld())
var made = store.create(built, at, UInt64(60_000), False, UInt64(1000))
assert_true(made.new_tree)
var found = store.locate_s3("build-cas", "rec/bin/cc", UInt64(1000)).value().copy()
assert_equal(found.path, "bin/cc")
var again = TreeStore.open(root, TreesConfig(), True, UInt64(61_000), AllHeld())
assert_equal(len(again.trees()), 0)  # the lease ended: the placement and its tree are dropped
```

## The write-behind outbox

A node whose policy opens a prefix to write-behind (`ack = "page"` or `"disk"` with `writers = "node"`,
docs/design/ack-levels.md) answers a `PUT` or `DELETE` once it is in the outbox, and copies it upstream later. The
outbox is driven by one owner: nothing in it starts a thread or waits on a lock. Where the Rust release waits, a
call here answers instead (`Lanes.begin` gives none while every lane is taken; the copier asks its owner for calls
and takes their answers).

`route_of` decides where a write goes: behind under an open prefix, at the level asked or set, or through at the
node's own level. A prefix that no node owns (no policy opens it with `writers = "node"`) is refused for
write-behind and counted as not open:

<!-- mojo-hidden from std.testing import assert_equal, assert_false, assert_true -->
```mojo
from tierstore_cache import AckCache, AckLevel, AckNode, AckPolicy, OpenPrefix, OrderedPolicy, OutboxRouting
from tierstore_cache import asked_level, route_of

var policies = List[AckPolicy]()
policies.append(AckPolicy(String("wb/"), Optional[AckLevel](AckLevel.DISK)))
var open = List[OpenPrefix]()
open.append(OpenPrefix(String("wb/"), Optional[String](), Optional[UInt32]()))
var ordered = List[OrderedPolicy]()
ordered.append(OrderedPolicy(String("wb/"), Optional[String]()))
var routing = OutboxRouting(True, open^, ordered^, List[String]())
var node = AckNode(Optional[AckCache](AckCache(AckLevel.HOT, policies^)), Optional[OutboxRouting](routing^))
var asked = List[String]()
asked.append("page")
var behind = route_of(node, "wb/a", asked_level(asked))
assert_equal(String(behind.behind.value().level.name()), "page")
var other = route_of(node, "other/a", asked_level(asked))
assert_false(Bool(other.behind))  # no open prefix holds other/: it goes through
assert_equal(node.outbox.value().not_open_count, UInt64(1))
```

The records are written into lane files (`docs/stored-formats.md`, "Outbox lane file" and "Outbox floor file"),
one record in a lane at a time, numbered in the order they commit, and synced in rounds; `open_lanes` replays the
files a start finds. `MemLaneFs` holds the files in memory and can crash, for the tests:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_cache import LaneConfig, LaneCrash, MemLaneFs, open_lanes
from tierstore_cache.lane_testing import lane_bytes_of, put_header, write_record
from tierstore_cache import BehindLevel

var fs = MemLaneFs()
var opened = open_lanes(fs.share(), LaneConfig(2, UInt64(1) << 20))
var lanes = opened.lanes.share()
var stored = write_record(lanes, put_header("wb/a", BehindLevel.DISK), lane_bytes_of("bytes"))
assert_equal(stored.seq, 1)
var again = open_lanes(fs.crash(LaneCrash.PROCESS), LaneConfig(2, UInt64(1) << 20))
assert_equal(len(again.replay.records), 1)
assert_equal(again.replay.next_seq, 2)
```

`OutboxIndex` holds the records that have not passed, by sequence number, key and lane: a read finds a key's newest
record there before the cache, and a lane file is freed once none of its records is left:

<!-- mojo-hidden from std.testing import assert_equal, assert_true -->
```mojo
from tierstore_cache import IndexKind, IndexLocation, IndexRecord, LaneId, OutboxIndex, OutboxSeq

var index = OutboxIndex(1000)
var where = IndexLocation(LaneId(UInt64(0)), UInt64(0), UInt64(5))
index.insert(IndexRecord(String("wb/a"), OutboxSeq(UInt64(1)), IndexKind.PUT, where, UInt64(0)))
assert_true(index.lookup("wb/a").value().is_live)
_ = index.pass_record(OutboxSeq(UInt64(1)))
assert_true(not index.lookup("wb/a"))
```

`Copier` copies the records upstream in their order groups, the records of a key in order, with its retries on a
clock it is given. `CopierRig` is the owner its tests run it with, over an upstream in memory:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from tierstore_cache import CopyWriteMode
from tierstore_cache.copier_testing import CopierRig, copier_group, copier_rig_config, copier_seq

var rig = CopierRig.replacing(copier_rig_config())
rig.put(1, "w/1", "one", CopyWriteMode.create())
rig.run()
assert_equal(rig.copier.counts().created, 1)
assert_equal(rig.copier.watermark(copier_group("g")), copier_seq(1))
```

## The verb `tierstore gc legacy`

`gc_legacy.mojo` is the Rust release's `tierstore gc legacy --config <file> [--apply]`
(`crates/tierstore/src/server/verbs/gc_legacy.rs`, step T23), which removes the digest-v1 layout of a cache node's
cache directory: `obj/`, `.stage/` and `extents-v1/` under `local_cache.path`, never `packs-v2/`, the lock file
`.lock` or any other file. The node file is read as a raw TOML table with komira's `toml` (only `local_cache.path`;
nothing else of it is checked or shown). Each directory is walked depth first with komira's `libc`, one file at a
time, a link removed and never followed, and the verb says on stdout `would remove <dir>: <n> files, <n> bytes` (or
`removed ...`) for each, then `left as it is: <cache>/packs-v2`. Without `--apply` it writes nothing. With it, it
takes `<cache>/.lock` first, without waiting (`gc_legacy_lock.mojo`: never through a link, never on a network file
system, exclusive, and held only on the file the name still leads to), and exits 1 with nothing removed when a
tierstore holds it. It lowers its CPU priority to nice 19 once the file is read, and a priority that cannot be
lowered is a warning on stderr. Exit status: 0 done, 1 lock held or a file that cannot be read or removed, 2 a usage
error or a file that names no cache directory (no `local_cache.path`, or one that is not a string, is empty or is only
ASCII whitespace). `gc_legacy_args.mojo` parses the arguments as clap does and holds the
two help pages, which `tests/test_gc_legacy_reference.mojo` reads from `crates/tierstore/tests/command_reference.md`
and holds to byte for byte. The output and the priority are seams (`GcOut`, `Nicer`), so a test collects the lines
and makes the lowering fail; a system error is komira's words (`EACCES (errno 13)`), not the operating system's:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo
from std.os import makedirs
from std.tempfile import mkdtemp
from tierstore_cache.gc_legacy import GcLines, LoweredNicer, gc_main_with

var root = mkdtemp()
makedirs(String(root, "/cache/obj/ab"), exist_ok=True)
with open(String(root, "/cache/obj/ab/x"), "w") as file:
    file.write("hello")
with open(String(root, "/node.toml"), "w") as file:
    file.write(String("[local_cache]\npath = \"", root, "/cache\"\n"))
var argv = List[String]()
argv.append("tierstore")
argv.append("gc")
argv.append("legacy")
argv.append("--config")
argv.append(String(root, "/node.toml"))
var lines = GcLines()
var code = gc_main_with(argv, lines.copy(), LoweredNicer())
assert_equal(code, 0)
assert_equal(lines.out_lines()[0], String("would remove ", root, "/cache/obj: 1 files, 5 bytes"))
assert_equal(lines.out_lines()[3], String("left as it is: ", root, "/cache/packs-v2"))
```

`GcOut` and `Nicer` are traits, so a caller can put its own output and priority behind the verb. Here an output keeps
only stderr, and a priority that cannot be lowered is a warning while the run goes on (exit 0). `gc_main` is the verb
on this system, with `SystemOut` and `SystemNicer`: its help prints the page and exits 0 before anything is read or
lowered:

<!-- mojo-hidden from std.testing import assert_equal -->
```mojo module
from std.memory import ArcPointer
from std.os import makedirs
from std.tempfile import mkdtemp
from tierstore_cache.gc_legacy import GcOut, Nicer, gc_main, gc_main_with


struct ErrOnly(GcOut):
    var err: ArcPointer[List[String]]

    def __init__(out self):
        self.err = ArcPointer(List[String]())

    def __init__(out self, *, copy: Self):
        self.err = copy.err

    def out_line(mut self, line: String) raises:
        pass

    def err_line(mut self, line: String):
        self.err[].append(line)


struct Unlowered(Nicer):
    def __init__(out self):
        pass

    def lower(mut self) raises:
        raise Error("EPERM (errno 1)")


def main() raises:
    var root = mkdtemp()
    makedirs(String(root, "/cache"), exist_ok=True)
    with open(String(root, "/node.toml"), "w") as file:
        file.write(String("[local_cache]\npath = \"", root, "/cache\"\n"))
    var argv = List[String]()
    argv.append("tierstore")
    argv.append("gc")
    argv.append("legacy")
    argv.append(String("--config=", root, "/node.toml"))
    var out = ErrOnly()
    assert_equal(gc_main_with(argv, out.copy(), Unlowered()), 0)
    assert_equal(out.err[][0], "tierstore gc legacy: warning: the CPU priority was not lowered: EPERM (errno 1)")

    var help = List[String]()
    help.append("tierstore")
    help.append("gc")
    help.append("--help")
    assert_equal(gc_main(help), 0)
```

`try_take` (`gc_legacy_lock.mojo`) is the lock `--apply` holds: a `CacheLock` while another open file does not hold
it, none while one does, and free again once the `CacheLock` is dropped:

<!-- mojo-hidden from std.testing import assert_false, assert_true -->
```mojo
from std.tempfile import mkdtemp
from tierstore_cache.gc_legacy_lock import try_take

var lock_path = String(mkdtemp(), "/.lock")
var held = try_take(lock_path)
assert_true(Bool(held))
assert_true(held.value().is_current())
assert_false(Bool(try_take(lock_path)))
_ = held^  # the lock is dropped here, and with it freed
assert_true(Bool(try_take(lock_path)))
```

## Build files

`BUCK` builds the package with komira's `mojo_library`; komira is the git external cell `komira` (`.buckconfig`).
`buck2 build //src/tierstore_cache:tierstore_cache` runs every test of `tests/` and the examples above, and makes
the package only when they all pass. `tests/test_sidecar_fixture.mojo` reads the Rust release's sidecar fixtures,
`crates/tierstore/tests/stored_formats/fixtures/cache_sidecar*.json`, `tests/test_saved_index_fixture.mojo` its saved
index fixtures, `cache_index*.jsonl`, and `tests/test_stored_formats_row.mojo` reads
`docs/stored-formats.md`, each staged at its path by `test_data`. A test of the entries reads a cell into a buffer
of komira's `BufferPool` (`byte_buffer`). `tests/test_tree_store_fixture.mojo` writes and reads the tree store
fixtures of the Rust release, `crates/tierstore/tests/stored_formats/fixtures/tree_store/`.
`tests/test_outbox_lane_fixtures.mojo` writes and replays the Rust release's outbox lane and floor fixtures,
`outbox_lane_v1*.bin` and `outbox_floor_v1.bin`. The journal's tests run on `MemFs` and read no clock: a crash is a
call that fails, at an operation the test names.
