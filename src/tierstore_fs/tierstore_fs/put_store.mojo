# =============================================================================
# put_store.mojo: the staged files and committed names of the put directory
# (the Rust release's crates/tierstore/src/server/treefs/put/store.rs,
# commit.rs, sweep.rs, compact.rs and store_limits.rs).
#
# A job writes `<dir>/<name>.part`, a new name (create-only). Its bytes are a
# staged file, `<id>.stage` in the stage directory, hashed while the writes
# come in order. A rename to another `.part` name changes the name (one that
# ends in `.sha256-<hex>.part` expects that digest of the bytes); a rename to
# a final name is the commit: refused while a handle of the file is open, the
# digest checked, the bytes put upstream, and the name then shown, committed,
# until the committed TTL. Unlinking a `.part` name aborts it. Each change is
# a line of the journal, so that a start opens the staged files again
# (`open`). The sweep removes a staged file at the stage TTL (from its
# create), a committed name at the committed TTL (from its commit), and a
# file with no entry ten minutes after the start found it.
#
# The quotas: a create is refused with `NO_SPACE` while the stage's volume has
# less than `min_free_bytes` free after the cache was asked once to make that
# room; with `QUOTA` (`files`) when its directory holds `max_dir_files`
# names; a write with `TOO_LARGE` past `max_object_bytes` and with `QUOTA`
# (`bytes`) past `max_dir_bytes` staged in its directory. The bounds: at most
# `staged_budget` staged files (a create past it is `BUDGET`; the files a
# start opens again are all kept), and `committed_budget` committed names: a
# commit at it lets the oldest names go (by commit time, then number) and is
# never refused, and the sweep trims them from above 90% of it to 80%.
# A write that finds the volume full (`ENOSPC`) asks the cache on it once for
# `min_free_bytes` and the write's length free (put_stage.mojo's room) and is
# written once more; a volume still full is the write's `ENOSPC`, which says
# the bytes asked and the bytes the cache freed.
#
# The store is one value, changed through `mut self`: the frontend serializes
# its requests on it. A commit is a value too: `rename` to a final name gives
# it, the caller uploads its staged file (`path_of`), and `finish` records it,
# or `end` gives the file back staged as it was.
#
# Where it differs from the Rust store:
#
#   - The bounds are the settings' numbers (`staged_budget`,
#     `committed_budget`); there is no resource manager of the process, which
#     in the Rust release derives them and also charges each committed name
#     to its memory. The sweep trims the names above 90% in one pass, with no
#     hysteresis between sweeps.
#   - A journal line that cannot be appended at a create or a rename is `EIO`
#     with the journal's words, not the system's errno (komira's write gives
#     none), and so is a failed write of a staged file (put_stage.mojo).
#   - The start lists the stage with komira's `list_dir`, which refuses a name
#     that is not UTF-8: a stage with such a file does not open. The volumes
#     of the stage and the cache are their own directories' (`lstat`: a link
#     to the stage or the cache is not followed).
# =============================================================================

from std.collections import Dict, Optional

from containers.slab import Slab
from libc.at_calls import at_cwd, mkdirat, unlinkat
from libc.dir_walk import DirEntry, list_dir
from libc.path_calls import FileKind, lstat
from tstr_codec import TreeDigest
import log as log
from log import ArgStr

from .put_error import EIO, ENOSPC, OpenError, PutError
from .put_hasher import InlineHash
from .put_journal import NEW_FILE, Journal, Record, decode, sync_dir
from .put_names import PutDir, check_component, check_prefixes, expected_digest, is_part
from .put_replay import Entry, Replayed, apply, ids_in_order, live_records
from .put_stage import StageFiles, stage_id, stage_name
from .put_upload import PutOutcome

comptime MOST_STAGED: UInt64 = 131_072
"""The staged files a store holds at most, by default."""
comptime MOST_COMMITTED: UInt64 = 262_144
"""The committed names a store shows at most, by default."""
comptime ORPHAN_GRACE_MS: UInt64 = 600_000
"""How long a file with no entry is left after a start found it."""
comptime COMPACT_SLACK: UInt64 = 64
"""The lines past two for each live name before a sweep rewrites the journal."""
comptime INLINE_BATCH: UInt64 = 16
"""The committed names a commit at the bound lets go beyond its own."""
comptime STAGE_TTL_MS: UInt64 = 43_200_000
"""`fs.put.stage_ttl_secs`'s default, in milliseconds."""
comptime COMMITTED_TTL_MS: UInt64 = 600_000
"""`fs.put.committed_ttl_secs`'s default, in milliseconds."""
comptime HANDLE_OPEN: StaticString = "a handle of the file is open"
comptime FILE_RUNNING: StaticString = "a commit of the file is running"
comptime KEY_RUNNING: StaticString = "a commit of the key is running"


struct PutSettings(Copyable, Movable):
    """The settings of a store (`fs.put.*`) and its bounds."""

    var prefixes: List[String]
    var max_object_bytes: Optional[UInt64]
    var max_dir_bytes: Optional[UInt64]
    var max_dir_files: Optional[UInt64]
    var min_free_bytes: Optional[UInt64]
    var stage_ttl_ms: UInt64
    var committed_ttl_ms: UInt64
    var staged_budget: UInt64
    var committed_budget: UInt64

    def __init__(out self, var prefixes: List[String]):
        """`prefixes`, no limit, the default TTLs and bounds."""
        self.prefixes = prefixes^
        self.max_object_bytes = None
        self.max_dir_bytes = None
        self.max_dir_files = None
        self.min_free_bytes = None
        self.stage_ttl_ms = STAGE_TTL_MS
        self.committed_ttl_ms = COMMITTED_TTL_MS
        self.staged_budget = MOST_STAGED
        self.committed_budget = MOST_COMMITTED


@fieldwise_init
struct DirUse(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What a directory holds: its names (staged and committed), and the
    bytes of its staged files."""

    var files: UInt64
    var bytes: UInt64

    def __eq__(self, other: DirUse) -> Bool:
        return self.files == other.files and self.bytes == other.bytes

    def __ne__(self, other: DirUse) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write("DirUse{files ", self.files, ", bytes ", self.bytes, "}")


@fieldwise_init
struct Orphan(Copyable, Equatable, ImplicitlyCopyable, Movable):
    """A staged file a start found with no entry, and when."""

    var id: UInt64
    var found_ms: UInt64

    def __eq__(self, other: Orphan) -> Bool:
        return self.id == other.id and self.found_ms == other.found_ms

    def __ne__(self, other: Orphan) -> Bool:
        return not self == other


@fieldwise_init
struct SweepReport(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What a sweep removed: staged files, committed names, files with no
    entry, and committed names trimmed to the bound."""

    var parts: UInt64
    var committed: UInt64
    var orphans: UInt64
    var trimmed: UInt64

    def __eq__(self, other: SweepReport) -> Bool:
        return (
            self.parts == other.parts
            and self.committed == other.committed
            and self.orphans == other.orphans
            and self.trimmed == other.trimmed
        )

    def __ne__(self, other: SweepReport) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write(
            "SweepReport{parts ",
            self.parts,
            ", committed ",
            self.committed,
            ", orphans ",
            self.orphans,
            ", trimmed ",
            self.trimmed,
            "}",
        )


@fieldwise_init
struct Gauge(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A bound: what is held, the limit, and how often it refused or let go."""

    var held: UInt64
    var limit: UInt64
    var refused: UInt64

    def __eq__(self, other: Gauge) -> Bool:
        return self.held == other.held and self.limit == other.limit and self.refused == other.refused

    def __ne__(self, other: Gauge) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write("Gauge{held ", self.held, ", limit ", self.limit, ", refused ", self.refused, "}")


@fieldwise_init
struct Commit(Copyable, Movable):
    """A running commit: the staged file `id`, put as `key` (`<dir>/<name>`)
    with its digest and size. `finish` or `end` ends it."""

    var id: UInt64
    var dir: String
    var name: String
    var key: String
    var sha256: TreeDigest
    var size: UInt64


def _warn(text: String):
    log.warn["tierstore fs: {}", "tierstore_fs"](ArgStr(text))


def _permille(n: UInt64, k: UInt64) -> UInt64:
    return UInt64((UInt128(n) * UInt128(k)) // 1000)


def _make_dirs(path: String) raises:
    """Makes `path` and each directory above it that is missing, for this
    process alone (mode 0700)."""
    var made = String()
    for part in path.split("/"):
        if made.byte_length() > 0 or path.startswith("/"):
            made += "/"
        made += String(part)
        if part.byte_length() > 0:
            _ = mkdirat(at_cwd(), made, 0o700)


def _by_commit_time(entries: Dict[UInt64, Entry]) -> List[UInt64]:
    """The numbers of the committed names of `entries`, by commit time and
    then number."""
    var times = List[UInt64]()
    var group_of = Dict[UInt64, Int]()
    var groups = List[List[UInt64]]()
    for id in ids_in_order(entries):
        var entry = entries.get(id).value().copy()
        if not entry.committed:
            continue
        var group = group_of.get(entry.ms)
        if not group:
            times.append(entry.ms)
            group = Optional(len(groups))
            group_of[entry.ms] = group.value()
            groups.append(List[UInt64]())
        groups[group.value()].append(id)
    sort(times)
    var ids = List[UInt64]()
    for ms in times:
        ids.extend(groups[group_of.get(ms).value()].copy())
    return ids^


def _device(path: String) raises -> Int:
    var found = lstat(path)
    if not found:
        raise Error(String(path, ": no such directory"))
    return found.value().device


struct PutStore[S: StageFiles](Movable):
    """The staged files and committed names of one stage directory."""

    var _settings: PutSettings
    var _files: Self.S
    var _entries: Dict[UInt64, Entry]
    var _names: Dict[String, UInt64]
    var _slots: Dict[UInt64, Int]
    var _hashes: Slab[InlineHash]
    var _free_slots: List[Int]
    var _handles: Dict[UInt64, UInt64]
    var _open_by_file: Dict[UInt64, Int]
    var _uploading: Dict[UInt64, String]
    var _uploading_keys: Dict[String, UInt64]
    var _dirs: Dict[String, DirUse]
    var _dirs_emptied: UInt64
    var _orphans: List[Orphan]
    var _next_id: UInt64
    var _next_handle: UInt64
    var _journal: Journal
    var _order_ms: List[UInt64]
    var _order_ids: List[UInt64]
    var _order_head: Int
    var _committed_held: UInt64
    var _committed_evicted: UInt64
    var _staged_refused: UInt64
    var _replayed: Replayed

    def __init__(out self, var settings: PutSettings, var files: Self.S, var journal: Journal, next_id: UInt64):
        self._settings = settings^
        self._files = files^
        self._entries = Dict[UInt64, Entry]()
        self._names = Dict[String, UInt64]()
        self._slots = Dict[UInt64, Int]()
        self._hashes = Slab[InlineHash]()
        self._free_slots = List[Int]()
        self._handles = Dict[UInt64, UInt64]()
        self._open_by_file = Dict[UInt64, Int]()
        self._uploading = Dict[UInt64, String]()
        self._uploading_keys = Dict[String, UInt64]()
        self._dirs = Dict[String, DirUse]()
        self._dirs_emptied = 0
        self._orphans = List[Orphan]()
        self._next_id = next_id
        self._next_handle = 1
        self._journal = journal^
        self._order_ms = List[UInt64]()
        self._order_ids = List[UInt64]()
        self._order_head = 0
        self._committed_held = 0
        self._committed_evicted = 0
        self._staged_refused = 0
        self._replayed = Replayed.none()

    # ---- the start ----------------------------------------------------------

    @staticmethod
    def open(var settings: PutSettings, var files: Self.S, cache: String, now_ms: UInt64) raises OpenError -> Self:
        """The store over the stage directory of `files`, made (0700) if it is
        missing and on the volume of the cache directory `cache`: the journal
        applied, each staged file that is there opened again (its size the
        file's, its hash unknown; no handle), each staged entry whose file is
        gone dropped, each file with no entry left for the sweep, and the
        journal rewritten with the live names. `replayed` says what it
        found."""
        var bad = check_prefixes(settings.prefixes)
        if bad:
            raise OpenError.prefix(bad.value())
        var stage = files.directory()
        var stage_device: Int
        try:
            _make_dirs(stage)
            stage_device = _device(stage)
        except e:
            raise OpenError.io(stage, String(e))
        var cache_device: Int
        try:
            cache_device = _device(cache)
        except e:
            raise OpenError.io(cache, String(e))
        if cache_device != stage_device:
            raise OpenError.other_volume(stage, cache)
        var text: List[UInt8]
        var listed: List[DirEntry]
        try:
            var leftover = String(stage, "/", NEW_FILE)
            if lstat(leftover):
                unlinkat(at_cwd(), leftover, False)
            text = Journal.read(stage)
            listed = list_dir(stage)
        except e:
            raise OpenError.io(stage, String(e))
        var decoded = decode(Span(text))
        var most_recorded = Optional[UInt64](None)
        for record in decoded.records:
            if not most_recorded or record.id > most_recorded.value():
                most_recorded = Optional(record.id)
        var applied = apply(decoded.records)
        var found = Dict[UInt64, Int]()
        var top = most_recorded
        for item in listed:
            var id = stage_id(item.path)
            if id:
                # A file that is not a regular one (a link) is refused if an
                # entry names it, and never followed.
                found[id.value()] = item.stat.size if item.stat.kind == FileKind.REGULAR else -1
                if not top or id.value() > top.value():
                    top = id
        var next_id = UInt64(0) if not top else top.value() + 1
        var replayed = Replayed.none()
        replayed.skipped = decoded.skipped + applied.skipped
        var kept = Dict[UInt64, Entry]()
        var reopened = List[UInt64]()
        for id in ids_in_order(applied.entries):
            var entry = applied.entries.get(id).value().copy()
            if entry.committed:
                replayed.committed += 1
                kept[id] = entry^
                continue
            var size = found.get(id)
            if not size:
                replayed.dropped += 1
                continue
            _ = found.pop(id, 0)
            if size.value() < 0:
                var path = String(stage, "/", stage_name(id))
                raise OpenError.io(path, "not a regular file: a link is not followed")
            entry.size = UInt64(size.value())
            kept[id] = entry^
            reopened.append(id)
            replayed.staged += 1
        var orphans = List[Orphan]()
        for item in found.items():
            orphans.append(Orphan(item.key, now_ms))
        replayed.orphans = UInt64(len(orphans))
        var journal: Journal
        try:
            journal = Journal.rewrite(stage, live_records(kept))
        except e:
            raise OpenError.io(stage, String(e))
        if replayed.staged > settings.staged_budget:
            _warn(
                String(
                    "opened ",
                    replayed.staged,
                    " staged files again, over its budget of ",
                    settings.staged_budget,
                    ": each is kept, and a create is refused until they are fewer",
                )
            )
        var store = Self(settings^, files^, journal^, next_id)
        for id in ids_in_order(kept):
            if not kept.get(id).value().committed:
                store._insert(id, kept.get(id).value().copy())
        for id in _by_commit_time(kept):
            store._insert(id, kept.get(id).value().copy())
        for id in reopened:
            store._new_slot(id, InlineHash.unknown())
        store._orphans = orphans^
        store._replayed = replayed
        return store^

    def replayed(self) -> Replayed:
        """What the start found."""
        return self._replayed

    # ---- the table ----------------------------------------------------------

    def _new_slot(mut self, id: UInt64, var hash: InlineHash):
        if len(self._free_slots) > 0:
            var slot = self._free_slots.pop()
            self._hashes.set(slot, hash^)
            self._slots[id] = slot
        else:
            self._slots[id] = len(self._hashes)
            self._hashes.append(hash^)

    def _insert(mut self, id: UInt64, var entry: Entry):
        var use = self._dirs.get(entry.dir).or_else(DirUse(0, 0))
        use.files += 1
        if entry.committed:
            self._order_committed(id, entry.ms)
        else:
            use.bytes += entry.size
        self._dirs[entry.dir] = use
        self._names[entry.key()] = id
        self._entries[id] = entry^

    def _order_committed(mut self, id: UInt64, ms: UInt64):
        """Puts the committed name `id` in the order of the names to let go,
        by commit time and then number. A commit comes at the end (the clock
        moves on); a start puts them in that order."""
        var at = len(self._order_ids)
        while at > self._order_head:
            var before_ms = self._order_ms[at - 1]
            if before_ms < ms or (before_ms == ms and self._order_ids[at - 1] < id):
                break
            at -= 1
        self._order_ms.insert(at, ms)
        self._order_ids.insert(at, id)
        self._committed_held += 1

    def _shown(self, at: Int) -> Bool:
        """Whether the name at `at` of the order is still shown: a name that
        went stays in the order until the order is compacted."""
        var entry = self._entries.get(self._order_ids[at])
        return Bool(entry) and Bool(entry.value().committed) and entry.value().ms == self._order_ms[at]

    def _compact_order(mut self):
        """Drops the names that went from the order, once they are more than
        those shown and 64 (each name is dropped once: no shift per name)."""
        if len(self._order_ids) - self._order_head <= 2 * Int(self._committed_held) + Int(COMPACT_SLACK):
            return
        var ms = List[UInt64]()
        var ids = List[UInt64]()
        for at in range(self._order_head, len(self._order_ids)):
            if self._shown(at):
                ms.append(self._order_ms[at])
                ids.append(self._order_ids[at])
        self._order_ms = ms^
        self._order_ids = ids^
        self._order_head = 0

    def _take(mut self, id: UInt64) -> Optional[Entry]:
        """Removes the entry `id`, its name, its hash, its upload mark and
        every handle of it. The caller writes its journal line and removes its
        file."""
        var found = self._entries.get(id)
        if not found:
            return None
        var entry = found.value().copy()
        _ = self._entries.pop(id, entry.copy())
        _ = self._names.pop(entry.key(), 0)
        var slot = self._slots.get(id)
        if slot:
            _ = self._slots.pop(id, 0)
            self._free_slots.append(slot.value())
        self._end_upload(id)
        if id in self._open_by_file:
            var gone = List[UInt64]()
            for item in self._handles.items():
                if item.value == id:
                    gone.append(item.key)
            for handle in gone:
                _ = self._handles.pop(handle, 0)
            _ = self._open_by_file.pop(id, 0)
        var use = self._dirs.get(entry.dir).value()
        use.files -= 1
        if entry.committed:
            self._committed_held -= 1
            self._compact_order()
        else:
            use.bytes -= entry.size
        if use.files == 0:
            _ = self._dirs.pop(entry.dir, use)
            self._dirs_emptied += 1
        else:
            self._dirs[entry.dir] = use
        return entry^

    def _end_upload(mut self, id: UInt64):
        var key = self._uploading.get(id)
        if key:
            _ = self._uploading.pop(id, String())
            _ = self._uploading_keys.pop(key.value(), 0)

    def _give_back(mut self, id: UInt64):
        """The number `id` is used again if no number was taken after it."""
        if self._next_id == id + 1:
            self._next_id = id

    def _note(mut self, record: Record):
        """Appends `record`; a failure is said, and the change stands."""
        try:
            self._journal.append(record)
        except e:
            _warn(String("the put journal is not written (", record, "): ", e))

    def _check_room_for(self, dir: PutDir, name: String) raises PutError:
        if String(dir.path, "/", name) in self._names:
            raise PutError.exists()
        if self._settings.max_dir_files:
            var use = self._dirs.get(dir.path)
            if use and use.value().files >= self._settings.max_dir_files.value():
                raise PutError.quota("files")

    def _id_of(self, dir: PutDir, name: String) raises PutError -> UInt64:
        var id = self._names.get(String(dir.path, "/", name))
        if not id:
            raise PutError.not_found()
        return id.value()

    # ---- a job's requests ---------------------------------------------------

    def create(mut self, dir: PutDir, name: String, now_ms: UInt64) raises PutError -> UInt64:
        """Makes the staged file of the `.part` name `name` in `dir` at
        `now_ms`, and gives the handle open on it."""
        check_component(name)
        _ = dir.key(name)
        if not is_part(name):
            raise PutError.not_permitted("a new file's name ends in .part")
        var asked = False
        while True:
            self._check_room_for(dir, name)
            if not self._settings.min_free_bytes:
                break
            var least = self._settings.min_free_bytes.value()
            var free = self._files.free_bytes()
            if free >= least:
                break
            if asked:
                raise PutError.no_space(free, least)
            _ = self._files.make_room(least)
            asked = True
        var held = UInt64(len(self._slots))
        if held >= self._settings.staged_budget:
            self._staged_refused += 1
            raise PutError.budget(
                String(
                    "staged_files: budget ",
                    self._settings.staged_budget,
                    ", held ",
                    held,
                    " (",
                    held,
                    " in use), needed 1: every item that holds it is in use",
                )
            )
        var id = self._next_id
        self._next_id += 1
        try:
            self._files.make(id)
        except e:
            self._give_back(id)
            raise e^
        try:
            self._journal.append(Record.create(id, dir.path, name, now_ms))
        except e:
            _ = self._files.remove(id)
            self._give_back(id)
            raise PutError.io(EIO, String("the put journal: ", e))
        var handle = self._next_handle
        self._next_handle += 1
        self._handles[handle] = id
        self._open_by_file[id] = 1
        self._new_slot(id, InlineHash())
        self._insert(id, Entry(dir.path, name, now_ms, 0))
        return handle

    def _reserve(mut self, id: UInt64, end: UInt64) raises PutError -> UInt64:
        if id in self._uploading:
            raise PutError.busy(FILE_RUNNING)
        var entry = self._entries.get(id).value().copy()
        if end <= entry.size:
            return 0
        var growth = end - entry.size
        if self._settings.max_object_bytes and end > self._settings.max_object_bytes.value():
            raise PutError.too_large()
        var use = self._dirs.get(entry.dir).value()
        if self._settings.max_dir_bytes:
            var most = self._settings.max_dir_bytes.value()
            if use.bytes > most or growth > most - use.bytes:
                raise PutError.quota("bytes")
        use.bytes += growth
        self._dirs[entry.dir] = use
        entry.size = end
        self._entries[id] = entry^
        return growth

    def _unreserve(mut self, id: UInt64, growth: UInt64):
        var entry = self._entries.get(id).value().copy()
        var use = self._dirs.get(entry.dir).value()
        use.bytes -= growth
        self._dirs[entry.dir] = use
        entry.size -= growth
        self._entries[id] = entry^

    def _try_write(mut self, id: UInt64, offset: UInt64, bytes: Span[UInt8, _]) -> Optional[PutError]:
        try:
            self._files.write_at(id, offset, bytes)
            return None
        except e:
            return Optional(e^)

    def write(mut self, handle: UInt64, offset: UInt64, bytes: Span[UInt8, _]) raises PutError -> Int:
        """Writes `bytes` at `offset` of the file of `handle`. A volume found
        full asks the cache for room (the bytes kept free and these) and is
        written once more; found full again, the write is refused `ENOSPC`
        with the system's words, the bytes asked and the bytes freed. A failed
        write makes the hash unknown."""
        var length = UInt64(len(bytes))
        if offset > UInt64.MAX - length:
            raise PutError.too_large()
        var id = self._handles.get(handle)
        if not id or id.value() not in self._slots:
            raise PutError.bad_handle()
        var growth = self._reserve(id.value(), offset + length)
        var failed = self._try_write(id.value(), offset, bytes)
        if failed and failed.value().errno() == ENOSPC:
            var keep = self._settings.min_free_bytes.or_else(0)
            var room = keep + length if keep <= UInt64.MAX - length else UInt64.MAX
            var freed = self._files.make_room(room)
            failed = self._try_write(id.value(), offset, bytes)
            if failed and failed.value().errno() == ENOSPC:
                failed = Optional(
                    PutError.io(
                        ENOSPC,
                        String(
                            failed.value().why,
                            "; the cache on the volume was asked for ",
                            room,
                            " bytes free and freed ",
                            freed,
                        ),
                    )
                )
        var slot = self._slots.get(id.value()).value()
        if failed:
            self._hashes[slot].forget()
            self._unreserve(id.value(), growth)
            raise failed.value().copy()
        self._hashes[slot].wrote(offset, bytes)
        return len(bytes)

    def release(mut self, handle: UInt64) -> Optional[UInt64]:
        """Closes `handle`, and gives the number of its file."""
        var id = self._handles.get(handle)
        if not id:
            return None
        _ = self._handles.pop(handle, 0)
        var open = self._open_by_file.get(id.value()).or_else(1)
        if open <= 1:
            _ = self._open_by_file.pop(id.value(), 0)
        else:
            self._open_by_file[id.value()] = open - 1
        return id

    def adopt(mut self, id: UInt64) raises PutError -> UInt64:
        """A new handle on the staged file `id` (a handle handed over)."""
        if id not in self._slots:
            raise PutError.bad_handle()
        var handle = self._next_handle
        self._next_handle += 1
        self._handles[handle] = id
        self._open_by_file[id] = self._open_by_file.get(id).or_else(0) + 1
        return handle

    def rename(mut self, dir: PutDir, src: String, dst: String) raises PutError -> Optional[Commit]:
        """Renames the `.part` name `src` to `dst`: a `.part` name changes the
        name (none is given); a final name begins the commit."""
        check_component(src)
        check_component(dst)
        var key = dir.key(dst)
        if not is_part(src):
            raise PutError.not_permitted("only a .part name is renamed")
        if not is_part(dst):
            return Optional(self._begin_commit(dir, src, dst, key))
        var id = self._id_of(dir, src)
        if src == dst:
            return None
        if key in self._names:
            raise PutError.exists()
        if id in self._uploading:
            raise PutError.busy(FILE_RUNNING)
        try:
            self._journal.append(Record.rename(id, dst))
        except e:
            raise PutError.io(EIO, String("the put journal: ", e))
        var entry = self._entries.get(id).value().copy()
        _ = self._names.pop(entry.key(), 0)
        entry.name = dst
        self._names[key] = id
        self._entries[id] = entry^
        return None

    def unlink(mut self, dir: PutDir, name: String) raises PutError:
        """Aborts the staged file of the `.part` name `name`."""
        check_component(name)
        if not is_part(name):
            raise PutError.not_permitted("only a .part name is removed")
        var id = self._id_of(dir, name)
        if id in self._uploading:
            raise PutError.busy(FILE_RUNNING)
        _ = self._take(id)
        self._note(Record.remove(id))
        _ = self._files.remove(id)

    # ---- the commit ---------------------------------------------------------

    def _begin_commit(mut self, dir: PutDir, src: String, dst: String, key: String) raises PutError -> Commit:
        var id = self._id_of(dir, src)
        if id in self._uploading:
            raise PutError.busy(FILE_RUNNING)
        if id in self._open_by_file:
            raise PutError.busy(HANDLE_OPEN)
        if key in self._uploading_keys:
            raise PutError.busy(KEY_RUNNING)
        var size = self._entries.get(id).value().size
        self._uploading[id] = key
        self._uploading_keys[key] = id
        try:
            var slot = self._slots.get(id).value()
            var known = self._hashes[slot].digest(size)
            var sha256: TreeDigest
            if known:
                sha256 = known.value()
            else:
                var hashed = self._files.hash(id)
                sha256 = hashed.digest
                size = hashed.size
            var expected = expected_digest(src)
            if expected and expected.value() != sha256:
                raise PutError.digest_mismatch(expected.value().hex(), sha256.hex())
            if self._settings.max_object_bytes and size > self._settings.max_object_bytes.value():
                raise PutError.too_large()
            return Commit(id, dir.path, dst, key, sha256, size)
        except e:
            self._end_upload(id)
            raise e^

    def end(mut self, commit: Commit):
        """Ends `commit` unrecorded: the file stays staged as it was."""
        self._end_upload(commit.id)

    def finish(mut self, commit: Commit, outcome: PutOutcome, now_ms: UInt64) raises PutError:
        """Records `commit` at `now_ms` if the upstream has its object
        (`CREATED`, `ALREADY_STORED`): the name it replaces goes, the staged
        file goes, and the committed name is shown. Any other outcome is its
        refusal, and the file stays staged for the same rename."""
        if outcome != PutOutcome.CREATED and outcome != PutOutcome.ALREADY_STORED:
            self._end_upload(commit.id)
            if outcome == PutOutcome.EXISTS_DIFFERENT:
                raise PutError.exists_different()
            if outcome == PutOutcome.CHECKSUM:
                raise PutError.checksum()
            if outcome == PutOutcome.TOO_LARGE:
                raise PutError.too_large()
            raise PutError.upstream()
        var earlier = self._names.get(commit.key)
        if earlier and earlier.value() != commit.id:
            _ = self._take(earlier.value())
            self._note(Record.remove(earlier.value()))
        if self._committed_held >= self._settings.committed_budget:
            self._let_go_names(True)
            if self._committed_held >= self._settings.committed_budget:
                _warn("a committed name is kept over the budget, as no older name could go")
        _ = self._take(commit.id)
        self._note(Record.commit(commit.id, commit.name, commit.sha256.hex(), commit.size, now_ms))
        self._insert(commit.id, Entry(commit.dir, commit.name, now_ms, commit.size, commit.sha256))
        _ = self._files.remove(commit.id)

    def path_of(self, commit: Commit) -> String:
        """The staged file of `commit`, which its upload reads."""
        return String(self._files.directory(), "/", stage_name(commit.id))

    def _let_go_names(mut self, at_bound: Bool) -> UInt64:
        """Lets the oldest committed names go: at the bound, enough for this
        one and a batch more (at least one, at most down to 80%); in the
        sweep, down to 80%."""
        var budget = self._settings.committed_budget
        var held = self._committed_held
        var low = _permille(budget, 800)
        var above_low = held - low if held > low else 0
        var n = above_low
        if at_bound:
            var over = held + 1 + INLINE_BATCH
            n = max(UInt64(1), min(above_low, over - budget if over > budget else 0))
        n = min(n, held)
        var gone = UInt64(0)
        while gone < n:
            var at = self._order_head
            self._order_head += 1
            if not self._shown(at):
                continue
            var id = self._order_ids[at]
            _ = self._take(id)
            self._note(Record.remove(id))
            self._committed_evicted += 1
            gone += 1
        return n

    # ---- the sweep ----------------------------------------------------------

    def sweep(mut self, now_ms: UInt64) -> SweepReport:
        """Removes what is due at `now_ms`: a staged file at the stage TTL
        from its create (not while its commit runs), a committed name at the
        committed TTL from its commit, a file with no entry ten minutes after
        the start found it; trims the committed names from above 90% of
        their bound to 80%, and rewrites a journal of mostly dead lines."""
        var report = SweepReport(0, 0, 0, 0)
        var due = List[UInt64]()
        for item in self._entries.items():
            var ttl = self._settings.committed_ttl_ms if item.value.committed else self._settings.stage_ttl_ms
            var age = now_ms - item.value.ms if now_ms > item.value.ms else 0
            if age >= ttl and item.key not in self._uploading:
                due.append(item.key)
        sort(due)
        var files = List[UInt64]()
        for id in due:
            var taken = self._take(id)
            var entry = taken.value().copy()
            self._note(Record.remove(id))
            if entry.committed:
                report.committed += 1
            else:
                report.parts += 1
                files.append(id)
        var young = List[Orphan]()
        for orphan in self._orphans:
            var age = now_ms - orphan.found_ms if now_ms > orphan.found_ms else 0
            if age >= ORPHAN_GRACE_MS:
                report.orphans += 1
                files.append(orphan.id)
            else:
                young.append(orphan)
        self._orphans = young^
        for id in files:
            _ = self._files.remove(id)
        var held = self._committed_held
        if held > _permille(self._settings.committed_budget, 900):
            report.trimmed = self._let_go_names(False)
        self.compact_journal()
        return report

    def compact_journal(mut self):
        """Rewrites the journal with the live names when it holds more than
        two lines for each and 64 more; a failure is said and leaves it."""
        var live = UInt64(len(self._entries))
        if self._journal.lines() <= 2 * live + COMPACT_SLACK:
            return
        var stage = self._files.directory()
        try:
            var fresh = Journal.begin_rewrite(stage, live_records(self._entries))
            fresh.finish_rewrite(List[Record]())
            self._journal = fresh^
            sync_dir(stage)
        except e:
            try:
                var leftover = String(stage, "/", NEW_FILE)
                if lstat(leftover):
                    unlinkat(at_cwd(), leftover, False)
            except:
                pass
            _warn(String("the put journal in ", stage, " is not rewritten: ", e))

    # ---- what the frontend asks ---------------------------------------------

    def find(self, dir: PutDir, name: String) -> Optional[UInt64]:
        """The number of the name `name` of `dir`."""
        return self._names.get(String(dir.path, "/", name))

    def entry(self, id: UInt64) -> Optional[Entry]:
        """The entry numbered `id`."""
        return self._entries.get(id)

    def names_in(self, dir: PutDir) -> List[String]:
        """The names of `dir`, staged and committed, in byte order."""
        var names = List[String]()
        for item in self._entries.items():
            if item.value.dir == dir.path:
                names.append(item.value.name)
        sort(names)
        return names^

    def handles_of(self, id: UInt64) -> List[UInt64]:
        """The open handles of the file `id`, least first."""
        var handles = List[UInt64]()
        for item in self._handles.items():
            if item.value == id:
                handles.append(item.key)
        sort(handles)
        return handles^

    def dir_use(self, dir: PutDir) -> DirUse:
        """What `dir` holds."""
        return self._dirs.get(dir.path).or_else(DirUse(0, 0))

    def dirs(self) -> List[String]:
        """The directories that hold a name, in byte order."""
        var dirs = List[String]()
        for item in self._dirs.items():
            dirs.append(item.key)
        sort(dirs)
        return dirs^

    def holds(self, dir: String) -> Bool:
        """Whether `dir` holds a name."""
        return dir in self._dirs

    def holds_under(self, dir: String) -> Bool:
        """Whether `dir`, or a directory under it, holds a name."""
        if dir in self._dirs:
            return True
        var below = String(dir, "/")
        for item in self._dirs.items():
            if item.key.startswith(below):
                return True
        return False

    def dirs_emptied(self) -> UInt64:
        """How many directories lost their last name."""
        return self._dirs_emptied

    def running(self) -> Int:
        """The commits running."""
        return len(self._uploading)

    def orphans(self) -> List[Orphan]:
        """The files with no entry the sweep has not removed yet."""
        return self._orphans.copy()

    def journal_lines(self) -> UInt64:
        """The lines of the journal file."""
        return self._journal.lines()

    def staged_gauge(self) -> Gauge:
        """The staged files held, their bound, and the creates it refused."""
        return Gauge(UInt64(len(self._slots)), self._settings.staged_budget, self._staged_refused)

    def committed_gauge(self) -> Gauge:
        """The committed names shown, their bound, and the names let go for
        it."""
        return Gauge(self._committed_held, self._settings.committed_budget, self._committed_evicted)
