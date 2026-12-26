# =============================================================================
# open_entries.mojo: the open entries of one cache directory, shared between
# the set and the holders that read them.
#
# `OpenEntries` keeps each `PackEntry` behind an `ArcPointer`, so a reader and
# the evictor use the same entry: a hold the reader takes is seen by the
# evictor's `remove`. It is the Mojo form of the Rust release's `EntryStore`
# trait (crates/tierstore-fetch-api/src/entry.rs) as the evictor reads it:
# `infos` is `entries()` (what the evictor reads of each entry), `get` is
# `get`, and `remove` is `remove`.
#
#   - One entry per pack: a second `add` of a pack is refused.
#   - `infos` lists the entries in the order of their `entry_file_hash`, which
#     does not change with the order of the adds.
#   - `remove` unlinks an entry's files and drops it from the set, unless a
#     holder holds it (then it answers False and nothing changes); an unlink
#     error is raised and the entry stays.
#
# Every error raised here starts with `EntryError:`.
# =============================================================================

from std.collections import Dict
from std.memory import ArcPointer

from .pack_entry import PackEntry
from .pack_id import PackId
from .pack_layout import entry_file_hash


@fieldwise_init
struct EntryInfo(Copyable, Movable):
    """What the evictor reads of an open entry."""

    var pack: PackId
    var holders: Int
    var last_use: UInt64
    var used_cells: UInt64


struct OpenEntries(Movable, Sized):
    """The open entries of one cache directory, each shared (ArcPointer)
    between the set and the holders that read it."""

    # The entries, by `entry_file_hash` of their pack.
    var _by_hash: Dict[String, ArcPointer[PackEntry]]
    # The keys of `_by_hash`, sorted.
    var _order: List[String]

    def __init__(out self):
        self._by_hash = Dict[String, ArcPointer[PackEntry]]()
        self._order = List[String]()

    def __len__(self) -> Int:
        """The entries in the set."""
        return len(self._order)

    def add(mut self, var entry: PackEntry) raises -> ArcPointer[PackEntry]:
        """Puts `entry` in the set and gives the shared handle. A second
        entry of the same pack is refused."""
        var hash = entry_file_hash(entry.pack)
        if hash in self._by_hash:
            raise Error(String("EntryError: pack `", entry.pack.key, "`: already open in this set"))
        var shared = ArcPointer[PackEntry](entry^)
        self._by_hash[hash.copy()] = shared.copy()
        var at = len(self._order)
        for i in range(len(self._order)):
            if hash < self._order[i]:
                at = i
                break
        self._order.insert(at, hash^)
        return shared^

    def get(self, pack: PackId) -> Optional[ArcPointer[PackEntry]]:
        """The entry of `pack`, if the set has it."""
        return self._by_hash.get(entry_file_hash(pack))

    def infos(self) -> List[EntryInfo]:
        """What the evictor reads of each entry, in order of `entry_file_hash`."""
        var out = List[EntryInfo]()
        for i in range(len(self._order)):
            var found = self._by_hash.get(self._order[i])
            if not found:
                continue
            var entry = found.take()
            out.append(
                EntryInfo(
                    pack=entry[].pack.copy(),
                    holders=entry[].holders(),
                    last_use=entry[].last_use(),
                    used_cells=entry[].used_cells(),
                )
            )
        return out^

    def remove(mut self, pack: PackId) raises -> Bool:
        """Unlinks the files of `pack`'s entry and drops it. False, with
        nothing changed, when the set does not hold the pack or a holder holds
        it; an unlink error is raised and the entry stays."""
        var hash = entry_file_hash(pack)
        if hash not in self._by_hash:
            return False
        var entry = self._by_hash[hash].copy()
        if not entry[].remove():
            return False
        _ = self._by_hash.pop(hash)
        for i in range(len(self._order)):
            if self._order[i] == hash:
                _ = self._order.pop(i)
                break
        return True
