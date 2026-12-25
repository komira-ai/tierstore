# =============================================================================
# journal_format.mojo: the bytes of an entry's journal (`<hash>.jnl`) and
# snapshot (`<hash>.meta`), as the Rust release writes and reads them
# (crates/tierstore-journal/src/format.rs; golden bytes in
# crates/tierstore-journal/tests/format.rs). Every integer is little-endian;
# every header, record and snapshot carries a CRC-32C, so a torn or flipped
# byte is detected, never read as another answer.
#
# Journal: a 48-byte header, then 16-byte records appended in order.
#
#   header  0..8   magic `TSJOURNL`
#           8..10  version, 1
#           10..12 flags: bit 0 = the boot id is known; other bits written
#                  0, ignored when read
#           12..16 reserved, written 0, ignored when read
#           16..24 epoch: the snapshot epoch this journal follows
#           24..40 boot id of the boot that started the journal (zeros when
#                  unknown)
#           40..44 reserved, written 0, ignored when read
#           44..48 CRC-32C of bytes 0..44
#
#   record  0      kind: 1 = ADD, 2 = PUNCH
#           1..4   reserved, written 0, ignored when read
#           4..8   first cell of the run
#           8..12  cell count of the run, at least 1
#           12..16 CRC-32C of the journal's epoch (8 bytes) then bytes 0..12
#
# A record's CRC is seeded with the epoch, so a record left from an earlier
# epoch (a truncate that did not reach the disk before a power loss) fails
# its CRC under the new header and ends the replay as a torn append does.
#
# Snapshot: one record, replaced whole by rename.
#
#   0..8    magic `TSSNAPSH`         8..10  version, 1
#   10..12  flags (bit 0: boot id known; others ignored)
#   12..16  ext_len: bytes of the extension area, written 0, skipped when
#           read
#   16..24  epoch                    24..40 boot id (zeros when unknown)
#   40..48  pack size in bytes       48..56 last use, ms of the injected clock
#   56..60  cell count (the size in 1 MiB cells, rounded up)
#   60      root kind: 1 = digest (`pack_root`), 2 = ETag (generation)
#   61..64  reserved, written 0, ignored when read
#   64..96  root: the 32-byte digest, or the 16-byte generation then 16 zeros
#   96..100 key length               100..  key, UTF-8
#   then    `present` bitmap, one bit per cell, LSB of byte 0 first
#   then    `recheck` bitmap
#   then    extension area of `ext_len` bytes
#   last 4  CRC-32C of every byte before it
#
# Change is additive only: a later release may define a flag bit, a reserved
# byte, a record kind or bytes of the snapshot's extension area, and keeps
# version 1. This release reads a record kind it does not know as the end of
# what it can trust (`JournalImage.unknown`).
#
# Every error raised here starts with `FormatError:`, then the Rust release's
# text of the same error.
# =============================================================================

from hashing import crc32c, crc32c_append

from .boot_id import BootId
from .cell_set import CellRun, CellSet
from .cells import CELL_SHIFT, MAX_CELLS
from .pack_id import PackId, PackRoot

comptime JOURNAL_MAGIC = "TSJOURNL"
comptime SNAPSHOT_MAGIC = "TSSNAPSH"
comptime FORMAT_VERSION = UInt16(1)
comptime HEADER_LEN: Int = 48
comptime RECORD_LEN: Int = 16
comptime FLAG_BOOT_KNOWN = UInt16(1)
comptime SNAPSHOT_FIXED_LEN: Int = 100
comptime _ROOT_DIGEST = UInt8(1)
comptime _ROOT_ETAG = UInt8(2)
comptime _HEADER_WHAT = "journal header"
comptime _SNAPSHOT_WHAT = "snapshot"


# -----------------------------------------------------------------------------
# Little-endian fields.
# -----------------------------------------------------------------------------


def _put_u16(mut b: List[UInt8], at: Int, v: UInt16):
    b[at] = UInt8(v & 0xFF)
    b[at + 1] = UInt8(v >> 8)


def _put_u32(mut b: List[UInt8], at: Int, v: UInt32):
    for i in range(4):
        b[at + i] = UInt8((v >> UInt32(8 * i)) & 0xFF)


def _put_u64(mut b: List[UInt8], at: Int, v: UInt64):
    for i in range(8):
        b[at + i] = UInt8((v >> UInt64(8 * i)) & 0xFF)


def _push_u32(mut b: List[UInt8], v: UInt32):
    for i in range(4):
        b.append(UInt8((v >> UInt32(8 * i)) & 0xFF))


def _u16_at(b: Span[UInt8, _], at: Int) -> UInt16:
    return UInt16(b[at]) | (UInt16(b[at + 1]) << 8)


def _u32_at(b: Span[UInt8, _], at: Int) -> UInt32:
    var v = UInt32(0)
    for i in range(4):
        v |= UInt32(b[at + i]) << UInt32(8 * i)
    return v


def _u64_at(b: Span[UInt8, _], at: Int) -> UInt64:
    var v = UInt64(0)
    for i in range(8):
        v |= UInt64(b[at + i]) << UInt64(8 * i)
    return v


def _put_text(mut b: List[UInt8], at: Int, text: String):
    var bytes = text.as_bytes()
    for i in range(len(bytes)):
        b[at + i] = bytes[i]


def _format_error(what: String, problem: String) -> Error:
    return Error(String("FormatError: ", what, ": ", problem))


def _check_magic_version(what: String, b: Span[UInt8, _], magic: String) raises:
    var m = magic.as_bytes()
    for i in range(8):
        if b[i] != m[i]:
            raise _format_error(what, "bad magic")
    var version = _u16_at(b, 8)
    if version != FORMAT_VERSION:
        raise _format_error(what, String("version ", version, ", this release reads ", FORMAT_VERSION))


def _put_boot(mut b: List[UInt8], boot: Optional[BootId]):
    """Writes the flags (bytes 10..12) and the boot id (bytes 24..40)."""
    if boot:
        _put_u16(b, 10, FLAG_BOOT_KNOWN)
        var id = boot.value().bytes()
        for i in range(16):
            b[24 + i] = id[i]


def _boot_of(b: Span[UInt8, _]) raises -> Optional[BootId]:
    """The boot id of bytes 24..40 when flag bit 0 of bytes 10..12 says it
    is known."""
    if _u16_at(b, 10) & FLAG_BOOT_KNOWN == 0:
        return None
    var id = List[UInt8]()
    for i in range(16):
        id.append(b[24 + i])
    return BootId.of(id)


def _same_boot_field(a: Optional[BootId], b: Optional[BootId]) -> Bool:
    if not a and not b:
        return True
    if not a or not b:
        return False
    return a.value() == b.value()


# -----------------------------------------------------------------------------
# The journal.
# -----------------------------------------------------------------------------


@fieldwise_init
struct JournalHeader(Copyable, Equatable, Movable):
    """A journal's header."""

    # The snapshot epoch the journal follows.
    var epoch: UInt64
    # The boot that started the journal; none when it was not known.
    var boot: Optional[BootId]

    def encode(self) -> List[UInt8]:
        """The 48 bytes of the header."""
        var b = List[UInt8](length=HEADER_LEN, fill=UInt8(0))
        _put_text(b, 0, JOURNAL_MAGIC)
        _put_u16(b, 8, FORMAT_VERSION)
        _put_boot(b, self.boot)
        _put_u64(b, 16, self.epoch)
        var crc = crc32c(Span(b)[0:44])
        _put_u32(b, 44, crc)
        return b^

    @staticmethod
    def decode(bytes: Span[UInt8, _]) raises -> JournalHeader:
        """The header at the start of `bytes`."""
        if len(bytes) < HEADER_LEN:
            raise _format_error(_HEADER_WHAT, String(len(bytes), " bytes, at least ", HEADER_LEN, " needed"))
        _check_magic_version(_HEADER_WHAT, bytes, JOURNAL_MAGIC)
        if crc32c(bytes[0:44]) != _u32_at(bytes, 44):
            raise _format_error(_HEADER_WHAT, "crc mismatch")
        return JournalHeader(_u64_at(bytes, 16), _boot_of(bytes))

    def __eq__(self, other: JournalHeader) -> Bool:
        return self.epoch == other.epoch and _same_boot_field(self.boot, other.boot)

    def __ne__(self, other: JournalHeader) -> Bool:
        return not self == other


struct RecordKind(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What a record says happened to its run."""

    var _byte: UInt8

    # The run's bytes are durable and its cells `present`.
    comptime ADD = RecordKind(byte=UInt8(1))
    # The run's bytes are released (written before the punch).
    comptime PUNCH = RecordKind(byte=UInt8(2))

    def __init__(out self, *, byte: UInt8):
        self._byte = byte

    def byte(self) -> UInt8:
        """The kind's byte."""
        return self._byte

    def __eq__(self, other: RecordKind) -> Bool:
        return self._byte == other._byte

    def __ne__(self, other: RecordKind) -> Bool:
        return self._byte != other._byte

    def write_to[W: Writer](self, mut writer: W):
        """`ADD` or `PUNCH`."""
        if self == RecordKind.ADD:
            writer.write("ADD")
        else:
            writer.write("PUNCH")


def _record_crc(epoch: UInt64, body: Span[UInt8, _]) -> UInt32:
    var seed = List[UInt8](length=8, fill=UInt8(0))
    _put_u64(seed, 0, epoch)
    return crc32c_append(crc32c(Span(seed)), body)


@fieldwise_init
struct Record(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A journal record."""

    var kind: RecordKind
    var run: CellRun

    def encode(self, epoch: UInt64) -> List[UInt8]:
        """The 16 bytes of the record in a journal of `epoch`."""
        var b = List[UInt8](length=RECORD_LEN, fill=UInt8(0))
        b[0] = self.kind.byte()
        _put_u32(b, 4, self.run.first)
        _put_u32(b, 8, self.run.count)
        var crc = _record_crc(epoch, Span(b)[0:12])
        _put_u32(b, 12, crc)
        return b^

    def __eq__(self, other: Record) -> Bool:
        return self.kind == other.kind and self.run == other.run

    def __ne__(self, other: Record) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`ADD 1+2`."""
        writer.write(self.kind, " ", self.run)


struct Slot(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """What one 16-byte slot of a journal holds: a record of this release
    (`Slot.record`), a record whose CRC matches but whose kind this release
    does not know or whose run is empty (`Slot.unknown`), or no record of
    this epoch: torn, flipped or of an earlier epoch (`Slot.INVALID`)."""

    var _variant: UInt8
    var _record: Record
    var _kind: UInt8

    comptime INVALID = Slot(variant=UInt8(0), record=Record(RecordKind.ADD, CellRun(0, 0)), kind=UInt8(0))

    def __init__(out self, *, variant: UInt8, record: Record, kind: UInt8):
        self._variant = variant
        self._record = record
        self._kind = kind

    @staticmethod
    def record(r: Record) -> Slot:
        """A record of this release."""
        return Slot(variant=UInt8(1), record=r, kind=r.kind.byte())

    @staticmethod
    def unknown(kind: UInt8) -> Slot:
        """A record this release cannot read, of kind byte `kind`."""
        return Slot(variant=UInt8(2), record=Record(RecordKind.ADD, CellRun(0, 0)), kind=kind)

    def is_record(self) -> Bool:
        """Whether the slot holds a record of this release."""
        return self._variant == 1

    def the_record(self) -> Record:
        """The record (only when `is_record()`)."""
        return self._record

    def unknown_kind(self) -> Optional[UInt8]:
        """The kind byte of a record this release cannot read."""
        if self._variant == 2:
            return self._kind
        return None

    def __eq__(self, other: Slot) -> Bool:
        if self._variant != other._variant:
            return False
        if self._variant == 1:
            return self._record == other._record
        if self._variant == 2:
            return self._kind == other._kind
        return True

    def __ne__(self, other: Slot) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`record ADD 1+2`, `unknown kind 3` or `invalid`."""
        if self._variant == 1:
            writer.write("record ", self._record)
        elif self._variant == 2:
            writer.write("unknown kind ", self._kind)
        else:
            writer.write("invalid")


def decode_record(epoch: UInt64, b: Span[UInt8, _]) -> Slot:
    """What the 16 bytes `b` of a journal of `epoch` hold (bytes of another
    length are no record)."""
    if len(b) != RECORD_LEN:
        return Slot.INVALID
    if _record_crc(epoch, b[0:12]) != _u32_at(b, 12):
        return Slot.INVALID
    var run = CellRun(_u32_at(b, 4), _u32_at(b, 8))
    var kind: RecordKind
    if b[0] == RecordKind.ADD.byte():
        kind = RecordKind.ADD
    elif b[0] == RecordKind.PUNCH.byte():
        kind = RecordKind.PUNCH
    else:
        return Slot.unknown(b[0])
    if run.count == 0:
        return Slot.unknown(b[0])
    return Slot.record(Record(kind, run))


struct JournalImage(Copyable, Movable):
    """A journal file read whole: its header and the records up to the first
    slot that is not one."""

    # The header, or none when it is missing, torn or flipped; then
    # `header_error` says why.
    var header: Optional[JournalHeader]
    var header_error: String
    # The records in order, up to the first slot that is not a record of
    # this release.
    var records: List[Record]
    # The kind byte of the first record this release cannot read, if the
    # replay stopped at one.
    var unknown: Optional[UInt8]
    # The bytes of the header and the records read: where the next record
    # goes.
    var valid_len: UInt64
    # The bytes after `valid_len`: a torn append, or records of an earlier
    # epoch.
    var tail_len: UInt64

    def __init__(out self, *, var header: Optional[JournalHeader], var header_error: String, total: Int):
        self.header = header^
        self.header_error = header_error^
        self.records = List[Record]()
        self.unknown = None
        self.valid_len = 0
        self.tail_len = UInt64(total)

    @staticmethod
    def decode(bytes: Span[UInt8, _]) -> JournalImage:
        """The image of the journal `bytes`."""
        var header: Optional[JournalHeader] = None
        var why = String()
        try:
            header = JournalHeader.decode(bytes)
        except e:
            why = String(e)
        if not header:
            return JournalImage(header=None, header_error=why^, total=len(bytes))
        var epoch = header.value().epoch
        var image = JournalImage(header=header^, header_error=String(), total=len(bytes))
        var at = HEADER_LEN
        while at + RECORD_LEN <= len(bytes):
            var slot = decode_record(epoch, bytes[at : at + RECORD_LEN])
            if not slot.is_record():
                image.unknown = slot.unknown_kind()
                break
            image.records.append(slot.the_record())
            at += RECORD_LEN
        image.valid_len = UInt64(at)
        image.tail_len = UInt64(len(bytes) - at)
        return image^


# -----------------------------------------------------------------------------
# The snapshot.
# -----------------------------------------------------------------------------


def journal_cells(size: UInt64) -> Optional[UInt32]:
    """The 1 MiB cells of a pack of `size` bytes, or none past UInt32.MAX."""
    var whole = size >> UInt64(CELL_SHIFT)
    if size & ((UInt64(1) << UInt64(CELL_SHIFT)) - 1) != 0:
        whole += 1
    if whole > MAX_CELLS:
        return None
    return UInt32(whole)


struct Snapshot(Copyable, Equatable, Movable):
    """An entry's snapshot."""

    # One more at every fold; the journal that follows carries it.
    var epoch: UInt64
    # The boot that wrote it.
    var boot: Optional[BootId]
    var pack: PackId
    # The pack's size in bytes.
    var size: UInt64
    # The entry's last use, in milliseconds of the injected clock.
    var last_use: UInt64
    # Cells committed and trusted in `boot`.
    var present: CellSet
    # Cells whose bytes are on disk but must be re-hashed before they are
    # served.
    var recheck: CellSet

    def __init__(
        out self,
        *,
        epoch: UInt64,
        boot: Optional[BootId],
        var pack: PackId,
        size: UInt64,
        last_use: UInt64,
        var present: CellSet,
        var recheck: CellSet,
    ):
        self.epoch = epoch
        self.boot = boot
        self.pack = pack^
        self.size = size
        self.last_use = last_use
        self.present = present^
        self.recheck = recheck^

    def encode(self) -> List[UInt8]:
        """The bytes of the snapshot. The two bitmaps are of the pack's cell
        count, as the journal makes them."""
        var key = self.pack.key.as_bytes()
        var b = List[UInt8](length=SNAPSHOT_FIXED_LEN, fill=UInt8(0))
        _put_text(b, 0, SNAPSHOT_MAGIC)
        _put_u16(b, 8, FORMAT_VERSION)
        _put_boot(b, self.boot)
        _put_u64(b, 16, self.epoch)
        _put_u64(b, 40, self.size)
        _put_u64(b, 48, self.last_use)
        _put_u32(b, 56, self.present.cell_count())
        var root = self.pack.root.bytes()
        if self.pack.root.is_etag():
            b[60] = _ROOT_ETAG
        else:
            b[60] = _ROOT_DIGEST
        for i in range(len(root)):
            b[64 + i] = root[i]
        _put_u32(b, 96, UInt32(len(key)))
        for i in range(len(key)):
            b.append(key[i])
        var present = self.present.bits()
        var recheck = self.recheck.bits()
        b.extend(Span(present))
        b.extend(Span(recheck))
        var crc = crc32c(Span(b))
        _push_u32(b, crc)
        return b^

    @staticmethod
    def decode(bytes: Span[UInt8, _]) raises -> Snapshot:
        """The snapshot `bytes` hold."""
        if len(bytes) < SNAPSHOT_FIXED_LEN + 4:
            raise _format_error(
                _SNAPSHOT_WHAT, String(len(bytes), " bytes, at least ", SNAPSHOT_FIXED_LEN + 4, " needed")
            )
        _check_magic_version(_SNAPSHOT_WHAT, bytes, SNAPSHOT_MAGIC)
        var body_len = len(bytes) - 4
        var body = bytes[0:body_len]
        if crc32c(body) != _u32_at(bytes, body_len):
            raise _format_error(_SNAPSHOT_WHAT, "crc mismatch")
        var size = _u64_at(body, 40)
        var cells = _u32_at(body, 56)
        var expected = journal_cells(size)
        if not expected or expected.value() != cells:
            raise _format_error(_SNAPSHOT_WHAT, "cell count is not the size's")
        var root_kind = body[60]
        var root_bytes = List[UInt8]()
        var root_len = 0
        if root_kind == _ROOT_DIGEST:
            root_len = 32
        elif root_kind == _ROOT_ETAG:
            root_len = 16
        else:
            raise _format_error(_SNAPSHOT_WHAT, String("root kind ", root_kind))
        for i in range(root_len):
            root_bytes.append(body[64 + i])
        var key_len = UInt64(_u32_at(body, 96))
        var ext_len = UInt64(_u32_at(body, 12))
        var map = UInt64(CellSet.bytes_for(cells))
        # Each term is below 2^33, so the sum cannot wrap.
        if UInt64(SNAPSHOT_FIXED_LEN) + key_len + 2 * map + ext_len != UInt64(body_len):
            raise _format_error(_SNAPSHOT_WHAT, "lengths do not add up to the snapshot's")
        var key_end = SNAPSHOT_FIXED_LEN + Int(key_len)
        var key_bytes = body[SNAPSHOT_FIXED_LEN:key_end]
        if not _valid_utf8(key_bytes):
            raise _format_error(_SNAPSHOT_WHAT, "key is not UTF-8")
        var present = CellSet.from_bits(cells, body[key_end : key_end + Int(map)])
        if not present:
            raise _format_error(_SNAPSHOT_WHAT, "present bitmap sets a bit past the pack")
        var recheck = CellSet.from_bits(cells, body[key_end + Int(map) : key_end + 2 * Int(map)])
        if not recheck:
            raise _format_error(_SNAPSHOT_WHAT, "recheck bitmap sets a bit past the pack")
        var root: PackRoot
        if root_kind == _ROOT_DIGEST:
            root = PackRoot.digest(root_bytes^)
        else:
            root = PackRoot.etag(root_bytes^)
        var key = String(unsafe_from_utf8=key_bytes)
        return Snapshot(
            epoch=_u64_at(body, 16),
            boot=_boot_of(body),
            pack=PackId(key^, root^),
            size=size,
            last_use=_u64_at(body, 48),
            present=present.take(),
            recheck=recheck.take(),
        )

    def __eq__(self, other: Snapshot) -> Bool:
        return (
            self.epoch == other.epoch
            and _same_boot_field(self.boot, other.boot)
            and self.pack == other.pack
            and self.size == other.size
            and self.last_use == other.last_use
            and self.present == other.present
            and self.recheck == other.recheck
        )

    def __ne__(self, other: Snapshot) -> Bool:
        return not self == other


def _valid_utf8(b: Span[UInt8, _]) -> Bool:
    """Whether `b` is UTF-8 as Rust's `str::from_utf8` reads it: no overlong
    form, no surrogate, nothing past U+10FFFF."""
    var i = 0
    var n = len(b)
    while i < n:
        var c = b[i]
        if c < 0x80:
            i += 1
            continue
        var need = 0
        var low = UInt8(0x80)
        var high = UInt8(0xBF)
        if c >= 0xC2 and c <= 0xDF:
            need = 1
        elif c == 0xE0:
            need = 2
            low = 0xA0
        elif c == 0xED:
            need = 2
            high = 0x9F
        elif c >= 0xE1 and c <= 0xEF:
            need = 2
        elif c == 0xF0:
            need = 3
            low = 0x90
        elif c == 0xF4:
            need = 3
            high = 0x8F
        elif c >= 0xF1 and c <= 0xF3:
            need = 3
        else:
            return False
        if i + need >= n:
            return False
        if b[i + 1] < low or b[i + 1] > high:
            return False
        for k in range(2, need + 1):
            if b[i + k] < 0x80 or b[i + k] > 0xBF:
                return False
        i += need + 1
    return True
