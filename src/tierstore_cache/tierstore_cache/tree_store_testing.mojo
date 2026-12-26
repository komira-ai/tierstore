# =============================================================================
# tree_store_testing.mojo: what the tests of the tree store share: scratch
# directories, the fakes of what the cache says it holds (`SpanCheck`), the
# entries of a small tree whose files are members of one pack, a version 2
# tree list of the same tree, and the calls that turn a refusal into a value.
#
# It is the Mojo form of the Rust release's `Bench` in
# crates/tierstore/src/server/local_cache/trees/testing.rs, without the cache:
# the pack's three blobs (1000, 2000 and 3000 bytes) are named by digests of
# their own, and nothing here reads a clock.
# =============================================================================

from std.os import getenv, makedirs
from std.testing import assert_true

from tstr_codec import BlobSource, BuiltTree, NewEntry, TreeDigest, TreeLimits, build_tree
from tstree_codec import ListEntry, TreeList, encode_v2

from .tree_location import Location
from .tree_start import discard
from .tree_state import SpanCheck, TreesConfig, read_file
from .tree_store import Created, TreeStore, TreeStoreError

comptime PACK = "cas/pack/one"
"""The key of the pack the files of the small tree are members of."""

comptime HOUR: UInt64 = 3_600_000
"""One hour, in milliseconds."""


def scratch(name: String) raises -> String:
    """A new empty directory `name` under the test's scratch directory."""
    var tmp = getenv("TEST_TMPDIR", "")
    assert_true(tmp.byte_length() > 0, "TEST_TMPDIR is unset; run under the test runner")
    var dir = String(tmp, "/", name)
    discard(True, dir)
    makedirs(dir, exist_ok=True)
    return dir^


struct AllHeld(Movable, SpanCheck):
    """A cache that holds every range it is asked of."""

    def __init__(out self):
        pass

    def holds_span(self, key: String, offset: UInt64, size: UInt64) -> Bool:
        """Always true."""
        return True


struct NoneHeld(Movable, SpanCheck):
    """A cache that holds no range."""

    def __init__(out self):
        pass

    def holds_span(self, key: String, offset: UInt64, size: UInt64) -> Bool:
        """Always false."""
        return False


@fieldwise_init
struct HeldRange(Copyable, Movable):
    """A range of an object a `HeldSpans` cache holds."""

    var key: String
    var offset: UInt64
    var size: UInt64


struct HeldSpans(Movable, SpanCheck):
    """A cache that holds exactly the ranges it was given."""

    var held: List[HeldRange]

    def __init__(out self, var held: List[HeldRange]):
        self.held = held^

    def holds_span(self, key: String, offset: UInt64, size: UInt64) -> Bool:
        """Whether the range is one of those given."""
        for i in range(len(self.held)):
            if self.held[i].key == key and self.held[i].offset == offset and self.held[i].size == size:
                return True
        return False


def blob_digest(blob: Int) -> TreeDigest:
    """The SHA-256 the tests give the blob `blob` of the pack."""
    var text = String("blob ", blob)
    return TreeDigest.of(text.as_bytes())


def empty_digest() -> TreeDigest:
    """The SHA-256 of nothing."""
    var empty = List[UInt8]()
    return TreeDigest.of(Span(empty))


def small_entries() raises -> List[NewEntry]:
    """The entries of the small tree: three files that are members of the
    pack (1000, 2000 and 3000 bytes, the first with mode 04755), an empty
    directory, a symbolic link and an empty file."""
    var out = List[NewEntry]()
    out.append(
        NewEntry.file("bin/tool", blob_digest(0), 1000, mode=UInt16(0o4755), source=BlobSource(String(PACK), 0))
    )
    out.append(NewEntry.file("bin/other", blob_digest(1), 2000, source=BlobSource(String(PACK), 1000)))
    out.append(NewEntry.file("lib/deep/data", blob_digest(2), 3000, source=BlobSource(String(PACK), 3000)))
    out.append(NewEntry.dir("empty"))
    out.append(NewEntry.symlink("link", "bin/tool"))
    out.append(NewEntry.file("zero", empty_digest(), 0))
    return out^


def built_of(entries: List[NewEntry]) raises -> BuiltTree:
    """The tree of `entries` under the default limits."""
    return build_tree(None, entries, TreeLimits())


def small_tree() raises -> BuiltTree:
    """The small tree: 4 files, 6000 bytes, one pack."""
    return built_of(small_entries())


def dir_tree(path: String) raises -> BuiltTree:
    """A tree of one empty directory at `path` below the root: each path gives
    another tree."""
    var entries = List[NewEntry]()
    entries.append(NewEntry.dir(path))
    return built_of(entries)


def tree_over(path: String, tree: TreeDigest) raises -> BuiltTree:
    """A tree that holds the tree `tree` by digest at `path`."""
    var entries = List[NewEntry]()
    entries.append(NewEntry.tree(path, tree))
    return built_of(entries)


def image_bytes() raises -> List[UInt8]:
    """The version 2 tree list of the small tree: the same paths, kinds and
    sources."""
    var entries = List[ListEntry]()
    entries.append(ListEntry.file("bin/tool", 0o4755, 1000, BlobSource(String(PACK), 0), blob_digest(0)))
    entries.append(ListEntry.file("bin/other", 0o644, 2000, BlobSource(String(PACK), 1000), blob_digest(1)))
    entries.append(ListEntry.file("lib/deep/data", 0o644, 3000, BlobSource(String(PACK), 3000), blob_digest(2)))
    entries.append(ListEntry.dir("empty", 0o755))
    entries.append(ListEntry.symlink("link", "bin/tool"))
    entries.append(ListEntry.file("zero", 0o644, 0, None, empty_digest()))
    return encode_v2(TreeList(entries^))


def fs_at(path: String) raises -> Location:
    """The location `path` under the mount."""
    return Location.fs(path)


def s3_at(prefix: String) raises -> Location:
    """The location `prefix` of the bucket `build-cas`."""
    return Location.s3("build-cas", prefix)


def at_one(first: Location) -> List[Location]:
    """A list of one location."""
    var out = List[Location]()
    out.append(first.copy())
    return out^


def at_two(first: Location, second: Location) -> List[Location]:
    """A list of two locations, in this order."""
    var out = List[Location]()
    out.append(first.copy())
    out.append(second.copy())
    return out^


def open_store(root: String, now_ms: UInt64 = 0) raises -> TreeStore:
    """The store over `root` as its owner, with the default settings and a
    cache that holds every range."""
    return TreeStore.open(root, TreesConfig(), True, now_ms, AllHeld())


def open_with(root: String, config: TreesConfig, now_ms: UInt64 = 0) raises -> TreeStore:
    """The store over `root` as its owner, with `config`."""
    return TreeStore.open(root, config, True, now_ms, AllHeld())


def put(mut store: TreeStore, built: BuiltTree, at: List[Location], now_ms: UInt64 = 0) raises -> Created:
    """A create of `built` at `at` with the default ttl, not ready."""
    return store.create(built, at, None, False, now_ms)


def refusal(
    mut store: TreeStore, built: BuiltTree, at: List[Location], ttl_ms: Optional[UInt64], ready: Bool, now_ms: UInt64
) -> Optional[TreeStoreError]:
    """The error a create of `built` raises, none if it is made."""
    try:
        _ = store.create(built, at, ttl_ms, ready, now_ms)
    except e:
        return e.copy()
    return None


def image_refusal(
    mut store: TreeStore, var bytes: List[UInt8], digest: TreeDigest, at: List[Location], now_ms: UInt64
) -> Optional[TreeStoreError]:
    """The error a create of the image `bytes` raises, none if it is made."""
    try:
        _ = store.create_image(bytes^, digest, at, None, False, now_ms)
    except e:
        return e.copy()
    return None


def text_of(error: Optional[TreeStoreError]) -> String:
    """The text of `error`, or `made` when there is none."""
    if not error:
        return String("made")
    return error.value().message.copy()


def bytes_of(path: String) raises -> List[UInt8]:
    """The content of the file `path`."""
    return read_file(path)
