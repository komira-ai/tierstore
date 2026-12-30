# =============================================================================
# lane_fake_fs.mojo: `MemLaneFs`, the lane files of one outbox directory in
# memory, with the durable and the volatile state of each file and of the
# directory kept apart, so a test can kill the process at any call and restart
# on what a process crash or a power loss leaves (the Rust release's
# `tierstore_journal::fake::MemFs<LaneName>`,
# crates/tierstore-journal/src/fake/fs.rs, with the `LaneFiles` calls of
# crates/tierstore/src/server/outbox/testing.rs). It is `MemFs` of
# fake_fs.mojo with files named by `LaneName`, which that one, fixed to an
# entry's four files, cannot be.
#
# Each file has the bytes a read sees (the page cache) and the bytes that
# survive a power loss (synced); a sync makes them equal. A name made is
# volatile until the directory is synced. A test injects a failure of the nth
# next call of an operation (`fail`), or kills the process after a number of
# mutating calls (`die_after`: every later call fails, with no effect), and
# takes the file system a restart sees (`crash`): after a process crash every
# write is kept, synced or not; after a power loss what was synced is kept,
# and of the rest what `LaneKeep` chooses (none, all, or a choice from a seed
# that drops, keeps or tears each write). It counts the calls of each
# operation that took effect (`count`). It reads no clock.
#
# The floor file is the file `LaneName(0)`: lane files are numbered from 1, so
# no lane file takes it, and `list` leaves it out. It is written in place and
# synced, not renamed: a test crashes the floor only where it says so.
#
# Handles share one file system: `share` gives another handle, as the lanes
# are given one and the test keeps one. A call that fails raises a
# `LaneIoError`; an injected one writes `injected <Op> failure`, with the Rust
# release's name for the operation (`Read`, `WriteAt`, `SetLen`, `SyncData`,
# `SyncDir`).
# =============================================================================

from std.memory import ArcPointer

from .lane_files import LaneFiles, LaneIoError, LaneIoKind, LaneName

# The floor file's name in a `MemLaneFs`.
comptime _FLOOR_NAME = LaneName(0)


struct LaneFsOp(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """An operation of `LaneFiles` (or of the same call on a file of any
    name), for counts, faults and the crash point."""

    var _id: UInt8

    comptime READ = LaneFsOp(id=UInt8(0))
    """`read_at` (and `MemLaneFs.read_range`)."""
    comptime WRITE_AT = LaneFsOp(id=UInt8(1))
    """`write_at` (and `MemLaneFs.write_file`)."""
    comptime SET_LEN = LaneFsOp(id=UInt8(2))
    """The `ftruncate` of a file made or removed (`MemLaneFs.resize_file`)."""
    comptime SYNC_DATA = LaneFsOp(id=UInt8(3))
    """`sync_data` (and `MemLaneFs.sync_file`)."""
    comptime SYNC_DIR = LaneFsOp(id=UInt8(4))
    """`sync_dir` (and `MemLaneFs.sync_names`)."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def mutates(self) -> Bool:
        """Whether the operation changes the files (a read does not, and is no
        crash point)."""
        return self._id != 0

    def __eq__(self, other: LaneFsOp) -> Bool:
        return self._id == other._id

    def __ne__(self, other: LaneFsOp) -> Bool:
        return self._id != other._id

    def write_to[W: Writer](self, mut writer: W):
        """`Read`, `WriteAt`, `SetLen`, `SyncData` or `SyncDir`."""
        if self._id == 0:
            writer.write("Read")
        elif self._id == 1:
            writer.write("WriteAt")
        elif self._id == 2:
            writer.write("SetLen")
        elif self._id == 3:
            writer.write("SyncData")
        else:
            writer.write("SyncDir")


struct LaneKeep(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Which writes not yet synced a power loss keeps."""

    var _how: UInt8
    var _seed: UInt64

    comptime NOTHING = LaneKeep(how=UInt8(0), seed=UInt64(0))
    """None: only what was synced survives."""
    comptime EVERYTHING = LaneKeep(how=UInt8(1), seed=UInt64(0))
    """Every one, whole (a device that wrote everything it was given but
    acknowledged no flush)."""

    def __init__(out self, *, how: UInt8, seed: UInt64):
        self._how = how
        self._seed = seed

    @staticmethod
    def seeded(seed: UInt64) -> LaneKeep:
        """Each write by a deterministic choice from `seed` and its order:
        dropped, kept whole, or kept torn, as a prefix of its bytes."""
        return LaneKeep(how=UInt8(2), seed=seed)

    def __eq__(self, other: LaneKeep) -> Bool:
        return self._how == other._how and self._seed == other._seed

    def __ne__(self, other: LaneKeep) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`nothing`, `everything` or `seed <n>`."""
        if self._how == 0:
            writer.write("nothing")
        elif self._how == 1:
            writer.write("everything")
        else:
            writer.write("seed ", self._seed)


struct LaneCrash(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """How the process that used the files ended."""

    var _power: Bool
    var _keep: LaneKeep

    comptime PROCESS = LaneCrash(power=False, keep=LaneKeep.NOTHING)
    """The process died; the kernel did not: every write is kept, synced or
    not, and what was not synced is still not durable (a later power loss may
    lose it)."""

    def __init__(out self, *, power: Bool, keep: LaneKeep):
        self._power = power
        self._keep = keep

    @staticmethod
    def power(keep: LaneKeep) -> LaneCrash:
        """The machine lost power (or the kernel crashed): what was synced
        survives, and of the rest what `keep` chooses."""
        return LaneCrash(power=True, keep=keep)

    def is_process(self) -> Bool:
        """Whether only the process died."""
        return not self._power

    def __eq__(self, other: LaneCrash) -> Bool:
        return self._power == other._power and self._keep == other._keep

    def __ne__(self, other: LaneCrash) -> Bool:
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


def _apply(change: _Change, mut file: List[UInt8], keep: Int):
    """Applies `change` to `file`; of a write, only the first `keep` bytes when
    `keep` is at least 0."""
    if change.kind == _WRITE:
        var take = len(change.bytes)
        if keep >= 0 and keep < take:
            take = keep
        var start = Int(change.offset)
        if len(file) < start + take:
            file.resize(start + take, UInt8(0))
        for i in range(take):
            file[start + i] = change.bytes[i]
    else:
        file.resize(Int(change.length), UInt8(0))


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
struct _Link(Copyable, Movable):
    """A name made for an inode, with its order number."""

    var name: UInt64
    var inode: Int
    var order: UInt64


@fieldwise_init
struct _Fault(Copyable, Movable):
    var op: LaneFsOp
    var any_file: Bool
    var file: UInt64
    # Matching calls to let through before the one that fails.
    var skip: UInt64
    var kind: LaneIoKind


@fieldwise_init
struct _Count(Copyable, Movable):
    """The calls of an operation on a file (or on none) that took effect."""

    var op: LaneFsOp
    var on_file: Bool
    var file: UInt64
    var calls: UInt64


struct _Names(Copyable, Movable):
    """File names with the inode of each, in order of name."""

    var files: List[UInt64]
    var inodes: List[Int]

    def __init__(out self):
        self.files = List[UInt64]()
        self.inodes = List[Int]()

    def find(self, file: UInt64) -> Int:
        """The place of `file`, or -1."""
        for i in range(len(self.files)):
            if self.files[i] == file:
                return i
        return -1

    def get(self, file: UInt64) -> Int:
        """The inode of `file`, or -1."""
        var at = self.find(file)
        if at < 0:
            return -1
        return self.inodes[at]

    def set(mut self, file: UInt64, inode: Int):
        """Names `file` for `inode`, keeping the order of names. `file` is not
        named yet: a lane file is never linked to another inode."""
        var place = len(self.files)
        for i in range(len(self.files)):
            if self.files[i] > file:
                place = i
                break
        self.files.insert(place, file)
        self.inodes.insert(place, inode)


struct _FsState(Copyable, Movable):
    var inodes: List[_Inode]
    var names: _Names
    var durable_names: _Names
    var dir_pending: List[_Link]
    # The order number of the next change.
    var next_change: UInt64
    var counts: List[_Count]
    var faults: List[_Fault]
    # The mutating calls that may still take effect, or -1 for no limit.
    var die_after: Int
    var mutations: UInt64
    var dead: Bool

    def __init__(out self):
        self.inodes = List[_Inode]()
        self.names = _Names()
        self.durable_names = _Names()
        self.dir_pending = List[_Link]()
        self.next_change = 0
        self.counts = List[_Count]()
        self.faults = List[_Fault]()
        self.die_after = -1
        self.mutations = 0
        self.dead = False

    def admit(mut self, op: LaneFsOp, on_file: Bool, file: UInt64) raises LaneIoError:
        """Admits one call (on `file` when `on_file`, else on the directory):
        fails it when the process is dead, when its crash point is reached, or
        when a fault matches; else counts it."""
        if self.dead:
            raise LaneIoError(LaneIoKind.OTHER, "the process is dead")
        if op.mutates() and self.die_after == 0:
            self.dead = True
            raise LaneIoError(LaneIoKind.OTHER, "the process died here")
        var failed = -1
        for i in range(len(self.faults)):
            var matches = self.faults[i].op == op and (
                self.faults[i].any_file or (on_file and self.faults[i].file == file)
            )
            if matches:
                if self.faults[i].skip == 0:
                    failed = i
                    break
                self.faults[i].skip -= 1
        if failed >= 0:
            var kind = self.faults[failed].kind
            _ = self.faults.pop(failed)
            raise LaneIoError(kind, String("injected ", op, " failure"))
        if op.mutates():
            self.mutations += 1
            if self.die_after > 0:
                self.die_after -= 1
        for i in range(len(self.counts)):
            if self.counts[i].op == op and self.counts[i].on_file == on_file and self.counts[i].file == file:
                self.counts[i].calls += 1
                return
        self.counts.append(_Count(op, on_file, file, 1))

    def take_change(mut self) -> UInt64:
        var n = self.next_change
        self.next_change += 1
        return n

    def inode_or_create(mut self, file: UInt64) -> Int:
        """The inode of `file`, made with a pending name if it does not
        exist."""
        var found = self.names.get(file)
        if found >= 0:
            return found
        var i = len(self.inodes)
        self.inodes.append(_Inode(List[UInt8](), List[UInt8](), List[_Change]()))
        self.names.set(file, i)
        var n = self.take_change()
        self.dir_pending.append(_Link(file, i, n))
        return i

    def change(mut self, file: UInt64, var change: _Change):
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

    def after_power_loss(self, keep: LaneKeep) -> _FsState:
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
            var link = self.dir_pending[d].copy()
            if _choice(keep, link.order) == _DROP:
                continue
            names.set(link.name, link.inode)
        next.durable_names = names.copy()
        next.names = names^
        next.next_change = self.next_change
        return next^


def _choice(keep: LaneKeep, n: UInt64) -> Int:
    """What a power loss that keeps what `keep` chooses does to the change of
    order number `n`."""
    if keep._how == 0:
        return _DROP
    if keep._how == 1:
        return _WHOLE
    return Int(_splitmix(keep._seed ^ (n * UInt64(0x9E3779B9))) % 3)


def _torn_prefix(keep: LaneKeep, n: UInt64, length: Int) -> Int:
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


def _not_found() -> LaneIoError:
    return LaneIoError(LaneIoKind.NOT_FOUND, "entity not found")


struct MemLaneFs(LaneFiles):
    """The lane files of one outbox directory in memory, which can crash.
    Handles made by `share` use one file system."""

    var _state: ArcPointer[_FsState]

    def __init__(out self):
        """An empty file system."""
        self._state = ArcPointer[_FsState](_FsState())

    def share(self) -> MemLaneFs:
        """Another handle on this file system."""
        var other = MemLaneFs()
        other._state = self._state.copy()
        return other^

    # -- what a test sets up and asks ----------------------------------------

    def fail(mut self, op: LaneFsOp, file: Optional[LaneName], nth: UInt64, kind: LaneIoKind):
        """The `nth` next call (0 is the next one) of `op` on `file` (on any
        file when none) fails with `kind` and has no effect."""
        var any_file = not file
        var number = UInt64(0)
        if file:
            number = file.value().value
        self._state[].faults.append(_Fault(op, any_file, number, nth, kind))

    def die_after(mut self, n: UInt64):
        """After `n` more mutating calls take effect, the process is dead:
        every later call fails and has no effect."""
        self._state[].die_after = Int(n)

    def dead(self) -> Bool:
        """Whether the process is dead (`die_after`)."""
        return self._state[].dead

    def mutations(self) -> UInt64:
        """The mutating calls that took effect."""
        return self._state[].mutations

    def count(self, op: LaneFsOp, file: Optional[LaneName]) -> UInt64:
        """The calls of `op` on `file` that took effect (none for the
        directory's operations)."""
        var on_file = Bool(file)
        var number = UInt64(0)
        if file:
            number = file.value().value
        for i in range(len(self._state[].counts)):
            var entry = self._state[].counts[i].copy()
            if entry.op == op and entry.on_file == on_file and entry.file == number:
                return entry.calls
        return 0

    def crash(self, how: LaneCrash) -> MemLaneFs:
        """The file system a restart sees after `how`: a new one, whose
        counts, faults and crash point are cleared, with the process alive."""
        var restarted = MemLaneFs()
        if how.is_process():
            restarted._state = ArcPointer[_FsState](self._state[].after_process_crash())
        else:
            restarted._state = ArcPointer[_FsState](self._state[].after_power_loss(how._keep))
        return restarted^

    def current(self, file: LaneName) -> Optional[List[UInt8]]:
        """The bytes a read of `file` sees, or none when it does not exist."""
        var i = self._state[].names.get(file.value)
        if i < 0:
            return None
        return self._state[].inodes[i].current.copy()

    def durable(self, file: LaneName) -> Optional[List[UInt8]]:
        """The bytes of `file` that a power loss now would keep with
        `LaneKeep.NOTHING`, or none when its name would not survive."""
        var i = self._state[].durable_names.get(file.value)
        if i < 0:
            return None
        return self._state[].inodes[i].durable.copy()

    def is_durable(self, file: LaneName, offset: UInt64, length: UInt64) -> Bool:
        """Whether `length` bytes of `file` from `offset` are durable as a read
        sees them: the synced bytes equal the current ones (bytes past a file's
        end read as zeros) and the name is durable."""
        var i = self._state[].names.get(file.value)
        var d = self._state[].durable_names.get(file.value)
        if i < 0 or d < 0 or i != d:
            return False
        var now = _range_of(self._state[].inodes[i].current, offset, length)
        var kept = _range_of(self._state[].inodes[i].durable, offset, length)
        for k in range(len(now)):
            if now[k] != kept[k]:
                return False
        return True

    def read_range(mut self, file: LaneName, offset: UInt64, length: UInt64) raises LaneIoError -> List[UInt8]:
        """`length` bytes of `file` from `offset` as a read sees them (zeros
        past the end): a counted `LaneFsOp.READ` that faults and the crash
        point apply to."""
        self._state[].admit(LaneFsOp.READ, True, file.value)
        var i = self._state[].names.get(file.value)
        if i < 0:
            raise _not_found()
        return _range_of(self._state[].inodes[i].current, offset, length)

    def corrupt(mut self, file: LaneName, offset: UInt64, mask: UInt8):
        """XORs `mask` into the byte at `offset` of `file`, durable and current
        alike: bit rot, or a device that acknowledged a flush it did not do. A
        missing file or an offset past the end changes nothing."""
        var i = self._state[].names.get(file.value)
        if i < 0:
            return
        if offset < UInt64(len(self._state[].inodes[i].durable)):
            self._state[].inodes[i].durable[Int(offset)] ^= mask
        if offset < UInt64(len(self._state[].inodes[i].current)):
            self._state[].inodes[i].current[Int(offset)] ^= mask

    def names(self) -> List[LaneName]:
        """The names of the files a read sees, in order, the floor file's
        included."""
        var out = List[LaneName]()
        for i in range(len(self._state[].names.files)):
            out.append(LaneName(self._state[].names.files[i]))
        return out^

    def write_file(mut self, file: LaneName, offset: UInt64, bytes: List[UInt8]) raises LaneIoError:
        """Writes `bytes` at `offset` of `file`, making it if it does not
        exist (`pwrite`)."""
        self._state[].admit(LaneFsOp.WRITE_AT, True, file.value)
        self._state[].change(file.value, _Change(_WRITE, offset, UInt64(len(bytes)), bytes.copy(), 0))

    def resize_file(mut self, file: LaneName, length: UInt64) raises LaneIoError:
        """Sets the length of `file`, making it if it does not exist
        (`ftruncate`)."""
        self._state[].admit(LaneFsOp.SET_LEN, True, file.value)
        self._state[].change(file.value, _Change(_SET_LEN, 0, length, List[UInt8](), 0))

    def sync_file(mut self, file: LaneName) raises LaneIoError:
        """Makes the bytes and the length of `file` durable (`fdatasync`); a
        file that does not exist raises `NOT_FOUND`."""
        var i = self._state[].names.get(file.value)
        if i < 0:
            raise _not_found()
        self._state[].admit(LaneFsOp.SYNC_DATA, True, file.value)
        self._state[].inodes[i].durable = self._state[].inodes[i].current.copy()
        self._state[].inodes[i].pending.clear()

    def sync_names(mut self) raises LaneIoError:
        """Makes the directory's entries durable: the files created
        (`fsync` of the directory)."""
        self._state[].admit(LaneFsOp.SYNC_DIR, False, 0)
        self._state[].durable_names = self._state[].names.copy()
        self._state[].dir_pending.clear()

    # -- LaneFiles ------------------------------------------------------------

    def list(mut self) raises LaneIoError -> List[LaneName]:
        var out = List[LaneName]()
        var all = self.names()
        for i in range(len(all)):
            if all[i] != _FLOOR_NAME:
                out.append(all[i])
        return out^

    def create(mut self, name: LaneName) raises LaneIoError:
        if self.current(name):
            raise LaneIoError(LaneIoKind.ALREADY_EXISTS, "entity already exists")
        self.resize_file(name, 0)

    def len(mut self, name: LaneName) raises LaneIoError -> UInt64:
        var found = self.current(name)
        if not found:
            raise _not_found()
        return UInt64(len(found.value()))

    def read_at(mut self, name: LaneName, offset: UInt64, length: Int) raises LaneIoError -> List[UInt8]:
        var size = self.len(name)
        var left = UInt64(0)
        if size > offset:
            left = size - offset
        return self.read_range(name, offset, min(UInt64(length), left))

    def write_at(mut self, name: LaneName, offset: UInt64, bytes: List[UInt8]) raises LaneIoError:
        self.write_file(name, offset, bytes)

    def sync_data(mut self, name: LaneName) raises LaneIoError:
        self.sync_file(name)

    def sync_dir(mut self) raises LaneIoError:
        self.sync_names()

    def make_dir(mut self) raises LaneIoError:
        pass

    def remove(mut self, name: LaneName) raises LaneIoError:
        """A `MemLaneFs` cannot remove a file: its bytes are cut to none,
        which a replay passes over."""
        self.resize_file(name, 0)

    def read_floor(mut self) raises LaneIoError -> Optional[List[UInt8]]:
        return self.current(_FLOOR_NAME)

    def write_floor(mut self, bytes: List[UInt8]) raises LaneIoError:
        """Written in place and synced, not renamed: a test crashes the floor
        only where it says so."""
        self.resize_file(_FLOOR_NAME, 0)
        self.write_file(_FLOOR_NAME, 0, bytes)
        self.sync_file(_FLOOR_NAME)
        self.sync_names()
