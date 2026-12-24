# =============================================================================
# fake_fs.mojo: `MemFs`, the files of one entry in memory, with the durable
# and the volatile state of each file and of the directory kept apart, so a
# test can kill the process at any operation and restart on what a process
# crash or a power loss leaves (the Rust release's `MemFs`,
# crates/tierstore-journal/src/fake/fs.rs). The crash tests of the journal
# run on it, and the evictor's will.
#
# Each file has the bytes a read sees (the page cache) and the bytes that
# survive a power loss (synced); a sync makes them equal. A name made or a
# rename done is volatile until the directory is synced. A test injects a
# failure of the nth next call of an operation (`fail`), or kills the process
# after a number of mutating calls (`die_after`: every later call fails, with
# no effect), and takes the file system a restart sees (`crash`): after a
# process crash every write is kept, synced or not; after a power loss what
# was synced is kept, and of the rest what `Keep` chooses (none, all, or a
# choice from a seed that drops, keeps or tears each write). It counts the
# calls of each operation that took effect (`count`). It reads no clock.
#
# Handles share one file system: `share` gives another handle, as the
# journal is given one and the test keeps one. Every error raised here
# starts with `MemFs:`.
# =============================================================================

from std.memory import ArcPointer

from .entry_files import EntryFile, EntryFiles

comptime _FILES = 4
comptime _OPS = 7
# The count slot of a call on no file (the directory's calls).
comptime _NO_FILE = 4


struct Op(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """An operation of `EntryFiles`, for counts, faults and the crash
    point."""

    var _id: UInt8

    comptime READ = Op(id=UInt8(0))
    comptime WRITE_AT = Op(id=UInt8(1))
    comptime SET_LEN = Op(id=UInt8(2))
    comptime SYNC_DATA = Op(id=UInt8(3))
    comptime PUNCH_DATA = Op(id=UInt8(4))
    comptime REPLACE_SNAPSHOT = Op(id=UInt8(5))
    comptime SYNC_DIR = Op(id=UInt8(6))

    def __init__(out self, *, id: UInt8):
        self._id = id

    def mutates(self) -> Bool:
        """Whether the operation changes the files (a read does not, and is
        no crash point)."""
        return self._id != 0

    def __eq__(self, other: Op) -> Bool:
        return self._id == other._id

    def __ne__(self, other: Op) -> Bool:
        return self._id != other._id

    def write_to[W: Writer](self, mut writer: W):
        """`read`, `write_at`, `set_len`, `sync_data`, `punch_data`,
        `replace_snapshot` or `sync_dir`."""
        if self._id == 0:
            writer.write("read")
        elif self._id == 1:
            writer.write("write_at")
        elif self._id == 2:
            writer.write("set_len")
        elif self._id == 3:
            writer.write("sync_data")
        elif self._id == 4:
            writer.write("punch_data")
        elif self._id == 5:
            writer.write("replace_snapshot")
        else:
            writer.write("sync_dir")


struct Keep(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Which writes not yet synced a power loss keeps."""

    var _how: UInt8
    var _seed: UInt64

    # None: only what was synced survives.
    comptime NOTHING = Keep(how=UInt8(0), seed=UInt64(0))
    # Every one, whole (a device that wrote everything it was given but
    # acknowledged no flush).
    comptime EVERYTHING = Keep(how=UInt8(1), seed=UInt64(0))

    def __init__(out self, *, how: UInt8, seed: UInt64):
        self._how = how
        self._seed = seed

    @staticmethod
    def seeded(seed: UInt64) -> Keep:
        """Each write by a deterministic choice from `seed` and its order:
        dropped, kept whole, or kept torn, as a prefix of its bytes."""
        return Keep(how=UInt8(2), seed=seed)

    def __eq__(self, other: Keep) -> Bool:
        return self._how == other._how and self._seed == other._seed

    def __ne__(self, other: Keep) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`nothing`, `everything` or `seed <n>`."""
        if self._how == 0:
            writer.write("nothing")
        elif self._how == 1:
            writer.write("everything")
        else:
            writer.write("seed ", self._seed)


struct Crash(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """How the process that used the files ended."""

    var _power: Bool
    var _keep: Keep

    # The process died; the kernel did not: every write is kept, synced or
    # not, and what was not synced is still not durable.
    comptime PROCESS = Crash(power=False, keep=Keep.NOTHING)

    def __init__(out self, *, power: Bool, keep: Keep):
        self._power = power
        self._keep = keep

    @staticmethod
    def power(keep: Keep) -> Crash:
        """The machine lost power (or the kernel crashed): what was synced
        survives, and of the rest what `keep` chooses."""
        return Crash(power=True, keep=keep)

    def is_process(self) -> Bool:
        """Whether only the process died."""
        return not self._power

    def __eq__(self, other: Crash) -> Bool:
        return self._power == other._power and self._keep == other._keep

    def __ne__(self, other: Crash) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`process` or `power loss (<keep>)`."""
        if self._power:
            writer.write("power loss (", self._keep, ")")
        else:
            writer.write("process")


# -----------------------------------------------------------------------------
# The state.
# -----------------------------------------------------------------------------

comptime _WRITE = UInt8(0)
comptime _SET_LEN = UInt8(1)
comptime _PUNCH = UInt8(2)

# What `_choice` answers: a change a power loss drops, keeps whole, or (a
# write) keeps torn, as a prefix of its bytes (`_torn_prefix`).
comptime _DROP = 0
comptime _WHOLE = 1
comptime _TORN = 2


@fieldwise_init
struct _Change(Copyable, Movable):
    """A change of a file not yet synced, with its order number."""

    var kind: UInt8
    var offset: UInt64
    var length: UInt64
    var bytes: List[UInt8]
    var order: UInt64


def _resize(mut file: List[UInt8], length: Int):
    file.resize(length, UInt8(0))


def _apply(change: _Change, mut file: List[UInt8], keep: Int):
    """Applies `change` to `file`; of a write, only the first `keep` bytes
    when `keep` is at least 0."""
    if change.kind == _WRITE:
        var take = len(change.bytes)
        if keep >= 0 and keep < take:
            take = keep
        var start = Int(change.offset)
        if len(file) < start + take:
            _resize(file, start + take)
        for i in range(take):
            file[start + i] = change.bytes[i]
    elif change.kind == _SET_LEN:
        _resize(file, Int(change.length))
    else:
        # A punch past the end changes nothing, and one whose end passes the
        # file's stops at it (the sum is not taken, so it cannot wrap).
        var size = UInt64(len(file))
        var start = min(change.offset, size)
        var end = size
        if change.length < size - start:
            end = start + change.length
        for i in range(Int(start), Int(end)):
            file[i] = 0


def _range_of(b: List[UInt8], offset: UInt64, length: UInt64) -> List[UInt8]:
    """`length` bytes of `b` from `offset`, zeros past its end."""
    var out = List[UInt8](length=Int(length), fill=UInt8(0))
    if offset >= UInt64(len(b)):
        return out^
    var start = Int(offset)
    for i in range(min(Int(length), len(b) - start)):
        out[i] = b[start + i]
    return out^


@fieldwise_init
struct _Inode(Copyable, Movable):
    var durable: List[UInt8]
    var current: List[UInt8]
    # Changes since the last sync.
    var pending: List[_Change]


@fieldwise_init
struct _DirChange(Copyable, Movable):
    """A name made (`rename` False: `name` -> `inode`) or the snapshot temp
    renamed over the snapshot (`rename` True), with its order number."""

    var rename: Bool
    var name: Int
    var inode: Int
    var order: UInt64


@fieldwise_init
struct _Fault(Copyable, Movable):
    var op: Op
    # The file it matches, or -1 for any.
    var file: Int
    # Matching calls to let through before the one that fails.
    var skip: UInt64
    var kind: String


struct _FsState(Copyable, Movable):
    var inodes: List[_Inode]
    # The inode of each file a read sees, or -1.
    var names: List[Int]
    # The inode of each file a power loss keeps, or -1.
    var durable_names: List[Int]
    var dir_pending: List[_DirChange]
    var next_change: UInt64
    var counts: List[UInt64]
    var faults: List[_Fault]
    # The mutating calls that may still take effect, or -1 for no limit.
    var die_after: Int
    var mutations: UInt64
    var dead: Bool

    def __init__(out self):
        self.inodes = List[_Inode]()
        self.names = List[Int](length=_FILES, fill=-1)
        self.durable_names = List[Int](length=_FILES, fill=-1)
        self.dir_pending = List[_DirChange]()
        self.next_change = 0
        self.counts = List[UInt64](length=_OPS * (_FILES + 1), fill=UInt64(0))
        self.faults = List[_Fault]()
        self.die_after = -1
        self.mutations = 0
        self.dead = False

    def admit(mut self, op: Op, file: Int) raises:
        """Admits one call on `file` (-1 for the directory): fails it when the
        process is dead, when its crash point is reached, or when a fault
        matches; else counts it."""
        if self.dead:
            raise Error("MemFs: the process is dead")
        if op.mutates() and self.die_after == 0:
            self.dead = True
            raise Error("MemFs: the process died here")
        var failed = -1
        for i in range(len(self.faults)):
            if self.faults[i].op == op and (self.faults[i].file < 0 or self.faults[i].file == file):
                if self.faults[i].skip == 0:
                    failed = i
                    break
                self.faults[i].skip -= 1
        if failed >= 0:
            var kind = self.faults[failed].kind.copy()
            _ = self.faults.pop(failed)
            raise Error(String("MemFs: injected ", op, " failure: ", kind))
        if op.mutates():
            self.mutations += 1
            if self.die_after > 0:
                self.die_after -= 1
        var slot = file
        if slot < 0:
            slot = _NO_FILE
        self.counts[Int(op._id) * (_FILES + 1) + slot] += 1

    def take_change(mut self) -> UInt64:
        var n = self.next_change
        self.next_change += 1
        return n

    def inode_or_create(mut self, file: Int) -> Int:
        """The inode of `file`, made with a pending name if it does not
        exist."""
        if self.names[file] >= 0:
            return self.names[file]
        var i = len(self.inodes)
        self.inodes.append(_Inode(List[UInt8](), List[UInt8](), List[_Change]()))
        self.names[file] = i
        var n = self.take_change()
        self.dir_pending.append(_DirChange(False, file, i, n))
        return i

    def change(mut self, file: Int, var change: _Change):
        change.order = self.take_change()
        var i = self.inode_or_create(file)
        _apply(change, self.inodes[i].current, -1)
        self.inodes[i].pending.append(change^)

    def after_process_crash(self) -> _FsState:
        """The state a restart sees after a process crash: every write kept;
        what was not synced is still not durable."""
        var next = _FsState()
        next.inodes = self.inodes.copy()
        next.names = self.names.copy()
        next.durable_names = self.durable_names.copy()
        next.dir_pending = self.dir_pending.copy()
        next.next_change = self.next_change
        return next^

    def after_power_loss(self, keep: Keep) -> _FsState:
        """The state a restart sees after a power loss that keeps what `keep`
        chooses."""
        var next = _FsState()
        for i in range(len(self.inodes)):
            var kept = self.inodes[i].durable.copy()
            for c in range(len(self.inodes[i].pending)):
                var change = self.inodes[i].pending[c].copy()
                var choice = _choice(keep, change.order)
                if choice == _DROP:
                    continue
                var prefix = -1
                if choice == _TORN and change.kind == _WRITE:
                    prefix = _torn_prefix(keep, change.order, len(change.bytes))
                _apply(change, kept, prefix)
            var durable = kept.copy()
            next.inodes.append(_Inode(durable^, kept^, List[_Change]()))
        var names = self.durable_names.copy()
        for d in range(len(self.dir_pending)):
            var change = self.dir_pending[d].copy()
            if _choice(keep, change.order) == _DROP:
                continue
            if change.rename:
                names[EntryFile.SNAPSHOT_TEMP.index()] = -1
                names[EntryFile.SNAPSHOT.index()] = change.inode
            else:
                names[change.name] = change.inode
        next.durable_names = names.copy()
        next.names = names^
        next.next_change = self.next_change
        return next^


def _choice(keep: Keep, n: UInt64) -> Int:
    """What a power loss that keeps what `keep` chooses does to the change of
    order number `n`."""
    if keep._how == 0:
        return _DROP
    if keep._how == 1:
        return _WHOLE
    return Int(_splitmix(keep._seed ^ (n * UInt64(0x9E3779B9))) % 3)


def _torn_prefix(keep: Keep, n: UInt64, length: Int) -> Int:
    """The bytes a torn write of `length` bytes keeps: fewer than all, chosen
    from the seed too."""
    var pick = _splitmix(keep._seed + n + UInt64(_TORN))
    return Int(pick % UInt64(max(length, 1)))


def _splitmix(x: UInt64) -> UInt64:
    """splitmix64: a deterministic stream of choices from a seed."""
    var z = x + UInt64(0x9E3779B97F4A7C15)
    z = (z ^ (z >> 30)) * UInt64(0xBF58476D1CE4E5B9)
    z = (z ^ (z >> 27)) * UInt64(0x94D049BB133111EB)
    return z ^ (z >> 31)


# -----------------------------------------------------------------------------
# The file system.
# -----------------------------------------------------------------------------


def _file_of(file: Optional[EntryFile]) -> Int:
    if file:
        return file.value().index()
    return -1


def _not_found(file: EntryFile) -> Error:
    return Error(String("MemFs: ", file, ": not found"))


struct MemFs(EntryFiles, Movable):
    """The files of one entry in memory, which can crash. Handles made by
    `share` use one file system."""

    var _state: ArcPointer[_FsState]

    def __init__(out self):
        """An empty file system."""
        self._state = ArcPointer[_FsState](_FsState())

    def share(self) -> MemFs:
        """Another handle on this file system."""
        var other = MemFs()
        other._state = self._state.copy()
        return other^

    def fail(mut self, op: Op, file: Optional[EntryFile], nth: UInt64, kind: String):
        """The `nth` next call (0 is the next one) of `op` on `file` (on any
        file when none) fails with `kind` in its text and has no effect."""
        self._state[].faults.append(_Fault(op, _file_of(file), nth, kind.copy()))

    def die_after(mut self, n: UInt64):
        """After `n` more mutating calls take effect, the process is dead:
        every later call fails and has no effect."""
        self._state[].die_after = Int(n)

    def dead(self) -> Bool:
        """Whether the process is dead."""
        return self._state[].dead

    def mutations(self) -> UInt64:
        """The mutating calls that took effect."""
        return self._state[].mutations

    def count(self, op: Op, file: Optional[EntryFile]) -> UInt64:
        """The calls of `op` on `file` that took effect (none for the
        directory's calls: `sync_dir` and `replace_snapshot`)."""
        var slot = _file_of(file)
        if slot < 0:
            slot = _NO_FILE
        return self._state[].counts[Int(op._id) * (_FILES + 1) + slot]

    def crash(self, how: Crash) -> MemFs:
        """The file system a restart sees after `how`: a new one, whose
        counts, faults and crash point are cleared, with the process alive."""
        var restarted = MemFs()
        if how.is_process():
            restarted._state = ArcPointer[_FsState](self._state[].after_process_crash())
        else:
            restarted._state = ArcPointer[_FsState](self._state[].after_power_loss(how._keep))
        return restarted^

    def current(self, file: EntryFile) -> Optional[List[UInt8]]:
        """The bytes a read of `file` sees, or none when it does not exist."""
        var i = self._state[].names[file.index()]
        if i < 0:
            return None
        return self._state[].inodes[i].current.copy()

    def durable(self, file: EntryFile) -> Optional[List[UInt8]]:
        """The bytes of `file` that a power loss now would keep with
        `Keep.NOTHING`, or none when its name would not survive."""
        var i = self._state[].durable_names[file.index()]
        if i < 0:
            return None
        return self._state[].inodes[i].durable.copy()

    def is_durable(self, file: EntryFile, offset: UInt64, length: UInt64) -> Bool:
        """Whether `length` bytes of `file` from `offset` are durable as a read
        sees them: the synced bytes equal the current ones (bytes past a
        file's end read as zeros) and the name is durable."""
        var i = self._state[].names[file.index()]
        var d = self._state[].durable_names[file.index()]
        if i < 0 or d < 0 or i != d:
            return False
        var now = _range_of(self._state[].inodes[i].current, offset, length)
        var kept = _range_of(self._state[].inodes[i].durable, offset, length)
        for k in range(len(now)):
            if now[k] != kept[k]:
                return False
        return True

    def read_range(mut self, file: EntryFile, offset: UInt64, length: UInt64) raises -> List[UInt8]:
        """`length` bytes of `file` from `offset` as a read sees them (zeros
        past the end): a counted `Op.READ` that faults and the crash point
        apply to. The entry's `pread`."""
        self._state[].admit(Op.READ, file.index())
        var i = self._state[].names[file.index()]
        if i < 0:
            raise _not_found(file)
        return _range_of(self._state[].inodes[i].current, offset, length)

    def corrupt(mut self, file: EntryFile, offset: UInt64, mask: UInt8):
        """XORs `mask` into the byte at `offset` of `file`, durable and current
        alike: bit rot, or a device that acknowledged a flush it did not do. A
        missing file or an offset past the end changes nothing."""
        var i = self._state[].names[file.index()]
        if i < 0:
            return
        if offset < UInt64(len(self._state[].inodes[i].durable)):
            self._state[].inodes[i].durable[Int(offset)] ^= mask
        if offset < UInt64(len(self._state[].inodes[i].current)):
            self._state[].inodes[i].current[Int(offset)] ^= mask

    def names(self) -> List[EntryFile]:
        """The files a read sees, in the order of `EntryFile.index`."""
        var out = List[EntryFile]()
        for f in range(_FILES):
            if self._state[].names[f] >= 0:
                out.append(EntryFile(index=UInt8(f)))
        return out^

    # -- EntryFiles ----------------------------------------------------------

    def read(mut self, file: EntryFile) raises -> Optional[List[UInt8]]:
        self._state[].admit(Op.READ, file.index())
        return self.current(file)

    def write_at(mut self, file: EntryFile, offset: UInt64, bytes: List[UInt8]) raises:
        self._state[].admit(Op.WRITE_AT, file.index())
        self._state[].change(file.index(), _Change(_WRITE, offset, UInt64(len(bytes)), bytes.copy(), 0))

    def set_len(mut self, file: EntryFile, length: UInt64) raises:
        self._state[].admit(Op.SET_LEN, file.index())
        self._state[].change(file.index(), _Change(_SET_LEN, 0, length, List[UInt8](), 0))

    def sync_data(mut self, file: EntryFile) raises:
        var i = self._state[].names[file.index()]
        if i < 0:
            raise _not_found(file)
        self._state[].admit(Op.SYNC_DATA, file.index())
        self._state[].inodes[i].durable = self._state[].inodes[i].current.copy()
        self._state[].inodes[i].pending.clear()

    def punch_data(mut self, offset: UInt64, length: UInt64) raises:
        if self._state[].names[EntryFile.DATA.index()] < 0:
            raise _not_found(EntryFile.DATA)
        self._state[].admit(Op.PUNCH_DATA, EntryFile.DATA.index())
        self._state[].change(EntryFile.DATA.index(), _Change(_PUNCH, offset, length, List[UInt8](), 0))

    def replace_snapshot(mut self) raises:
        var i = self._state[].names[EntryFile.SNAPSHOT_TEMP.index()]
        if i < 0:
            raise _not_found(EntryFile.SNAPSHOT_TEMP)
        self._state[].admit(Op.REPLACE_SNAPSHOT, -1)
        self._state[].names[EntryFile.SNAPSHOT_TEMP.index()] = -1
        self._state[].names[EntryFile.SNAPSHOT.index()] = i
        var n = self._state[].take_change()
        self._state[].dir_pending.append(_DirChange(True, EntryFile.SNAPSHOT.index(), i, n))

    def sync_dir(mut self) raises:
        self._state[].admit(Op.SYNC_DIR, -1)
        self._state[].durable_names = self._state[].names.copy()
        self._state[].dir_pending.clear()
