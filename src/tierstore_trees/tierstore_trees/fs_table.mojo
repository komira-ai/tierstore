# =============================================================================
# fs_table.mojo: the table of tree numbers (the Rust release's
# crates/tierstore/src/server/treefs/table.rs; docs/stored-formats.md, the
# `trees` file of `fs.runtime_dir`).
#
# The file `<runtime dir>/trees` is a header and fixed-size records, record `n`
# (from 1) being the 32 bytes of the digest of the tree numbered `n`:
#
#   bytes 0..8    "tsfstree"
#   bytes 8..12   the layout of the inode numbers, u32 little-endian: 1 is
#                 `tree_number << 24 | index` (fs_ino.mojo)
#   bytes 12..16  the epoch of the mount, u32 little-endian: 0 for a FUSE
#                 mount, whose table every start makes afresh
#   then 32 bytes per tree, at 16 + 32 (n - 1)
#
# A number is written before the first answer that names an inode of the tree,
# and is read back by number from the file, so a process that takes the mount
# over reads neither the whole file nor needs the trees it names. A number is
# never taken back: the kernel may hold an inode number as long as the mount
# lives, so the numbers given are bounded only by `MOST_TREES`.
#
# What this step ports: `create`, the start of a FUSE mount (epoch 0, the file
# made afresh), and the numbers. The reopening of a table by a process that
# takes a connection over (`open`), and the epochs of an NFS mount, are the
# steps of the hand-over and of the NFS front.
# =============================================================================

from std.collections import Dict
from std.io import RawFileDescriptor

from libc.posix_io import RawWriteFd
from tstr_codec import TreeDigest

from .fs_ino import MOST_TREES

comptime MAGIC: StaticString = "tsfstree"
"""The first bytes of the file."""
comptime LAYOUT: UInt32 = 1
"""The layout of the inode numbers the file's numbers are of."""
comptime HEADER: Int = 16
"""The bytes of the header."""
comptime RECORD: Int = 32
"""The bytes of a record: a digest."""
comptime FILE: StaticString = "trees"
"""The name of the file in the runtime directory."""


@fieldwise_init
struct TableErrorKind(Equatable, ImplicitlyCopyable, Movable, Writable):
    """Which failure a `TableError` is."""

    var _value: Int

    comptime IO = TableErrorKind(0)
    """The file could not be made, written or read."""
    comptime FULL = TableErrorKind(1)
    """Every tree number is taken."""

    def __eq__(self, other: TableErrorKind) -> Bool:
        return self._value == other._value

    def __ne__(self, other: TableErrorKind) -> Bool:
        return self._value != other._value

    def write_to[W: Writer](self, mut writer: W):
        if self._value == 0:
            writer.write("io")
        else:
            writer.write("full")


struct TableError(Copyable, Movable, Writable):
    """Why the table cannot be used: its kind, and the Rust release's words
    (`the table of tree numbers: <what the system said>`, `the table of tree
    numbers is full`), which it writes."""

    var kind: TableErrorKind
    var message: String

    def __init__(out self, kind: TableErrorKind, var message: String):
        self.kind = kind
        self.message = message^

    @staticmethod
    def io(why: String) -> TableError:
        return TableError(TableErrorKind.IO, String("the table of tree numbers: ", why))

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.message)


def _le32(value: UInt32) -> List[UInt8]:
    var out = List[UInt8](capacity=4)
    for i in range(4):
        out.append(UInt8((value >> UInt32(8 * i)) & 0xFF))
    return out^


struct TreeTable(Movable):
    """The table and what it holds, by digest."""

    var _path: String
    var _file: RawWriteFd
    # The number of each digest the table has, by its hex.
    var _numbers: Dict[String, UInt64]
    # The last number given.
    var _last: UInt64
    # The largest number the table gives (`MOST_TREES`; a test lowers it).
    var _most: UInt64

    def __init__(out self, var path: String, var file: RawWriteFd, most: UInt64):
        self._path = path^
        self._file = file^
        self._numbers = Dict[String, UInt64]()
        self._last = 0
        self._most = most

    @staticmethod
    def create(dir: String, most: UInt64 = MOST_TREES) raises TableError -> TreeTable:
        """Makes the table `<dir>/trees` afresh, of epoch 0, with its header
        and no records: the start of a FUSE mount. `most` is the largest
        number it gives (`MOST_TREES` but in a test)."""
        var path = String(dir, "/", FILE)
        try:
            var file = RawWriteFd.open_truncate(path)
            var header = List[UInt8](capacity=HEADER)
            header.extend(MAGIC.as_bytes())
            header.extend(_le32(LAYOUT))
            header.extend(_le32(0))
            file.pwrite_at(0, Span(header))
            return TreeTable(path^, file^, most)
        except e:
            raise TableError.io(String(e))

    def path(self) -> String:
        """The table's file."""
        return self._path.copy()

    def number_of(mut self, digest: TreeDigest) raises TableError -> UInt64:
        """The number of the tree `digest`, given it if it has none: its
        record is written first, and a record that is not written gives no
        number. Raises `FULL` once every number is taken."""
        var hex = digest.hex()
        var known = self._numbers.get(hex)
        if known:
            return known.value()
        var number = self._last + 1
        if number > self._most:
            raise TableError(TableErrorKind.FULL, "the table of tree numbers is full")
        var bytes = digest.to_bytes()
        try:
            self._file.pwrite_at(HEADER + Int(number - 1) * RECORD, Span(bytes))
        except e:
            raise TableError.io(String(e))
        self._numbers[hex^] = number
        self._last = number
        return number

    def find(self, digest: TreeDigest) -> Optional[UInt64]:
        """The number of the tree `digest`, if it has one."""
        return self._numbers.get(digest.hex())

    def given(self) -> UInt64:
        """How many numbers the table has given: the last one."""
        return self._last

    def digest_of(self, number: UInt64) raises TableError -> Optional[TreeDigest]:
        """The digest of the tree numbered `number`, read from its record in
        the file: none for a number never given. Raises `IO` for a record that
        cannot be read whole."""
        if number == 0 or number > self._last:
            return None
        var record = List[UInt8](length=RECORD, fill=UInt8(0))
        var got = 0
        try:
            with open(self._path, "r") as file:
                _ = file.seek(HEADER + Int(number - 1) * RECORD, 0)
                var reader = RawFileDescriptor(file)
                while got < RECORD:
                    var n = Int(reader.read_bytes(Span(record)[got:RECORD]))
                    if n == 0:
                        break
                    got += n
        except e:
            raise TableError.io(String(e))
        if got < RECORD:
            raise TableError.io(String("record ", number, " ends after ", got, " of its ", RECORD, " bytes"))
        return TreeDigest.from_bytes(Span(record))
