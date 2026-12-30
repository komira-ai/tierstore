# =============================================================================
# put_journal.mojo: the journal of the stage directory (the Rust release's
# crates/tierstore/src/server/treefs/put/journal.rs; the fixtures
# fs_put_journal.jsonl and fs_put_journal_newer.jsonl of
# crates/tierstore/tests/stored_formats/fixtures/).
#
# One JSON object to a line, appended for each change, so that a start knows
# what each staged file is:
#
#   {"op":"create","id":7,"dir":"cas/b/1/n","name":"pack.part","ms":1700000000000}
#   {"op":"rename","id":7,"name":"pack.sha256-<64 hex>.part"}
#   {"op":"commit","id":7,"name":"pack","sha256":"<64 hex>","size":42,"ms":1700000000500}
#   {"op":"remove","id":7}
#
#   - create: the file `<id>.stage` holds the bytes of the name `name` in the
#     directory `dir` (a key prefix without its last `/`), made at `ms`
#     (milliseconds since the Unix epoch);
#   - rename: the name changed to `name`, a `.part` name, in the same
#     directory;
#   - commit: the bytes were put upstream as `<dir>/<name>` at `ms`; the
#     staged file is gone and the name is shown, with that digest and size,
#     until the committed TTL;
#   - remove: the name is gone (aborted, swept or no longer shown).
#
# The members are written in that order, with no space, strings escaped as
# serde_json escapes them, which is what the Rust release writes. A reader
# ignores members it does not know, and skips a line it cannot read (an `op`
# it does not know, a member missing, twice or of another type, or the torn
# last line of a process that stopped while it wrote), so a later release adds
# members and operations without a version. The appends are not synced: the
# journal serves a restart of the process, and the first sweep ten minutes
# after a start removes the staged files that have no entry. A rewrite writes
# `journal.new`, synced, and renames it over `journal`.
# =============================================================================

from std.collections import Optional

from json import JsonValue, parse_json_bytes, write_json_string, write_u64_dec
from libc.at_calls import OpenFlags, at_cwd, openat, renameat
from libc.fd_calls import fdatasync
from libc.fd_write_all import write_all_fd
from libc.owned_fd import OwnedFd
from libc.path_calls import FileKind, lstat
from libc.posix_io import fsync_dir

comptime FILE: StaticString = "journal"
"""The name of the journal in the stage directory."""
comptime NEW_FILE: StaticString = "journal.new"
"""The name of a journal being rewritten."""


struct Record(Copyable, Equatable, Movable, Writable):
    """One line of the journal. The members an operation does not have are
    empty."""

    var op: Int
    var id: UInt64
    var dir: String
    var name: String
    var ms: UInt64
    var sha256: String
    var size: UInt64

    comptime CREATE = 0
    comptime RENAME = 1
    comptime COMMIT = 2
    comptime REMOVE = 3

    def __init__(
        out self,
        op: Int,
        id: UInt64,
        var dir: String = String(),
        var name: String = String(),
        ms: UInt64 = 0,
        var sha256: String = String(),
        size: UInt64 = 0,
    ):
        self.op = op
        self.id = id
        self.dir = dir^
        self.name = name^
        self.ms = ms
        self.sha256 = sha256^
        self.size = size

    @staticmethod
    def create(id: UInt64, dir: String, name: String, ms: UInt64) -> Record:
        """The staged file `id` was made as `name` in `dir` at `ms`."""
        return Record(Record.CREATE, id, dir=dir, name=name, ms=ms)

    @staticmethod
    def rename(id: UInt64, name: String) -> Record:
        """The staged file `id` has the `.part` name `name`."""
        return Record(Record.RENAME, id, name=name)

    @staticmethod
    def commit(id: UInt64, name: String, sha256: String, size: UInt64, ms: UInt64) -> Record:
        """The staged file `id` was put upstream as `name` at `ms`."""
        return Record(Record.COMMIT, id, name=name, ms=ms, sha256=sha256, size=size)

    @staticmethod
    def remove(id: UInt64) -> Record:
        """The name of `id` is gone."""
        return Record(Record.REMOVE, id)

    def __eq__(self, other: Record) -> Bool:
        return (
            self.op == other.op
            and self.id == other.id
            and self.dir == other.dir
            and self.name == other.name
            and self.ms == other.ms
            and self.sha256 == other.sha256
            and self.size == other.size
        )

    def __ne__(self, other: Record) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """The record's line, without its newline."""
        var line = encode(self)
        _ = line.pop()
        writer.write(String(unsafe_from_utf8=Span(line)))


def _put_text(mut out: List[UInt8], text: String):
    out.extend(text.as_bytes())


def encode(record: Record) -> List[UInt8]:
    """The line of `record`, with its newline: the Rust release's bytes."""
    var out = List[UInt8]()
    if record.op == Record.CREATE:
        _put_text(out, '{"op":"create","id":')
    elif record.op == Record.RENAME:
        _put_text(out, '{"op":"rename","id":')
    elif record.op == Record.COMMIT:
        _put_text(out, '{"op":"commit","id":')
    else:
        _put_text(out, '{"op":"remove","id":')
    write_u64_dec(out, record.id)
    if record.op == Record.CREATE:
        _put_text(out, ',"dir":')
        write_json_string(out, record.dir)
    if record.op != Record.REMOVE:
        _put_text(out, ',"name":')
        write_json_string(out, record.name)
    if record.op == Record.COMMIT:
        _put_text(out, ',"sha256":')
        write_json_string(out, record.sha256)
        _put_text(out, ',"size":')
        write_u64_dec(out, record.size)
    if record.op == Record.CREATE or record.op == Record.COMMIT:
        _put_text(out, ',"ms":')
        write_u64_dec(out, record.ms)
    out.append(UInt8(ord("}")))
    out.append(UInt8(ord("\n")))
    return out^


def _once(value: JsonValue, key: String) raises -> JsonValue:
    """The member `key` of `value`, which must be there exactly once."""
    var seen = 0
    for i in range(value.num_members()):
        if value.key_at(i) == key:
            seen += 1
    if seen != 1:
        raise Error(String("the member ", key, " is there ", seen, " times"))
    return value.get(key)


def _text(value: JsonValue, key: String) raises -> String:
    var member = _once(value, key)
    if not member.is_string():
        raise Error(String("the member ", key, " is not a string"))
    return member.as_string()


def _u64(value: JsonValue, key: String) raises -> UInt64:
    var member = _once(value, key)
    if not member.is_integral_number():
        raise Error(String("the member ", key, " is not an integer"))
    return member.as_uint64()


def _record_of(line: List[UInt8]) -> Optional[Record]:
    """The record of one line, if it reads as one."""
    try:
        var value = parse_json_bytes(line)
        if not value.is_object():
            return None
        var op = _text(value, "op")
        var id = _u64(value, "id")
        if op == "create":
            return Optional(Record.create(id, _text(value, "dir"), _text(value, "name"), _u64(value, "ms")))
        if op == "rename":
            return Optional(Record.rename(id, _text(value, "name")))
        if op == "commit":
            return Optional(
                Record.commit(
                    id,
                    _text(value, "name"),
                    _text(value, "sha256"),
                    _u64(value, "size"),
                    _u64(value, "ms"),
                )
            )
        if op == "remove":
            return Optional(Record.remove(id))
        return None
    except:
        return None


@fieldwise_init
struct Decoded(Copyable, Movable):
    """What a journal says: its records, in order, and the lines skipped."""

    var records: List[Record]
    var skipped: UInt64


def decode(text: Span[UInt8, _]) -> Decoded:
    """The records of the journal bytes `text`, in order, and the number of
    lines that did not read; empty lines are neither."""
    var records = List[Record]()
    var skipped = UInt64(0)
    var start = 0
    while start < len(text):
        var end = start
        while end < len(text) and text[end] != 10:
            end += 1
        if end > start:
            var line = List[UInt8](capacity=end - start)
            for i in range(start, end):
                line.append(text[i])
            var record = _record_of(line)
            if record:
                records.append(record.value().copy())
            else:
                skipped += 1
        start = end + 1
    return Decoded(records^, skipped)


def _encoded(records: List[Record]) -> List[UInt8]:
    var bytes = List[UInt8]()
    for record in records:
        bytes.extend(encode(record))
    return bytes^


def sync_dir(dir: String) raises:
    """Syncs the directory `dir`, so that a rename in it stands after a
    crash."""
    fsync_dir(dir)


struct Journal(Movable):
    """The journal file a store appends to."""

    var _dir: String
    var _fd: OwnedFd
    var _lines: UInt64

    def __init__(out self, var dir: String, var fd: OwnedFd, lines: UInt64):
        self._dir = dir^
        self._fd = fd^
        self._lines = lines

    @staticmethod
    def read(dir: String) raises -> List[UInt8]:
        """The bytes of the journal of `dir`; none if there is no journal.
        Raises what the read said when it is there and cannot be read."""
        var path = String(dir, "/", FILE)
        var found = lstat(path)
        if not found:
            return List[UInt8]()
        if found.value().kind != FileKind.REGULAR:
            raise Error(String(path, ": the put journal is not a regular file"))
        with open(path, "r") as file:
            return file.read_bytes()

    @staticmethod
    def rewrite(dir: String, records: List[Record]) raises -> Journal:
        """Writes `records` as the whole journal of `dir`: to `journal.new`,
        synced, renamed over `journal`, and the directory synced. Gives the
        journal, open to append."""
        var journal = Journal.begin_rewrite(dir, records)
        journal.finish_rewrite(List[Record]())
        sync_dir(dir)
        return journal^

    @staticmethod
    def begin_rewrite(dir: String, records: List[Record]) raises -> Journal:
        """Writes `records` to `journal.new` of `dir`, synced, and gives it,
        open to append: the journal `finish_rewrite` puts in place of
        `journal`. Nothing of `journal` changes until then."""
        var path = String(dir, "/", NEW_FILE)
        var fd: OwnedFd
        try:
            fd = openat(at_cwd(), path, OpenFlags.WRITE_ONLY | OpenFlags.CREATE | OpenFlags.TRUNCATE, 0o600)
        except e:
            raise Error(String(e))
        var bytes = _encoded(records)
        _ = write_all_fd(fd.raw(), Span(bytes), String("the put journal ", path))
        fdatasync(fd.raw())
        return Journal(dir, fd^, UInt64(len(records)))

    def finish_rewrite(mut self, records: List[Record]) raises:
        """Appends `records` to the journal `begin_rewrite` began and renames
        its file over `journal`; `journal` is the one before if this raises.
        The directory is not synced: the caller does (`sync_dir`)."""
        for record in records:
            self.append(record)
        try:
            renameat(at_cwd(), String(self._dir, "/", NEW_FILE), at_cwd(), String(self._dir, "/", FILE))
        except e:
            raise Error(String(e))

    def append(mut self, record: Record) raises:
        """Appends `record`, in one write."""
        var line = encode(record)
        _ = write_all_fd(self._fd.raw(), Span(line), String("the put journal of ", self._dir))
        self._lines += 1

    def lines(self) -> UInt64:
        """The lines in the file."""
        return self._lines
