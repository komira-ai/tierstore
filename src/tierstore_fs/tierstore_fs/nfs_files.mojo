# =============================================================================
# nfs_files.mojo: the files the NFS front keeps open (the Rust release's
# crates/tierstore/src/server/treefs/nfs/fdcache.rs).
#
# NFS has no open and no close: every READ names a file by its handle. The
# front opens a file of the tree core at its first READ (which asks the node
# for the span of the pack that holds it, filling it if the cache does not)
# and keeps the open file for the READs after it. The files are kept in
# `fs.nfs.fd_cache_shards` shards by inode number (the number modulo the
# shards), each keeping its `fs.nfs.fd_cache_per_shard` files in the order
# they were opened: a shard that is full gives back its oldest, which the
# front closes. A file kept again keeps its place, and gives back the open
# file it replaces. Both sizes are at least 1, and fixed at the start.
# =============================================================================


struct _Shard(Movable):
    """The files of one shard, oldest first: their inode numbers and the
    handles of their open files."""

    var inos: List[UInt64]
    var handles: List[UInt64]

    def __init__(out self):
        self.inos = List[UInt64]()
        self.handles = List[UInt64]()

    def find(self, ino: UInt64) -> Int:
        for i in range(len(self.inos)):
            if self.inos[i] == ino:
                return i
        return -1


struct OpenFiles(Movable):
    """The open files the front keeps (the module header)."""

    var _shards: List[_Shard]
    var _per_shard: Int

    def __init__(out self, shards: Int, per_shard: Int):
        """A cache of `shards` shards of `per_shard` files each (at least 1
        of each)."""
        var count = max(1, shards)
        self._shards = List[_Shard](capacity=count)
        for _ in range(count):
            self._shards.append(_Shard())
        self._per_shard = max(1, per_shard)

    def _shard(self, ino: UInt64) -> Int:
        return Int(ino % UInt64(len(self._shards)))

    def get(self, ino: UInt64) -> Optional[UInt64]:
        """The handle of the open file of `ino`, if it is kept."""
        ref shard = self._shards[self._shard(ino)]
        var at = shard.find(ino)
        if at < 0:
            return None
        return shard.handles[at]

    def insert(mut self, ino: UInt64, handle: UInt64) -> Optional[UInt64]:
        """Keeps `handle`, the open file of `ino`; the handle the caller
        closes, if any: the one it replaces, or the oldest of a full
        shard."""
        ref shard = self._shards[self._shard(ino)]
        var at = shard.find(ino)
        if at >= 0:
            var replaced = shard.handles[at]
            shard.handles[at] = handle
            return replaced
        shard.inos.append(ino)
        shard.handles.append(handle)
        if len(shard.inos) > self._per_shard:
            _ = shard.inos.pop(0)
            return shard.handles.pop(0)
        return None

    def remove(mut self, ino: UInt64) -> Optional[UInt64]:
        """Forgets the open file of `ino`; its handle, which the caller
        closes, if it was kept."""
        ref shard = self._shards[self._shard(ino)]
        var at = shard.find(ino)
        if at < 0:
            return None
        _ = shard.inos.pop(at)
        return shard.handles.pop(at)

    def len(self) -> Int:
        """How many open files are kept."""
        var count = 0
        for i in range(len(self._shards)):
            count += len(self._shards[i].inos)
        return count
