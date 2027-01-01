# =============================================================================
# pack_entry.mojo: one entry of the cache's `packs-v2/` directory: the cells
# of one pack, held in a sparse data file that this entry has locked.
#
# The port of the Rust release's `FileEntry` (crates/tierstore-entry/src/
# entry.rs) as it is before a journal (step T7):
#
#   - Open (`EntryStore.open`). The data file `<hash>.pack` is opened, made
#     if it is missing, and locked with `flock(LOCK_EX)`, which belongs to the
#     open file: another process, or a second open in this one, cannot take
#     the entry while it is open, and is told so (`not opened: another process
#     holds its entry`). Nothing on the disk is changed unless the lock is
#     won. Then nothing the file holds is trusted (no journal says what it
#     holds): it is emptied and set to the pack's size, sparse, and every cell
#     is `absent`.
#   - Cells. `claim`, `abandon`, `publish` and `mark_bad` move a cell from a
#     named state to the next (cells.mojo) and answer whether it moved. A
#     publish writes the bytes with `pwrite` while the cell is still claimed,
#     so no reader is served a cell that is being written; a wrong length or a
#     failed write returns the cell to `absent`.
#   - Reads. `read_cell_into` reads a `present` cell into the caller's buffer
#     (a buffer of a pool, never one made for the read). A data file that ends
#     before the cell's last byte is refused, naming how many of its bytes are
#     there: a short `.pack` (cut by another program, or by a disk that lost
#     the size) never gives fewer bytes, or zeros, as the cell's.
#   - Holds. A holder's holds are counted; an entry any holder holds is not
#     removed (`remove`).
#   - Use. `touch` records the greatest time of a use, `last_use` gives it
#     (0 until a touch), and `used_cells` counts the cells the evictor counts
#     as use: `present`, `claimed` and `recheck`.
#
# Each method takes the entry whole (`mut self` for a change), so one call
# runs at a time on an entry; the form that readers share comes with the step
# that first shares an entry between threads.
#
# Every error raised here starts with `EntryError: pack `<key>`: `.
# =============================================================================

from std.collections import Dict
from std.io import RawFileDescriptor
from std.os import makedirs, remove

from libc.fd_calls import FlockAnswer, FlockMode, flock_try
from libc.path_calls import lstat
from libc.posix_io import RawWriteFd

from .cells import CELL_BYTES, CELL_SHIFT, CellState, MAX_CELLS, cell_count
from .pack_id import HolderId, PackId
from .pack_layout import EntryPaths


def _named(pack: PackId) -> String:
    return String("EntryError: pack `", pack.key, "`: ")


def _held_by_other_process(pack: PackId) -> Error:
    """The refusal of an open whose data file another open file has locked."""
    return Error(
        String(
            _named(pack),
            "not opened: another process holds its entry (its data file is locked); ask again once it lets go",
        )
    )


def _open_lock(path: String) raises -> RawWriteFd:
    """A descriptor of the data file at `path` to lock, the file made empty
    if it is missing. It is never written: its open file holds the lock."""
    if lstat(path):
        return RawWriteFd.open_existing_append(path)
    return RawWriteFd.open_create_exclusive(path)


struct PackEntry(Movable):
    """One pack's cells in its locked, sparse data file."""

    # The pack, its size in bytes and its files: read them, never set them
    # (`remove` unlinks the files `paths` names).
    var pack: PackId
    var size: UInt64
    var paths: EntryPaths
    # Holds the lock of the data file for the entry's life.
    var _lock: RawWriteFd
    # The data file, for the writes of `publish`.
    var _data: RawWriteFd
    # One state byte per cell (`CellState.bits`).
    var _cells: List[UInt8]
    # The holds of each holder, by its id; a holder with none is not listed.
    var _holds: Dict[UInt64, Int]
    # The greatest `now_ms` of a `touch`; 0 until one.
    var _last_use: UInt64

    def __init__(
        out self,
        *,
        var _pack: PackId,
        _size: UInt64,
        var _paths: EntryPaths,
        var _lock: RawWriteFd,
        var _data: RawWriteFd,
    ):
        """Private (`EntryStore.open` is the way in): it takes descriptors
        whose lock it does not check."""
        self.pack = _pack^
        self.size = _size
        self.paths = _paths^
        self._lock = _lock^
        self._data = _data^
        self._cells = List[UInt8](length=Int(cell_count(_size)), fill=CellState.ABSENT.bits())
        self._holds = Dict[UInt64, Int]()
        self._last_use = 0

    @staticmethod
    def _open(pack: PackId, size: UInt64, paths: EntryPaths) raises -> PackEntry:
        """Opens the entry of `pack` (`size` bytes) at `paths` (the way is
        `EntryStore.open`): makes its directory, opens and locks its data
        file, then empties it and sets it to `size`, sparse. A pack of more
        than UInt32.MAX cells is refused before any file is made; a data file
        another open file has locked is refused with nothing changed."""
        if cell_count(size) > MAX_CELLS:
            raise Error(String(_named(pack), "a pack of ", size, " bytes is too large"))
        var step = String("make entry directory")
        try:
            makedirs(paths.dir, exist_ok=True)
            step = "open data file"
            var lock = _open_lock(paths.data())
            step = "flock"
            if flock_try(lock.raw(), FlockMode.EXCLUSIVE) == FlockAnswer.TAKEN:
                # Locked: the file is this entry's. Nothing on it is trusted,
                # so its blocks are released and it is the pack's size again.
                step = "size data file"
                var data = RawWriteFd.open_truncate(paths.data())
                data.ftruncate_size(Int(size))
                return PackEntry(_pack=pack.copy(), _size=size, _paths=paths.copy(), _lock=lock^, _data=data^)
        except e:
            raise Error(String(_named(pack), step, ": ", String(e)))
        raise _held_by_other_process(pack)

    def cells(self) -> UInt32:
        """The pack's cells."""
        return UInt32(len(self._cells))

    def cell_len(self, cell: UInt32) raises -> UInt64:
        """The bytes of `cell`: 1 MiB, or what is left for the last cell."""
        var start = self._offset(cell)
        return min(self.size - start, CELL_BYTES)

    def state(self, cell: UInt32) raises -> CellState:
        """The state of `cell`."""
        return CellState(bits=self._cells[self._index(cell)])

    def claim(mut self, cell: UInt32) raises -> Bool:
        """`absent -> claimed`: whether this call claimed `cell`."""
        return self._move(cell, CellState.ABSENT, CellState.CLAIMED)

    def abandon(mut self, cell: UInt32) raises -> Bool:
        """`claimed -> absent`: the fill of `cell` gave up."""
        return self._move(cell, CellState.CLAIMED, CellState.ABSENT)

    def mark_bad(mut self, cell: UInt32) raises -> Bool:
        """`claimed -> bad`: the bytes of `cell` failed their check."""
        return self._move(cell, CellState.CLAIMED, CellState.BAD)

    def publish(mut self, cell: UInt32, bytes: Span[UInt8, _]) raises:
        """`claimed -> present`: writes `bytes`, the whole cell, at its offset
        and makes it readable. A cell that is not claimed is refused with
        nothing written; bytes of another length than the cell's, or a write
        that fails, are refused and the cell is `absent` again."""
        if self.state(cell) != CellState.CLAIMED:
            raise Error(String(_named(self.pack), "cell ", cell, " is not claimed"))
        var want = self.cell_len(cell)
        # One way back to `absent` for both refusals: a wrong length, and a
        # failed write (whose error, komira's, names `pwrite(2)`).
        try:
            if UInt64(len(bytes)) != want:
                raise Error(String("cell ", cell, " needs ", want, " bytes, ", len(bytes), " given"))
            self._data.pwrite_at(Int(self._offset(cell)), bytes)
        except e:
            _ = self.abandon(cell)
            raise Error(String(_named(self.pack), String(e)))
        _ = self._move(cell, CellState.CLAIMED, CellState.PRESENT)

    def read_cell_into[o: Origin[mut=True]](self, cell: UInt32, dst: Span[UInt8, o]) raises -> Int:
        """Reads `cell`, which must be `present`, into the start of `dst`, and
        gives its length. A buffer shorter than the cell is refused with
        nothing read; a data file that ends before the cell does is refused,
        naming the bytes of the cell it holds."""
        var state = self.state(cell)
        if state != CellState.PRESENT:
            raise Error(String(_named(self.pack), "cell ", cell, " is ", state, ", not present"))
        var want = Int(self.cell_len(cell))
        if len(dst) < want:
            raise Error(
                String(_named(self.pack), "the buffer of ", len(dst), " bytes is shorter than cell ", cell, "'s ", want)
            )
        var got = 0
        try:
            with open(self.paths.data(), "r") as file:
                _ = file.seek(Int(self._offset(cell)), 0)
                var reader = RawFileDescriptor(file)
                while got < want:
                    var n = Int(reader.read_bytes(dst[got:want]))
                    if n == 0:
                        break
                    got += n
        except e:
            raise Error(String(_named(self.pack), "read data file: ", String(e)))
        if got < want:
            raise Error(
                String(
                    _named(self.pack),
                    "cell ",
                    cell,
                    ": the data file ends ",
                    got,
                    " bytes into the cell's ",
                    want,
                    "; the .pack is shorter than the pack",
                )
            )
        return want

    def hold(mut self, holder: HolderId):
        """One more hold of `holder` on the entry."""
        self._holds[holder.value] = self._holds.get(holder.value, 0) + 1

    def release(mut self, holder: HolderId) raises -> Bool:
        """One hold of `holder` fewer; whether it had one."""
        var count = self._holds.get(holder.value, 0)
        if count == 0:
            return False
        if count == 1:
            _ = self._holds.pop(holder.value)
        else:
            self._holds[holder.value] = count - 1
        return True

    def touch(mut self, now_ms: UInt64):
        """A use at `now_ms`: the last use is the greatest time given."""
        if now_ms > self._last_use:
            self._last_use = now_ms

    def last_use(self) -> UInt64:
        """The greatest time given to `touch`; 0 if none was."""
        return self._last_use

    def used_cells(self) -> UInt64:
        """The cells that count as use: `present`, `claimed` and `recheck`."""
        var n = UInt64(0)
        for i in range(len(self._cells)):
            var bits = self._cells[i]
            if (
                bits == CellState.PRESENT.bits()
                or bits == CellState.CLAIMED.bits()
                or bits == CellState.RECHECK.bits()
            ):
                n += 1
        return n

    def holders(self) -> Int:
        """The holders that hold the entry now."""
        return len(self._holds)

    def remove(mut self) raises -> Bool:
        """Unlinks the entry's files if no holder holds it, and answers
        whether it did; every cell is `absent` after. The lock of the data
        file lasts until the entry is dropped, and the next open of the pack
        makes new files."""
        if self.holders() > 0:
            return False
        var files = List[String]()
        files.append(self.paths.data())
        files.append(self.paths.journal())
        files.append(self.paths.snapshot())
        files.append(self.paths.snapshot_temp())
        try:
            for i in range(len(files)):
                if lstat(files[i]):
                    remove(files[i])
        except e:
            raise Error(String(_named(self.pack), "unlink entry file: ", String(e)))
        for i in range(len(self._cells)):
            self._cells[i] = CellState.ABSENT.bits()
        return True

    def _index(self, cell: UInt32) raises -> Int:
        if Int(cell) >= len(self._cells):
            raise Error(
                String(_named(self.pack), "cell ", cell, " outside a pack of ", len(self._cells), " cells")
            )
        return Int(cell)

    def _offset(self, cell: UInt32) raises -> UInt64:
        return UInt64(self._index(cell)) << UInt64(CELL_SHIFT)

    def _move(mut self, cell: UInt32, src: CellState, dst: CellState) raises -> Bool:
        var i = self._index(cell)
        if self._cells[i] != src.bits():
            return False
        self._cells[i] = dst.bits()
        return True
