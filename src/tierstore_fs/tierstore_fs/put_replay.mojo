# =============================================================================
# put_replay.mojo: the names a journal leaves, and what a start found (the
# Rust release's crates/tierstore/src/server/treefs/put/replay.rs, its pure
# part; the store's start, which reads the stage, is `PutStore.open`).
#
# `apply` takes the records of a journal in order. A record that cannot be
# applied is skipped and counted, never refused:
#
#   - create: skipped for a bad directory or name, a number already used, or
#     a name already held; a final name is taken here (a rewritten journal
#     gives each committed name as a create and a commit);
#   - rename: needs a staged entry, a `.part` name that no entry holds;
#   - commit: needs a staged entry, a digest of 64 lower-case hex digits, a
#     final name; it replaces the entry that held that name;
#   - remove: skipped for a number no entry has.
#
# Then a staged entry left with a final name is dropped and counted. A name in
# another directory is another name.
# =============================================================================

from std.collections import Dict, Optional

from tstr_codec import TreeDigest

from .put_journal import Record
from .put_names import PutDir, digest_of_hex, is_component, is_part


struct Entry(Copyable, Equatable, Movable, Writable):
    """A name of the put directory: a staged file (`committed` none) or a
    committed name, with the digest of its object."""

    var dir: String
    var name: String
    var ms: UInt64
    var size: UInt64
    var committed: Optional[TreeDigest]

    def __init__(
        out self, var dir: String, var name: String, ms: UInt64, size: UInt64, committed: Optional[TreeDigest] = None
    ):
        self.dir = dir^
        self.name = name^
        self.ms = ms
        self.size = size
        self.committed = committed

    def key(self) -> String:
        """`<dir>/<name>`: one name of one directory (a name holds no `/`)."""
        return String(self.dir, "/", self.name)

    def __eq__(self, other: Entry) -> Bool:
        if self.dir != other.dir or self.name != other.name or self.ms != other.ms or self.size != other.size:
            return False
        if Bool(self.committed) != Bool(other.committed):
            return False
        return not self.committed or self.committed.value() == other.committed.value()

    def __ne__(self, other: Entry) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.dir, "/", self.name, " ms ", self.ms, " size ", self.size)
        if self.committed:
            writer.write(" committed ", self.committed.value().hex())


@fieldwise_init
struct Replayed(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What a start found: staged files opened again, committed names shown
    again, staged entries whose file was gone, files with no entry, and
    journal lines skipped."""

    var staged: UInt64
    var committed: UInt64
    var dropped: UInt64
    var orphans: UInt64
    var skipped: UInt64

    @staticmethod
    def none() -> Replayed:
        """Nothing found."""
        return Replayed(0, 0, 0, 0, 0)

    def __eq__(self, other: Replayed) -> Bool:
        return (
            self.staged == other.staged
            and self.committed == other.committed
            and self.dropped == other.dropped
            and self.orphans == other.orphans
            and self.skipped == other.skipped
        )

    def __ne__(self, other: Replayed) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        writer.write(
            "Replayed{staged ",
            self.staged,
            ", committed ",
            self.committed,
            ", dropped ",
            self.dropped,
            ", orphans ",
            self.orphans,
            ", skipped ",
            self.skipped,
            "}",
        )


@fieldwise_init
struct Applied(Copyable, Movable):
    """The entries a journal leaves, by number, and the records skipped."""

    var entries: Dict[UInt64, Entry]
    var skipped: UInt64


def _gone() -> Entry:
    return Entry(String(), String(), 0, 0)


def _apply_one(mut entries: Dict[UInt64, Entry], mut names: Dict[String, UInt64], record: Record) -> Bool:
    """Applies `record`; false if it was skipped. `names` holds the number
    of each key."""
    if record.op == Record.CREATE:
        try:
            _ = PutDir.parse(record.dir)
        except:
            return False
        var key = String(record.dir, "/", record.name)
        if not is_component(record.name) or record.id in entries or key in names:
            return False
        entries[record.id] = Entry(record.dir, record.name, record.ms, 0)
        names[key] = record.id
        return True
    var found = entries.get(record.id)
    if not found:
        return False
    var entry = found.value().copy()
    if record.op == Record.REMOVE:
        _ = entries.pop(record.id, _gone())
        _ = names.pop(entry.key(), 0)
        return True
    if entry.committed or not is_component(record.name):
        return False
    var key = String(entry.dir, "/", record.name)
    if record.op == Record.RENAME:
        if not is_part(record.name) or key in names:
            return False
        _ = names.pop(entry.key(), 0)
        names[key] = record.id
        entry.name = record.name
        entries[record.id] = entry^
        return True
    var digest = digest_of_hex(record.sha256)
    if not digest or is_part(record.name):
        return False
    var earlier = names.get(key)
    if earlier:
        _ = entries.pop(earlier.value(), _gone())
    _ = names.pop(entry.key(), 0)
    names[key] = record.id
    entries[record.id] = Entry(entry.dir, record.name, record.ms, record.size, digest)
    return True


def apply(records: List[Record]) -> Applied:
    """The entries `records` leave, in order, and the records skipped (with
    each staged entry left with a final name)."""
    var entries = Dict[UInt64, Entry]()
    var names = Dict[String, UInt64]()
    var skipped = UInt64(0)
    for record in records:
        if not _apply_one(entries, names, record):
            skipped += 1
    var dead = List[UInt64]()
    for item in entries.items():
        if not item.value.committed and not is_part(item.value.name):
            dead.append(item.key)
    for id in dead:
        _ = entries.pop(id, _gone())
        skipped += 1
    return Applied(entries^, skipped)


def ids_in_order(entries: Dict[UInt64, Entry]) -> List[UInt64]:
    """The numbers of `entries`, least first."""
    var ids = List[UInt64]()
    for item in entries.items():
        ids.append(item.key)
    sort(ids)
    return ids^


def live_records(entries: Dict[UInt64, Entry]) -> List[Record]:
    """The records that give `entries` again, by number: a create for each,
    and a commit after the create of a committed one."""
    var records = List[Record]()
    for id in ids_in_order(entries):
        var entry = entries.get(id).value().copy()
        records.append(Record.create(id, entry.dir, entry.name, entry.ms))
        if entry.committed:
            records.append(Record.commit(id, entry.name, entry.committed.value().hex(), entry.size, entry.ms))
    return records^
