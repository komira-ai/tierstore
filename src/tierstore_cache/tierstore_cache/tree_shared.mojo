# =============================================================================
# tree_shared.mojo: one tree store shared by the threads of a serving node.
#
# A serving node has one tree store over its cache directory, which two parts
# of it use from threads of their own: the mount provider places and
# releases trees from the thread that serves its socket, and the tree core of
# the mount finds the placement of a path, and reads its tree, from the
# threads that read the mount. Each holds a `SharedTrees`: copies are one
# store, and each call takes the store's lock for its length, so a placement
# the provider makes is the one the mount finds at its next lookup, and a
# release is gone from both at once.
#
# Its calls are `TreeStore`'s (tree_store.mojo), with the same arguments,
# answers and refusals; the lock is given back however a call ends. A
# `TreeStore` is taken where a `SharedTrees` is wanted (the store becomes the
# one shared store of the handle), so a caller that has one store and one
# user of it needs no handle of its own.
#
# The lock is komira's `SpinMutex`, which sleeps after a few tries: a call
# that writes a tree's files (a create, a release) holds it while it writes,
# and a lookup of the mount waits for that write and no longer.
# =============================================================================

from std.memory import ArcPointer

from sync import SpinMutex
from tstr_codec import BuiltTree, TreeDigest

from .tree_location import Located, Location, PlacementId
from .tree_mount import MountError, MountPlace, MountTree
from .tree_state import Dropped, TreesConfig
from .tree_store import Created, PlacementInfo, TreeStore, TreeStoreError


struct _Held(Movable):
    """The store and the lock of its calls."""

    var lock: SpinMutex
    var store: TreeStore

    def __init__(out self, var store: TreeStore):
        self.lock = SpinMutex()
        self.store = store^


struct SharedTrees(Copyable, Movable):
    """A handle to one tree store that several threads call (the module
    header): copies are the same store."""

    var _held: ArcPointer[_Held]

    @implicit
    def __init__(out self, var store: TreeStore):
        """The handle of `store`, which no one else holds."""
        self._held = ArcPointer(_Held(store^))

    def __init__(out self, *, copy: Self):
        self._held = copy._held

    def config(self) -> TreesConfig:
        """The settings the store was opened with."""
        self._held[].lock.lock()
        var config = self._held[].store.config()
        self._held[].lock.unlock()
        return config^

    def dropped(self) -> List[Dropped]:
        """What the read of the directory dropped, with the reason of each."""
        self._held[].lock.lock()
        var dropped = self._held[].store.dropped()
        self._held[].lock.unlock()
        return dropped^

    def placement_count(self) -> Int:
        """The placements the store holds."""
        self._held[].lock.lock()
        var count = self._held[].store.placement_count()
        self._held[].lock.unlock()
        return count

    def tree_count(self) -> Int:
        """The trees the store holds."""
        self._held[].lock.lock()
        var count = self._held[].store.tree_count()
        self._held[].lock.unlock()
        return count

    def trees(self) -> List[TreeDigest]:
        """The trees the store holds, ascending bytewise."""
        self._held[].lock.lock()
        var trees = self._held[].store.trees()
        self._held[].lock.unlock()
        return trees^

    def is_ready(self, tree: TreeDigest) -> Bool:
        """Whether the store holds `tree` and every range of it was said to be
        in the cache."""
        self._held[].lock.lock()
        var ready = self._held[].store.is_ready(tree)
        self._held[].lock.unlock()
        return ready

    def placement(self, id: PlacementId, now_ms: UInt64) -> Optional[PlacementInfo]:
        """What the store knows of the placement `id`, if its lease has not
        ended at `now_ms`."""
        self._held[].lock.lock()
        var info = self._held[].store.placement(id, now_ms)
        self._held[].lock.unlock()
        return info^

    def locate_s3(self, bucket: String, key: String, now_ms: UInt64) -> Optional[Located]:
        """The placement the key `key` of the bucket `bucket` falls under."""
        self._held[].lock.lock()
        var found = self._held[].store.locate_s3(bucket, key, now_ms)
        self._held[].lock.unlock()
        return found^

    def locate_fs(self, path: String, now_ms: UInt64) -> Optional[Located]:
        """The placement the path `path` under the mount falls under."""
        self._held[].lock.lock()
        var found = self._held[].store.locate_fs(path, now_ms)
        self._held[].lock.unlock()
        return found^

    def create(
        mut self,
        built: BuiltTree,
        at: List[Location],
        ttl_ms: Optional[UInt64],
        ready: Bool,
        now_ms: UInt64,
    ) raises TreeStoreError -> Created:
        """`TreeStore.create`, under the lock."""
        self._held[].lock.lock()
        try:
            var created = self._held[].store.create(built, at, ttl_ms, ready, now_ms)
            self._held[].lock.unlock()
            return created^
        except e:
            self._held[].lock.unlock()
            raise e^

    def create_image(
        mut self,
        var bytes: List[UInt8],
        digest: TreeDigest,
        at: List[Location],
        ttl_ms: Optional[UInt64],
        ready: Bool,
        now_ms: UInt64,
    ) raises TreeStoreError -> Created:
        """`TreeStore.create_image`, under the lock."""
        self._held[].lock.lock()
        try:
            var created = self._held[].store.create_image(bytes^, digest, at, ttl_ms, ready, now_ms)
            self._held[].lock.unlock()
            return created^
        except e:
            self._held[].lock.unlock()
            raise e^

    def release(mut self, id: PlacementId, now_ms: UInt64) raises TreeStoreError:
        """`TreeStore.release`, under the lock."""
        self._held[].lock.lock()
        try:
            self._held[].store.release(id, now_ms)
        except e:
            self._held[].lock.unlock()
            raise e^
        self._held[].lock.unlock()

    def renew(mut self, id: PlacementId, ttl_ms: UInt64, now_ms: UInt64) raises TreeStoreError -> UInt64:
        """`TreeStore.renew`, under the lock."""
        self._held[].lock.lock()
        try:
            var until = self._held[].store.renew(id, ttl_ms, now_ms)
            self._held[].lock.unlock()
            return until
        except e:
            self._held[].lock.unlock()
            raise e^

    def fs_paths(self, now_ms: UInt64) -> List[String]:
        """The paths under the mount that placements hold."""
        self._held[].lock.lock()
        var paths = self._held[].store.fs_paths(now_ms)
        self._held[].lock.unlock()
        return paths^

    def root(self) -> String:
        """The cache directory the store is over."""
        self._held[].lock.lock()
        var root = self._held[].store.root()
        self._held[].lock.unlock()
        return root^

    def mount_place(self, path: String, now_ms: UInt64) -> MountPlace:
        """Where the path `path` under the mount is."""
        self._held[].lock.lock()
        var place = self._held[].store.mount_place(path, now_ms)
        self._held[].lock.unlock()
        return place^

    def mount_tree(self, id: PlacementId, now_ms: UInt64) raises MountError -> MountTree:
        """`TreeStore.mount_tree`, under the lock."""
        self._held[].lock.lock()
        try:
            var tree = self._held[].store.mount_tree(id, now_ms)
            self._held[].lock.unlock()
            return tree^
        except e:
            self._held[].lock.unlock()
            raise e^
