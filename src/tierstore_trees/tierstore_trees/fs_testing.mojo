# =============================================================================
# fs_testing.mojo: what the tests of the tree core run on (the Rust release's
# crates/tierstore/src/server/treefs/testing.rs, the part of it the placed
# trees need): pack files in a scratch directory that answer the core's asks
# for spans as the node's cache does (`PackFiles`), a fill that does not
# answer until the test lets it (`FillGate`), a listing that keeps what a
# readdir gives (`Listing`), and cores over a tree store (`fixture_core`,
# `empty_core`).
# =============================================================================

from std.memory import ArcPointer
from std.time import sleep

from atomic_alias import AtomicI32
from tierstore_cache import Created, Location, TreeStore as NodeTrees, TreesConfig
from tierstore_cache.tree_state import make_directory, path_exists, read_file, write_file
from tierstore_cache.tree_store_testing import AllHeld
from tstr_codec import BuiltTree, TreeDigest

from .fs_core import CoreSettings, DirItem, DirSink, Entry, HeldSpan, Looked, PackSpans, TreeCore
from .fs_ino import ROOT
from .seams import VirtualTicks
from .testing import scratch

comptime OWNER_UID: UInt32 = 1000
"""The owner the rig's core gives every entry of a tree."""
comptime OWNER_GID: UInt32 = 1001

comptime FsCore = TreeCore[PackFiles, VirtualTicks]
"""The core of the tests."""

comptime FIXTURE_NOW: UInt64 = 1_800_000_001_000
"""A time within the leases of the fixtures' placements, which were made at
1800000000000 for an hour."""

comptime FIXTURE_END: UInt64 = 1_800_003_600_000
"""When the leases of the fixtures' placements end."""

comptime REC_ID = "1ea84a645b67ca2df9564c4d6b6401a8"
"""The placement of the fixtures' tree of records, at `rec` (and at the
prefix `rec/` of the bucket `build-cas`)."""

comptime IMG_ID = "d8471bc0cf711835fef56ba7a683f15e"
"""The placement of the fixtures' image tree, at `img`."""

comptime FIXTURES = "crates/tierstore/tests/stored_formats/fixtures/"
"""Where BUCK's `test_data` stages the stored-format fixtures of the Rust
release, by their path in the repository."""


comptime GATE_WAIT_MS = 60_000
"""The longest a `FillGate` holds a fill, or `wait_entered` waits for one,
before it fails: a test that never opens its gate fails instead of
hanging."""


struct _GateWords(Movable):
    var entered: AtomicI32
    var open: AtomicI32

    def __init__(out self):
        self.entered = AtomicI32(Int32(0))
        self.open = AtomicI32(Int32(0))


struct FillGate(Copyable, Movable):
    """A fill that does not answer until the test opens it: each ask of the
    `PackFiles` it is given to counts itself (`entered`), then waits until
    the gate is open. Its copies share one gate, so the test keeps a copy and
    opens the one the core holds."""

    var _words: ArcPointer[_GateWords]

    def __init__(out self):
        self._words = ArcPointer(_GateWords())

    def __init__(out self, *, copy: Self):
        self._words = copy._words

    def entered(self) -> Int:
        """How many asks came to the gate."""
        return Int(self._words[].entered.load())

    def open(self):
        """Lets every ask that waits, and every later one, through."""
        self._words[].open.store(Int32(1))

    def wait_entered(self, count: Int) raises:
        """Waits until `count` asks came to the gate. Raises `the fill gate
        saw <n> asks, not <count>` after `GATE_WAIT_MS`."""
        for _ in range(GATE_WAIT_MS):
            if self.entered() >= count:
                return
            sleep(0.001)
        raise Error(String("the fill gate saw ", self.entered(), " asks, not ", count))

    def pass_through(self) raises:
        """An ask: counted, then held until the gate is open. Raises `the
        fill gate was never opened` after `GATE_WAIT_MS`."""
        _ = self._words[].entered.fetch_add(Int32(1))
        for _ in range(GATE_WAIT_MS):
            if self._words[].open.load() != 0:
                return
            sleep(0.001)
        raise Error("the fill gate was never opened")


struct PackFiles(PackSpans):
    """The packs of the node's cache, each a file of the scratch directory
    `dir` holding the bytes a test put there. A span is given, as the cache
    gives one, only if its bytes hash to the file's digest; one of a pack the
    cache does not have, or whose bytes do not hash, is refused with the
    cache's words. Every ask is counted, a test may make every ask fail
    (`fail`), and one given a `gate` holds every ask until it opens."""

    var dir: String
    var keys: List[String]
    var bodies: List[List[UInt8]]
    var asks: Int
    var fail: String
    var gate: Optional[FillGate]

    def __init__(out self, var dir: String):
        self.dir = dir^
        self.keys = List[String]()
        self.bodies = List[List[UInt8]]()
        self.asks = 0
        self.fail = String()
        self.gate = None

    def path_of(self, pack: String) -> String:
        """The file the pack `pack` is in, if the cache holds it."""
        for i in range(len(self.keys)):
            if self.keys[i] == pack:
                return String(self.dir, "/pack-", i)
        return String(self.dir, "/missing")

    def put(mut self, pack: String, offset: UInt64, bytes: List[UInt8]) raises:
        """Writes `bytes` at `offset` of the pack `pack`, which the cache
        holds from now on; the bytes before them are zeros."""
        var at = -1
        for i in range(len(self.keys)):
            if self.keys[i] == pack:
                at = i
        if at < 0:
            self.keys.append(pack)
            self.bodies.append(List[UInt8]())
            at = len(self.keys) - 1
        var end = Int(offset) + len(bytes)
        while len(self.bodies[at]) < end:
            self.bodies[at].append(0)
        for i in range(len(bytes)):
            self.bodies[at][Int(offset) + i] = bytes[i]
        make_directory(self.dir)
        write_file(self.path_of(pack), Span(self.bodies[at]))

    def span(mut self, sha256: TreeDigest, size: UInt64, pack: String, offset: UInt64) raises -> HeldSpan:
        self.asks += 1
        if self.gate:
            self.gate.value().pass_through()
        if self.fail:
            raise Error(self.fail)
        var path = self.path_of(pack)
        if not path_exists(path):
            raise Error(String("fill: upstream 404: no object ", pack))
        var bytes = read_file(path)
        var start = Int(offset)
        var end = start + Int(size)
        if end > len(bytes) or not (TreeDigest.of(Span(bytes)[start:end]) == sha256):
            raise Error("span: the bytes do not hash to the file's digest")
        return HeldSpan(path, offset)


struct Listing(DirSink):
    """What a readdir gave: each name, its entry and the position after it,
    until `most` are taken, and how many it was given after that."""

    var items: List[DirItem]
    var nexts: List[UInt64]
    var most: Int
    # How many entries were given after the listing said it takes no more.
    var past_full: Int

    def __init__(out self, most: Int = 1 << 20):
        self.items = List[DirItem]()
        self.nexts = List[UInt64]()
        self.most = most
        self.past_full = 0

    def add(mut self, next: UInt64, var item: DirItem) -> Bool:
        if len(self.items) >= self.most:
            self.past_full += 1
            return False
        self.items.append(item^)
        self.nexts.append(next)
        return len(self.items) < self.most

    def names(self) -> List[String]:
        """The names given, in order."""
        var out = List[String]()
        for i in range(len(self.items)):
            out.append(self.items[i].name.copy())
        return out^


def fs_at(path: String) raises -> Location:
    """The location `path` under the mount."""
    return Location.fs(path)


def store_over(root: String, now_ms: UInt64) raises -> NodeTrees:
    """The tree store of the cache directory `root`, opened as its owner at
    `now_ms`, with the default settings."""
    return NodeTrees.open(root, TreesConfig(), True, now_ms, AllHeld())


def core_in(root: String, var trees: NodeTrees, now_ms: UInt64) raises -> FsCore:
    """A core over `trees`, at `now_ms`, owned by `OWNER_UID`:`OWNER_GID`,
    with its runtime directory `<root>/run` and its packs in
    `<root>/packs`."""
    make_directory(String(root, "/run"))
    var settings = CoreSettings(OWNER_UID, OWNER_GID, String(root, "/run"))
    return FsCore(settings^, trees^, PackFiles(String(root, "/packs")), VirtualTicks(now_ms))


def empty_core(name: String, now_ms: UInt64 = FIXTURE_NOW) raises -> FsCore:
    """A core over an empty tree store, in the scratch directory `name`."""
    var root = scratch(name)
    var cache = String(root, "/cache")
    make_directory(cache)
    return core_in(root, store_over(cache, now_ms), now_ms)


def fixture_core(name: String, now_ms: UInt64 = FIXTURE_NOW) raises -> FsCore:
    """A core over a copy of the fixtures' tree store (`copy_fixture_store`),
    in the scratch directory `name`, at `now_ms`: within the placements'
    leases by default."""
    var root = scratch(name)
    var cache = String(root, "/cache")
    copy_fixture_store(cache)
    return core_in(root, store_over(cache, now_ms), now_ms)


def copy_fixture_store(into: String) raises:
    """Copies the tree store of the stored-format fixtures
    (`fixtures/tree_store`: a tree of records placed at `rec` and at the S3
    prefix `build-cas/rec/`, and an image tree placed at `img`) into the cache
    directory `into`."""
    var files = List[String]()
    files.append("trees/704da45d28e77b0205d40810455f478caa92ca0b7d31271b49c0794ae901d899/records")
    files.append("trees/704da45d28e77b0205d40810455f478caa92ca0b7d31271b49c0794ae901d899/sources")
    files.append("trees/fec08016bb468cc39dc5155cada5ebfe6806cdb10b5d0cb58b7df724f6ac72dc/image")
    files.append("placements/1ea84a645b67ca2df9564c4d6b6401a8")
    files.append("placements/d8471bc0cf711835fef56ba7a683f15e")
    for i in range(len(files)):
        var slash = -1
        var bytes = files[i].as_bytes()
        for j in range(len(bytes)):
            if bytes[j] == 47:
                slash = j
        make_directory(String(into, "/", String(files[i][byte=0:slash])))
        var body = read_file(String(FIXTURES, "tree_store/", files[i]))
        write_file(String(into, "/", files[i]), Span(body))


def bytes_of_text(text: String) -> List[UInt8]:
    """The bytes of `text`."""
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def lookup_said(mut core: FsCore, parent: UInt64, name: String) -> String:
    """What a lookup of `name` in `parent` answers, in words: the entry,
    `absent ttl <s>`, or the errno's name."""
    try:
        var looked = core.lookup(parent, name)
        if looked.found:
            return String(looked.found.value())
        return String("absent ttl ", looked.absent_ttl_s)
    except e:
        return String(e)


def getattr_said(mut core: FsCore, ino: UInt64) -> String:
    """What a getattr of `ino` answers: the entry or the errno's name."""
    try:
        return String(core.getattr(ino))
    except e:
        return String(e)


def readlink_said(mut core: FsCore, ino: UInt64) -> String:
    """What a readlink of `ino` answers: the target or the errno's name."""
    try:
        return core.readlink(ino)
    except e:
        return String(e)


def opendir_said(mut core: FsCore, ino: UInt64) -> String:
    """What an opendir of `ino` answers: `opened` or the errno's name."""
    try:
        core.opendir(ino)
        return String("opened")
    except e:
        return String(e)


def open_said(mut core: FsCore, ino: UInt64, writing: Bool = False) -> String:
    """What an open of `ino` answers: `opened` (the handle is closed again)
    or the errno's name."""
    try:
        var fh = core.open(ino, writing)
        core.release(fh)
        return String("opened")
    except e:
        return String(e)


def found(mut core: FsCore, parent: UInt64, name: String) raises -> Entry:
    """The entry `name` in `parent` leads to; raises if there is none."""
    var looked: Looked
    try:
        looked = core.lookup(parent, name)
    except e:
        raise Error(String("the lookup of ", name, " is refused: ", e))
    if not looked.found:
        raise Error(String(name, " is absent"))
    return looked.found.value().copy()


def attr_text(ino: UInt64, kind: String, perm: UInt16, size: UInt64, nlink: UInt32, ttl: UInt64) -> String:
    """How an entry of a tree owned by the rig's owner writes."""
    return String(
        kind, " ", ino, " mode ", perm, " size ", size, " nlink ", nlink, " owner ", OWNER_UID, ":", OWNER_GID, " ttl ",
        ttl,
    )


def namespace_text(ino: UInt64, nlink: UInt32) -> String:
    """How a directory of the namespace writes."""
    return String("dir ", ino, " mode ", 0o711, " size 0 nlink ", nlink, " owner 0:0 ttl 0")


def place(mut core: FsCore, built: BuiltTree, at: List[Location]) raises -> Created:
    """Makes the tree `built` in the core's tree store and places it at `at`
    now, with the default lease."""
    var now = core.ticks().now
    return core.trees().create(built, at, None, False, now)


def place_image(mut core: FsCore, var bytes: List[UInt8], at: List[Location]) raises -> Created:
    """Makes the tree of the version 2 list `bytes` in the core's tree store
    and places it at `at` now, with the default lease."""
    var now = core.ticks().now
    var digest = TreeDigest.of(Span(bytes))
    return core.trees().create_image(bytes^, digest, at, None, False, now)


def at_paths(first: String, second: String = String()) raises -> List[Location]:
    """The fs locations `first` and, if it is given, `second`."""
    var out = List[Location]()
    out.append(Location.fs(first))
    if second.byte_length() > 0:
        out.append(Location.fs(second))
    return out^


def walk(mut core: FsCore, path: String) raises -> Entry:
    """The entry the path `path` under the mount leads to, looked up a name
    at a time from the mount's root."""
    var names = path.split("/")
    var at = UInt64(ROOT)
    var entry = Optional[Entry](None)
    for i in range(len(names)):
        var next = found(core, at, String(names[i]))
        at = next.attr.ino
        entry = Optional(next^)
    return entry.take()
