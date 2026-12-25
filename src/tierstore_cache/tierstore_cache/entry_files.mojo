# =============================================================================
# entry_files.mojo: the file operations of one entry whose order the journal
# decides (the Rust release's `EntryFiles` and `FileKind`,
# crates/tierstore-journal/src/files.rs).
#
# An entry has four files (pack_layout.mojo): the sparse data file `.pack`,
# the append-only journal `.jnl`, the snapshot `.meta`, and `.meta.tmp`, the
# snapshot being written, renamed over the snapshot once synced. The journal
# (entry_journal.mojo) does every write of its files through `EntryFiles`, so
# the same journal runs on a file system in memory that can crash
# (fake_fs.mojo, `MemFs`) and on the directory of a cache.
# =============================================================================


struct EntryFile(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """One of an entry's files."""

    var _index: UInt8

    # The sparse data file `<hash>.pack`.
    comptime DATA = EntryFile(index=UInt8(0))
    # The append-only journal `<hash>.jnl`.
    comptime JOURNAL = EntryFile(index=UInt8(1))
    # The snapshot `<hash>.meta`.
    comptime SNAPSHOT = EntryFile(index=UInt8(2))
    # The snapshot being written, `<hash>.meta.tmp`.
    comptime SNAPSHOT_TEMP = EntryFile(index=UInt8(3))

    def __init__(out self, *, index: UInt8):
        self._index = index

    def index(self) -> Int:
        """0 to 3, in the order above."""
        return Int(self._index)

    def suffix(self) -> String:
        """The suffix of the file's name after the entry's hash."""
        if self == EntryFile.DATA:
            return ".pack"
        if self == EntryFile.JOURNAL:
            return ".jnl"
        if self == EntryFile.SNAPSHOT:
            return ".meta"
        return ".meta.tmp"

    def __eq__(self, other: EntryFile) -> Bool:
        return self._index == other._index

    def __ne__(self, other: EntryFile) -> Bool:
        return self._index != other._index

    def write_to[W: Writer](self, mut writer: W):
        """`data`, `journal`, `snapshot` or `snapshot temp`."""
        if self == EntryFile.DATA:
            writer.write("data")
        elif self == EntryFile.JOURNAL:
            writer.write("journal")
        elif self == EntryFile.SNAPSHOT:
            writer.write("snapshot")
        else:
            writer.write("snapshot temp")


trait EntryFiles(Movable, Deinitable):
    """The operations on an entry's files whose order the journal decides:
    what reaches the disk before what. Every one does blocking I/O on a real
    file system and raises when it fails, with no answer that could be
    mistaken for success."""

    def read(mut self, file: EntryFile) raises -> Optional[List[UInt8]]:
        """The whole content of `file`, or none when it does not exist. The
        journal reads the journal and the snapshot with it, never the data
        file."""
        ...

    def write_at(mut self, file: EntryFile, offset: UInt64, bytes: List[UInt8]) raises:
        """Writes `bytes` at `offset` of `file`, making the file if it does
        not exist (`pwrite`)."""
        ...

    def set_len(mut self, file: EntryFile, length: UInt64) raises:
        """Sets the length of `file`, making it if it does not exist
        (`ftruncate`)."""
        ...

    def sync_data(mut self, file: EntryFile) raises:
        """Makes the bytes and the length of `file` durable (`fdatasync`). A
        file that does not exist is an error."""
        ...

    def punch_data(mut self, offset: UInt64, length: UInt64) raises:
        """Releases `length` bytes of the data file from `offset`, keeping its
        size (`fallocate(PUNCH_HOLE | KEEP_SIZE)`): the range reads as
        zeros."""
        ...

    def replace_snapshot(mut self) raises:
        """Renames the snapshot temp over the snapshot, atomically
        (`rename`)."""
        ...

    def sync_dir(mut self) raises:
        """Makes the directory's entries durable: the files made and the
        rename (`fsync` of the directory)."""
        ...
