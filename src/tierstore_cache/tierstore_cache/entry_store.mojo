# =============================================================================
# entry_store.mojo: the entries of a cache directory, `<cache>/packs-v2/`.
#
# The store makes the entries' directory and opens each pack's entry at the
# paths its id names (pack_layout.mojo); an entry is a `PackEntry`, owned by
# whoever opened it. The lock of each data file is what keeps one entry per
# pack: a second open of a pack that is open, in this process or in another,
# is refused (`not opened: another process holds its entry`), as `flock`
# belongs to the open file.
#
# Every error raised here starts with `EntryError:`.
# =============================================================================

from std.os import makedirs

from .pack_entry import PackEntry
from .pack_id import PackId
from .pack_layout import EntryPaths, PACKS_DIR, entry_paths


struct EntryStore(Movable):
    """The entries of one cache directory."""

    # The entries' directory, `<cache>/packs-v2`.
    var dir: String

    def __init__(out self, cache_dir: String) raises:
        """The store of `cache_dir`, making `cache_dir/packs-v2` if it is
        missing; a directory that cannot be made is refused, naming it."""
        self.dir = String(cache_dir, "/", PACKS_DIR)
        try:
            makedirs(self.dir, exist_ok=True)
        except e:
            raise Error(String("EntryError: making ", self.dir, ": ", String(e)))

    def paths_of(self, pack: PackId) -> EntryPaths:
        """The files of `pack`'s entry in this store."""
        return entry_paths(self.dir, pack)

    def open(self, pack: PackId, size: UInt64) raises -> PackEntry:
        """Opens the entry of `pack`, a pack of `size` bytes (`PackEntry`)."""
        return PackEntry._open(pack, size, self.paths_of(pack))
