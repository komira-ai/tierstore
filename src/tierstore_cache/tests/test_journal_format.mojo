# =============================================================================
# test_journal_format.mojo: the journal and snapshot byte formats.
#
# Ports the header, record, journal image, snapshot, error text and cell
# count tests of crates/tierstore-journal/tests/format.rs. The encodings are
# asserted whole, byte for byte, against literal hex strings computed apart
# from the code under test with an independent CRC-32C, and field by field
# at the documented offsets; the checks of a decode are asserted by exact
# error text.
#
# Catches: a field written at another offset or in another byte order
# (golden bytes); a torn or flipped byte of a header, a record or a snapshot
# read as a value (every byte flipped is refused); a record of an earlier
# epoch read under a new header; an unknown record kind or an empty run read
# as a record; a later release's flag bits, reserved bytes or snapshot
# extension refused (they are additive and ignored); a bitmap with a bit past
# the pack accepted; a check of a decode made in another order or worded
# another way; a pack of another number of cells than one per MiB rounded up.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_cache import (
    BootId,
    CellRun,
    CellSet,
    FORMAT_VERSION,
    HEADER_LEN,
    JOURNAL_MAGIC,
    JournalHeader,
    JournalImage,
    PackId,
    PackRoot,
    RECORD_LEN,
    Record,
    RecordKind,
    SNAPSHOT_FIXED_LEN,
    SNAPSHOT_MAGIC,
    Slot,
    Snapshot,
    decode_record,
    journal_cells,
)

comptime GOLD_HEADER_BOOT = "54534a4f55524e4c010001000000000008070605040302015a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a000000006195c76f"
comptime GOLD_HEADER_NONE_3 = "54534a4f55524e4c0100000000000000030000000000000000000000000000000000000000000000000000007bf51a20"
comptime GOLD_HEADER_NONE_4 = "54534a4f55524e4c010000000000000004000000000000000000000000000000000000000000000000000000e4df4640"
comptime GOLD_RECORD_PUNCH_A0B_3_E7 = "020000000b0a00000300000024969b3f"
comptime GOLD_RECORD_ADD_0_2_E4 = "0100000000000000020000007b7fdcef"
comptime GOLD_RECORD_PUNCH_1_1_E4 = "02000000010000000100000035f75097"
comptime GOLD_SNAP_DIGEST = "5453534e41505348010001000000000009000000000000005a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a0000a0000000000040e20100000000000a000000010000000303030303030303030303030303030303030303030303030303030303030303040000006b2fc3bc03021000ff1ab10e"
comptime GOLD_SNAP_ETAG = "5453534e41505348010001000000000009000000000000005a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a0000a0000000000040e20100000000000a00000002000000cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd00000000000000000000000000000000040000006b2fc3bc03021000cea70a7d"
comptime GOLD_SNAP_DIGEST_NOBOOT = "5453534e4150534801000000000000000900000000000000000000000000000000000000000000000000a0000000000040e20100000000000a000000010000000303030303030303030303030303030303030303030303030303030303030303040000006b2fc3bc030210006ece5abf"


# --- byte helpers ------------------------------------------------------------


def _nibble(c: UInt8) -> Int:
    if c >= UInt8(0x61):
        return Int(c) - 0x61 + 10
    return Int(c) - 0x30


def _hex(text: String) -> List[UInt8]:
    """The bytes a lowercase hex string spells."""
    var chars = text.as_bytes()
    var out = List[UInt8]()
    var i = 0
    while i + 1 < len(chars):
        out.append(UInt8(_nibble(chars[i]) * 16 + _nibble(chars[i + 1])))
        i += 2
    return out^


def _text(text: String) -> List[UInt8]:
    var chars = text.as_bytes()
    var out = List[UInt8]()
    for i in range(len(chars)):
        out.append(chars[i])
    return out^


def _le(value: UInt64, width: Int) -> List[UInt8]:
    var out = List[UInt8]()
    for i in range(width):
        out.append(UInt8((value >> UInt64(8 * i)) & UInt64(0xFF)))
    return out^


def _filled(length: Int, byte: UInt8) -> List[UInt8]:
    return List[UInt8](length=length, fill=byte)


def _slice(b: List[UInt8], lo: Int, hi: Int) -> List[UInt8]:
    var out = List[UInt8]()
    for i in range(lo, hi):
        out.append(b[i])
    return out^


def _concat(a: List[UInt8], b: List[UInt8]) -> List[UInt8]:
    var out = List[UInt8]()
    for i in range(len(a)):
        out.append(a[i])
    for i in range(len(b)):
        out.append(b[i])
    return out^


def _put(mut b: List[UInt8], offset: Int, bytes: List[UInt8]):
    for i in range(len(bytes)):
        b[offset + i] = bytes[i]


def _assert_bytes(got: List[UInt8], want: List[UInt8], what: String) raises:
    assert_equal(len(got), len(want), String(what, ": length"))
    for i in range(len(want)):
        assert_equal(got[i], want[i], String(what, ": byte ", i))


def _assert_at(b: List[UInt8], offset: Int, want: List[UInt8], what: String) raises:
    """Asserts that `b` holds `want` at `offset`."""
    assert_true(offset + len(want) <= len(b), String(what, ": past the end"))
    for i in range(len(want)):
        assert_equal(b[offset + i], want[i], String(what, ": byte ", offset + i))


def _crc_append(crc: UInt32, data: List[UInt8], begin: Int, end: Int) -> UInt32:
    """CRC-32C of `data[begin:end]` continued from the finished `crc`."""
    var c = crc ^ UInt32(0xFFFFFFFF)
    for i in range(begin, end):
        c = c ^ UInt32(data[i])
        for _ in range(8):
            if (c & UInt32(1)) == UInt32(1):
                c = (c >> UInt32(1)) ^ UInt32(0x82F63B78)
            else:
                c = c >> UInt32(1)
    return c ^ UInt32(0xFFFFFFFF)


def _crc(data: List[UInt8], begin: Int, end: Int) -> UInt32:
    return _crc_append(UInt32(0), data, begin, end)


def _recrc(var b: List[UInt8]) -> List[UInt8]:
    """Writes the CRC of a snapshot's bytes into its last four bytes."""
    var n = len(b) - 4
    var sum = _le(UInt64(_crc(b, 0, n)), 4)
    _put(b, n, sum)
    return b^


def _with_crc(epoch: UInt64, var b: List[UInt8]) -> List[UInt8]:
    """Writes a record's CRC, seeded with the epoch, into its last four bytes."""
    var seed = _crc(_le(epoch, 8), 0, 8)
    var sum = _le(UInt64(_crc_append(seed, b, 0, 12)), 4)
    _put(b, 12, sum)
    return b^


# --- fixtures ----------------------------------------------------------------


def _boot() -> Optional[BootId]:
    return Optional[BootId](BootId.filled(UInt8(0x5a)))


def _no_boot() -> Optional[BootId]:
    return None


def _header(epoch: UInt64, boot: Optional[BootId]) -> JournalHeader:
    return JournalHeader(epoch=epoch, boot=boot)


def _run(first: UInt32, count: UInt32) -> CellRun:
    return CellRun(first, count)


def _add(first: UInt32, count: UInt32) -> Record:
    return Record(RecordKind.ADD, _run(first, count))


def _punch(first: UInt32, count: UInt32) -> Record:
    return Record(RecordKind.PUNCH, _run(first, count))


def _digest_root() raises -> PackRoot:
    return PackRoot.digest(_filled(32, UInt8(3)))


def _etag_root() raises -> PackRoot:
    return PackRoot.etag(_filled(16, UInt8(0xcd)))


def _snapshot(var root: PackRoot, boot: Optional[BootId]) raises -> Snapshot:
    """The Rust test's snapshot: epoch 9, key "k/ü", 10 MiB, last use 123456,
    present {0, 1, 9} and recheck {4} of 10 cells."""
    var present = CellSet(UInt32(10))
    present.insert(UInt32(0))
    present.insert(UInt32(1))
    present.insert(UInt32(9))
    var recheck = CellSet(UInt32(10))
    recheck.insert(UInt32(4))
    return Snapshot(
        epoch=UInt64(9),
        boot=boot,
        pack=PackId(String("k/ü"), root^),
        size=UInt64(10) << UInt64(20),
        last_use=UInt64(123456),
        present=present^,
        recheck=recheck^,
    )


def _header_error(b: List[UInt8]) -> String:
    try:
        _ = JournalHeader.decode(Span(b))
    except e:
        return String(e)
    return String("decoded")


def _snapshot_error(b: List[UInt8]) -> String:
    try:
        _ = Snapshot.decode(Span(b))
    except e:
        return String(e)
    return String("decoded")


def _assert_snapshot_error(b: List[UInt8], want: String, what: String) raises:
    assert_equal(_snapshot_error(b), want, what)


def _journal_cells_is(size: UInt64, want: UInt32) raises:
    var got = journal_cells(size)
    assert_true(Bool(got), String("journal_cells(", size, ") is None"))
    assert_equal(got.value(), want, String("journal_cells(", size, ")"))


# --- headers -----------------------------------------------------------------


def test_the_test_crc_is_crc_32c() raises:
    """The CRC the tests use to re-seal changed bytes is CRC-32C: it gives the
    standard check value of the nine digits."""
    var digits = _text("123456789")
    assert_equal(_crc(digits, 0, 9), UInt32(0xE3069283), "CRC-32C check value")


def test_the_format_constants_are_the_documented_ones() raises:
    """The magics, the version and the fixed lengths are the documented ones."""
    assert_equal(String(JOURNAL_MAGIC), "TSJOURNL", "journal magic")
    assert_equal(String(SNAPSHOT_MAGIC), "TSSNAPSH", "snapshot magic")
    assert_equal(FORMAT_VERSION, UInt16(1), "format version")
    assert_equal(HEADER_LEN, 48, "header length")
    assert_equal(RECORD_LEN, 16, "record length")
    assert_equal(SNAPSHOT_FIXED_LEN, 100, "snapshot fixed length")


def test_a_journal_header_has_the_documented_bytes_and_round_trips() raises:
    """A header encodes to the golden bytes, field by field at the documented
    offsets, with the boot id known or not, and decodes back to itself."""
    var h = _header(UInt64(0x0102030405060708), _boot())
    var b = h.encode()
    _assert_bytes(b, _hex(GOLD_HEADER_BOOT), "header with a boot id")
    _assert_at(b, 0, _text("TSJOURNL"), "magic")
    _assert_at(b, 8, _hex("0100"), "version")
    _assert_at(b, 10, _hex("0100"), "flags: boot known")
    _assert_at(b, 12, _filled(4, UInt8(0)), "reserved after the flags")
    _assert_at(b, 16, _hex("0807060504030201"), "epoch")
    _assert_at(b, 24, _filled(16, UInt8(0x5a)), "boot id")
    _assert_at(b, 40, _filled(4, UInt8(0)), "reserved before the crc")
    _assert_at(b, 44, _le(UInt64(_crc(b, 0, 44)), 4), "crc of the first 44 bytes")
    assert_true(JournalHeader.decode(Span(b)) == h, "header with a boot id round trips")

    var none = _header(UInt64(3), _no_boot())
    var nb = none.encode()
    _assert_bytes(nb, _hex(GOLD_HEADER_NONE_3), "header without a boot id")
    _assert_at(nb, 10, _hex("0000"), "flags: boot unknown")
    _assert_at(nb, 24, _filled(16, UInt8(0)), "boot id of an unknown boot")
    var back = JournalHeader.decode(Span(nb))
    assert_false(Bool(back.boot), "the unknown boot stays unknown")
    assert_true(back == none, "header without a boot id round trips")


def test_every_flipped_byte_of_a_journal_header_is_refused_and_a_short_one_too() raises:
    """Flipping any one byte of a header refuses it, and a header of 47 bytes,
    one with another magic and one with another version are each refused with
    their own text."""
    var b = _header(UInt64(5), _boot()).encode()
    for i in range(HEADER_LEN):
        var c = b.copy()
        c[i] = c[i] ^ UInt8(0x10)
        assert_true(_header_error(c) != "decoded", String("flipped header byte ", i, " was read"))
    assert_equal(
        _header_error(_slice(b, 0, 47)),
        "FormatError: journal header: 47 bytes, at least 48 needed",
        "short header",
    )
    var magic = b.copy()
    magic[0] = UInt8(ord("X"))
    assert_equal(_header_error(magic), "FormatError: journal header: bad magic", "bad magic")
    var version = b.copy()
    version[8] = UInt8(2)
    assert_equal(
        _header_error(version),
        "FormatError: journal header: version 2, this release reads 1",
        "version 2",
    )
    var crc = b.copy()
    crc[44] = crc[44] ^ UInt8(1)
    assert_equal(_header_error(crc), "FormatError: journal header: crc mismatch", "crc")


def test_a_later_releases_flag_bits_and_reserved_bytes_are_ignored() raises:
    """A header whose undefined flag bit and reserved bytes are set, with its
    crc made again, is read as the same header."""
    var b = _header(UInt64(5), _boot()).encode()
    b[11] = UInt8(0x80)
    b[12] = UInt8(7)
    b[41] = UInt8(7)
    var sum = _le(UInt64(_crc(b, 0, 44)), 4)
    _put(b, 44, sum)
    assert_true(
        JournalHeader.decode(Span(b)) == _header(UInt64(5), _boot()),
        "header with a later release's bits",
    )


# --- records -----------------------------------------------------------------


def test_a_record_has_the_documented_bytes_and_its_crc_is_seeded_with_the_epoch() raises:
    """A record encodes to the golden bytes, field by field, with a crc seeded
    by its epoch: it is read under that epoch and is invalid under another
    one, and flipping any byte of it makes it invalid."""
    var r = _punch(UInt32(0x0a0b), UInt32(3))
    var b = r.encode(UInt64(7))
    assert_equal(len(b), RECORD_LEN, "record length")
    _assert_bytes(b, _hex(GOLD_RECORD_PUNCH_A0B_3_E7), "punch record of epoch 7")
    assert_equal(b[0], UInt8(2), "kind byte of a punch")
    _assert_at(b, 1, _filled(3, UInt8(0)), "reserved")
    _assert_at(b, 4, _hex("0b0a0000"), "first cell")
    _assert_at(b, 8, _hex("03000000"), "cell count")
    var seed = _crc(_le(UInt64(7), 8), 0, 8)
    _assert_at(b, 12, _le(UInt64(_crc_append(seed, b, 0, 12)), 4), "crc seeded with the epoch")
    assert_true(decode_record(UInt64(7), Span(b)) == Slot.record(r), "record under its own epoch")
    assert_true(decode_record(UInt64(8), Span(b)) == Slot.INVALID, "a record of another epoch")
    assert_equal(RecordKind.ADD.byte(), UInt8(1), "kind byte of an add")
    assert_equal(RecordKind.PUNCH.byte(), UInt8(2), "kind byte of a punch")
    for i in range(RECORD_LEN):
        var c = b.copy()
        c[i] = c[i] ^ UInt8(1)
        assert_true(decode_record(UInt64(7), Span(c)) == Slot.INVALID, String("flipped record byte ", i, " was read"))
    var cut = _slice(b, 0, 15)
    assert_true(decode_record(UInt64(7), Span(cut)) == Slot.INVALID, "a record of 15 bytes")


def test_the_records_of_the_image_tests_have_the_golden_bytes() raises:
    """The add of cells 0+2 and the punch of cell 1+1 under epoch 4 encode to
    the golden bytes."""
    _assert_bytes(_add(UInt32(0), UInt32(2)).encode(UInt64(4)), _hex(GOLD_RECORD_ADD_0_2_E4), "add 0+2, epoch 4")
    _assert_bytes(_punch(UInt32(1), UInt32(1)).encode(UInt64(4)), _hex(GOLD_RECORD_PUNCH_1_1_E4), "punch 1+1, epoch 4")


def test_an_unknown_kind_or_an_empty_run_is_not_a_record() raises:
    """A record of kind 3 is an unknown slot of kind 3, an empty run is an
    unknown slot of the record's own kind, and a reserved byte set by a later
    release leaves the record as it was."""
    var kind = _add(UInt32(1), UInt32(1)).encode(UInt64(0))
    kind[0] = UInt8(3)
    var kind_sealed = _with_crc(UInt64(0), kind^)
    assert_true(decode_record(UInt64(0), Span(kind_sealed)) == Slot.unknown(UInt8(3)), "kind 3")

    var empty = _add(UInt32(1), UInt32(1)).encode(UInt64(0))
    empty[8] = UInt8(0)
    var empty_sealed = _with_crc(UInt64(0), empty^)
    assert_true(decode_record(UInt64(0), Span(empty_sealed)) == Slot.unknown(UInt8(1)), "empty run")

    var reserved = _add(UInt32(1), UInt32(1)).encode(UInt64(0))
    reserved[2] = UInt8(9)
    var reserved_sealed = _with_crc(UInt64(0), reserved^)
    assert_true(
        decode_record(UInt64(0), Span(reserved_sealed)) == Slot.record(_add(UInt32(1), UInt32(1))),
        "reserved byte set",
    )


# --- journal images ----------------------------------------------------------


def _assert_no_header(bytes: List[UInt8], error_tail: String, what: String) raises:
    var img = JournalImage.decode(Span(bytes))
    assert_false(Bool(img.header), String(what, ": header read"))
    assert_true(img.header_error.endswith(error_tail), String(what, ": header error is ", img.header_error))
    assert_equal(len(img.records), 0, String(what, ": records"))
    assert_equal(img.valid_len, UInt64(0), String(what, ": valid length"))
    assert_equal(img.tail_len, UInt64(len(bytes)), String(what, ": tail length"))


def test_a_journal_image_reads_records_up_to_a_torn_stale_or_unknown_slot() raises:
    """An image holds the records up to the first torn, stale or unknown slot,
    reports where the valid part ends and how long the tail is, and an image
    without a valid header holds no record and is all tail."""
    var h = _header(UInt64(4), _no_boot()).encode()
    _assert_bytes(h, _hex(GOLD_HEADER_NONE_4), "header of epoch 4")
    var add = _add(UInt32(0), UInt32(2))
    var punch = _punch(UInt32(1), UInt32(1))
    var good = _concat(_concat(h, add.encode(UInt64(4))), punch.encode(UInt64(4)))
    var img = JournalImage.decode(Span(good))
    assert_true(Bool(img.header), "good image: header read")
    assert_true(img.header.value() == _header(UInt64(4), _no_boot()), "good image: header")
    assert_equal(len(img.records), 2, "good image: records")
    assert_true(img.records[0] == add, "good image: first record")
    assert_true(img.records[1] == punch, "good image: second record")
    assert_equal(img.valid_len, UInt64(80), "good image: valid length")
    assert_equal(img.tail_len, UInt64(0), "good image: tail length")
    assert_false(Bool(img.unknown), "good image: no unknown kind")

    var torn = _concat(good, _hex("010203"))
    var t = JournalImage.decode(Span(torn))
    assert_equal(len(t.records), 2, "torn image: records")
    assert_equal(t.valid_len, UInt64(80), "torn image: valid length")
    assert_equal(t.tail_len, UInt64(3), "torn image: tail length")

    var stale = _concat(_concat(h, add.encode(UInt64(3))), punch.encode(UInt64(4)))
    var s = JournalImage.decode(Span(stale))
    assert_equal(len(s.records), 0, "stale image: a stale slot ends the replay, whatever follows")
    assert_equal(s.valid_len, UInt64(48), "stale image: valid length")
    assert_equal(s.tail_len, UInt64(32), "stale image: tail length")

    var odd = add.encode(UInt64(4))
    odd[0] = UInt8(0xee)
    var with_unknown = _concat(_concat(h, add.encode(UInt64(4))), _with_crc(UInt64(4), odd^))
    var u = JournalImage.decode(Span(with_unknown))
    assert_equal(len(u.records), 1, "unknown image: records")
    assert_true(Bool(u.unknown), "unknown image: unknown kind reported")
    assert_equal(u.unknown.value(), UInt8(0xee), "unknown image: kind")
    assert_equal(u.valid_len, UInt64(64), "unknown image: valid length")

    _assert_no_header(List[UInt8](), "journal header: 0 bytes, at least 48 needed", "empty image")
    _assert_no_header(_text("nope"), "journal header: 4 bytes, at least 48 needed", "image of 4 bytes")


# --- snapshots ---------------------------------------------------------------


def test_a_snapshot_has_the_documented_bytes_and_round_trips_with_either_root() raises:
    """A snapshot of either root kind, with or without a boot id, encodes to
    the golden bytes, field by field at the documented offsets, and decodes
    back to itself."""
    var s = _snapshot(_digest_root(), _boot())
    var b = s.encode()
    _assert_bytes(b, _hex(GOLD_SNAP_DIGEST), "snapshot with a digest root")
    _assert_at(b, 0, _text("TSSNAPSH"), "magic")
    _assert_at(b, 8, _hex("0100"), "version")
    _assert_at(b, 10, _hex("0100"), "flags: boot known")
    _assert_at(b, 12, _filled(4, UInt8(0)), "no extension")
    _assert_at(b, 16, _le(UInt64(9), 8), "epoch")
    _assert_at(b, 24, _filled(16, UInt8(0x5a)), "boot id")
    _assert_at(b, 40, _le(UInt64(10) << UInt64(20), 8), "size")
    _assert_at(b, 48, _le(UInt64(123456), 8), "last use")
    _assert_at(b, 56, _le(UInt64(10), 4), "cell count")
    assert_equal(b[60], UInt8(1), "root kind of a digest")
    _assert_at(b, 64, _filled(32, UInt8(3)), "digest")
    _assert_at(b, 96, _le(UInt64(4), 4), "key length")
    _assert_at(b, 100, _hex("6b2fc3bc"), "key")
    _assert_at(b, 104, _hex("0302"), "present bitmap: cells 0, 1, 9")
    _assert_at(b, 106, _hex("1000"), "recheck bitmap: cell 4")
    assert_equal(len(b), 112, "snapshot length")
    _assert_at(b, 108, _le(UInt64(_crc(b, 0, 108)), 4), "crc")
    assert_true(Snapshot.decode(Span(b)) == s, "digest snapshot round trips")

    var etag = _snapshot(_etag_root(), _boot())
    var eb = etag.encode()
    _assert_bytes(eb, _hex(GOLD_SNAP_ETAG), "snapshot with an etag root")
    assert_equal(eb[60], UInt8(2), "root kind of an etag")
    _assert_at(eb, 64, _filled(16, UInt8(0xcd)), "etag")
    _assert_at(eb, 80, _filled(16, UInt8(0)), "etag padding")
    assert_true(Snapshot.decode(Span(eb)) == etag, "etag snapshot round trips")

    var unknown_boot = _snapshot(_digest_root(), _no_boot())
    var ub = unknown_boot.encode()
    _assert_bytes(ub, _hex(GOLD_SNAP_DIGEST_NOBOOT), "snapshot without a boot id")
    var back = Snapshot.decode(Span(ub))
    assert_false(Bool(back.boot), "the unknown boot stays unknown")
    assert_true(back == unknown_boot, "snapshot without a boot id round trips")


def test_every_flipped_byte_of_a_snapshot_is_refused() raises:
    """Flipping any one byte of a snapshot refuses it, and a snapshot one byte
    short of the least length is refused with its length."""
    var b = _snapshot(_digest_root(), _boot()).encode()
    for i in range(len(b)):
        var c = b.copy()
        c[i] = c[i] ^ UInt8(0x04)
        assert_true(_snapshot_error(c) != "decoded", String("flipped snapshot byte ", i, " was read"))
    assert_equal(
        _snapshot_error(_slice(b, 0, 103)),
        "FormatError: snapshot: 103 bytes, at least 104 needed",
        "short snapshot",
    )


def test_a_snapshot_whose_fields_disagree_is_refused_even_with_a_good_crc() raises:
    """Each field a decode checks, changed with the crc made again, is refused
    with the text of its own check."""
    var b = _snapshot(_digest_root(), _boot()).encode()
    var magic = b.copy()
    magic[1] = UInt8(ord("X"))
    _assert_snapshot_error(_recrc(magic^), "FormatError: snapshot: bad magic", "magic")

    var version = b.copy()
    version[9] = UInt8(1)
    _assert_snapshot_error(_recrc(version^), "FormatError: snapshot: version 257, this release reads 1", "version")

    var cells = b.copy()
    cells[56] = UInt8(11)
    _assert_snapshot_error(_recrc(cells^), "FormatError: snapshot: cell count is not the size's", "cell count")

    var root = b.copy()
    root[60] = UInt8(3)
    _assert_snapshot_error(_recrc(root^), "FormatError: snapshot: root kind 3", "root kind")

    var key_len = b.copy()
    key_len[96] = UInt8(200)
    _assert_snapshot_error(
        _recrc(key_len^), "FormatError: snapshot: lengths do not add up to the snapshot's", "key length"
    )

    var huge = b.copy()
    _put(huge, 96, _le(UInt64(0xFFFFFFFF), 4))
    _put(huge, 12, _le(UInt64(0xFFFFFFFF), 4))
    assert_true(_snapshot_error(_recrc(huge^)).startswith("FormatError: snapshot: "), "key and extension lengths of 4 GiB")

    var utf8 = b.copy()
    utf8[101] = UInt8(0xff)
    _assert_snapshot_error(_recrc(utf8^), "FormatError: snapshot: key is not UTF-8", "key bytes")

    # Bit 10 of a 10-cell pack is past the pack.
    var present = b.copy()
    present[105] = present[105] | UInt8(0b100)
    _assert_snapshot_error(
        _recrc(present^), "FormatError: snapshot: present bitmap sets a bit past the pack", "present bitmap"
    )

    var recheck = b.copy()
    recheck[107] = recheck[107] | UInt8(0x80)
    _assert_snapshot_error(
        _recrc(recheck^), "FormatError: snapshot: recheck bitmap sets a bit past the pack", "recheck bitmap"
    )


def test_a_snapshot_with_a_later_releases_extension_and_flag_bits_is_read() raises:
    """A snapshot with an extension of 7 bytes, an undefined flag bit and a
    reserved byte set, its crc made again, is read as the same snapshot."""
    var s = _snapshot(_digest_root(), _boot())
    var b = _slice(s.encode(), 0, 108)
    b = _concat(b, _text("future!"))
    _put(b, 12, _le(UInt64(7), 4))
    b[11] = b[11] | UInt8(0x40)
    b[61] = UInt8(5)
    b = _concat(b, _filled(4, UInt8(0)))
    var sealed = _recrc(b^)
    assert_true(Snapshot.decode(Span(sealed)) == s, "snapshot with a later release's extension")


def test_a_snapshot_with_a_wrong_crc_is_refused_by_text() raises:
    """A snapshot whose crc is wrong, and nothing else, is refused as a crc
    mismatch."""
    var b = _snapshot(_digest_root(), _boot()).encode()
    b[111] = b[111] ^ UInt8(1)
    _assert_snapshot_error(b, "FormatError: snapshot: crc mismatch", "crc")


# --- error texts -------------------------------------------------------------


def test_errors_name_the_format_and_the_problem() raises:
    """Each kind of refusal names its format and its problem, with the numbers
    it saw."""
    var b = _snapshot(_digest_root(), _boot()).encode()
    _assert_snapshot_error(_slice(b, 0, 3), "FormatError: snapshot: 3 bytes, at least 104 needed", "short")
    assert_equal(
        _header_error(_text("TSXXXXXX")),
        "FormatError: journal header: 8 bytes, at least 48 needed",
        "short header",
    )
    var magic = _header(UInt64(1), _no_boot()).encode()
    magic[3] = UInt8(0)
    assert_equal(_header_error(magic), "FormatError: journal header: bad magic", "journal header magic")
    var version = b.copy()
    version[8] = UInt8(9)
    version[9] = UInt8(0)
    _assert_snapshot_error(_recrc(version^), "FormatError: snapshot: version 9, this release reads 1", "version")
    var crc = b.copy()
    crc[100] = crc[100] ^ UInt8(1)
    _assert_snapshot_error(crc, "FormatError: snapshot: crc mismatch", "crc")
    var root = b.copy()
    root[60] = UInt8(4)
    _assert_snapshot_error(_recrc(root^), "FormatError: snapshot: root kind 4", "root kind")


# --- cell count --------------------------------------------------------------


def test_a_pack_has_one_cell_per_mib_rounded_up() raises:
    """A size of 0 has no cell, one byte has one, a whole MiB has one, a byte
    more has two, the largest count is 2^32 - 1 cells, and a byte past it has
    none (a pack too large)."""
    _journal_cells_is(UInt64(0), UInt32(0))
    _journal_cells_is(UInt64(1), UInt32(1))
    _journal_cells_is(UInt64(1) << UInt64(20), UInt32(1))
    _journal_cells_is((UInt64(1) << UInt64(20)) + UInt64(1), UInt32(2))
    var largest = UInt64(0xFFFFFFFF) << UInt64(20)
    _journal_cells_is(largest, UInt32(0xFFFFFFFF))
    assert_false(Bool(journal_cells(largest + UInt64(1))), "a byte past the largest pack has a cell count")


def main() raises:
    test_the_test_crc_is_crc_32c()
    test_the_format_constants_are_the_documented_ones()
    test_a_journal_header_has_the_documented_bytes_and_round_trips()
    test_every_flipped_byte_of_a_journal_header_is_refused_and_a_short_one_too()
    test_a_later_releases_flag_bits_and_reserved_bytes_are_ignored()
    test_a_record_has_the_documented_bytes_and_its_crc_is_seeded_with_the_epoch()
    test_the_records_of_the_image_tests_have_the_golden_bytes()
    test_an_unknown_kind_or_an_empty_run_is_not_a_record()
    test_a_journal_image_reads_records_up_to_a_torn_stale_or_unknown_slot()
    test_a_snapshot_has_the_documented_bytes_and_round_trips_with_either_root()
    test_every_flipped_byte_of_a_snapshot_is_refused()
    test_a_snapshot_whose_fields_disagree_is_refused_even_with_a_good_crc()
    test_a_snapshot_with_a_later_releases_extension_and_flag_bits_is_read()
    test_a_snapshot_with_a_wrong_crc_is_refused_by_text()
    test_errors_name_the_format_and_the_problem()
    test_a_pack_has_one_cell_per_mib_rounded_up()
    print("test_journal_format: PASS")
