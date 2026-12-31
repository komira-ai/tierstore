# =============================================================================
# test_record_fixtures.mojo: the hook record, held to the Rust release's
# stored-format fixtures (the Rust release's
# crates/tierstore/tests/stored_formats/hook_records.rs).
#
# The fixtures are komira-ai/tierstore's, each at
# crates/tierstore/tests/stored_formats/fixtures/ and read at that path in the
# repository: both releases are held to the same bytes.
#   hook_record_single.json
#     (SHA-256 29405493196f6ae3ed21aca14b41ba3f4c151ccd4e9bbaa522fbc1ffe10d197e)
#   hook_record_systemd.json
#     (SHA-256 bd7a74ac16bf8c2d5fa237b26060b0cdcd6f010c703c14f1debe3b6e591caea2)
#   hook_record_systemd_fs.json
#     (SHA-256 17b53e8e69f12189c78ba83574b59152515287bf964d272c7344e880fb1d8b6b)
#   hook_record_systemd_newer.json
#     (SHA-256 97d7999ed59b3a3f10c2993f5a0484a7b5b5bb0a39064512d9ed73a2821a9680)
#   hook_record_systemd_reload.json
#     (SHA-256 003d3b2fef8ee6fb83ac2f0be36470cf15dfa582056c66a6cfd1ed3b0415a458)
#   hook_record_systemd_rest.json
#     (SHA-256 48e83781e36f4d5c9ea7bd79634bd2d3709e4c287639eb2fef3c58b2440e1871)
#   hook_record_systemd_switch.json
#     (SHA-256 02cac6509cf7b9a4660aea298c14c451787af6db728e5b4c534862a0844c9783)
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from crypto import hex_lower_array_32, sha256

from tierstore_hook.ports import Instance
from tierstore_hook.record import Marker, Mode, ListCap, Record, RecordError, Reload, SCHEMA

comptime FIXTURES = "crates/tierstore/tests/stored_formats/fixtures/"


def _fixture(name: String) raises -> List[UInt8]:
    var bytes: List[UInt8]
    with open(String(FIXTURES, name), "r") as file:
        bytes = file.read_bytes()
    assert_true(len(bytes) > 0, String("the fixture is empty: ", name))
    return bytes^


def _text_of(bytes: List[UInt8]) -> String:
    return String(unsafe_from_utf8=Span(bytes))


def _bytes_of(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def _decoded(bytes: List[UInt8]) raises -> Record:
    try:
        return Record.decode(Span(bytes))
    except e:
        raise Error(String("the record does not decode: ", e))


def _checks(record: Record) raises:
    try:
        record.check()
    except e:
        raise Error(String("the record breaks a rule: ", e))


def _swapped(record: Record) -> Record:
    return record.with_marker(Marker.SWAPPED)


def _single() -> Record:
    """The record of the release before: an update in flight, no instance letters, no mode."""
    var record = _swapped(Record(updating=True))
    record.from_release = String("/usr/local/tierstore/releases/a")
    record.to = String("/usr/local/tierstore/releases/b")
    record.version = String("0.4.0")
    return record^


def _systemd() -> Record:
    """The record of the systemd arm: an update in flight, `a` serving, `b` next, by hand-over."""
    var record = _swapped(Record(updating=True))
    record.from_release = String("/var/lib/hostkeeper/packages/tierstore/0.4.0")
    record.to = String("/var/lib/hostkeeper/packages/tierstore/0.5.0")
    record.version = String("0.5.0+0123456789ab")
    record.live = Instance.A
    record.next = Instance.B
    record.mode = Mode.HANDOVER
    return record^


def _systemd_fs() -> Record:
    var record = _systemd()
    record.fs_live = Instance.A
    record.fs_next = Instance.B
    return record^


def _systemd_switch() -> Record:
    var record = _systemd()
    record.fs_live = Instance.A
    record.fs_switch = True
    return record^


def _systemd_reload() -> Record:
    var record = _swapped(Record(updating=True))
    record.live = Instance.A
    record.to = String("/var/lib/hostkeeper/packages/tierstore-config/1.1.0")
    record.version = String("0.5.0+0123456789ab")
    record.reload = Reload(False, ListCap(536870912, 1 << 30, "/run/tierstore-fs/control.sock", String("4b5a6978")))
    return record^


def _same_bytes(got: List[UInt8], fixture: String) raises:
    assert_equal(_text_of(got), _text_of(_fixture(fixture)))


def _without_reload(text: String) raises -> String:
    var start = text.find('  "reload": {\n').or_else(-1)
    var close = text.find("\n  },\n", start).or_else(-1)
    assert_true(start >= 0 and close > start, "the fixture has a reload block")
    return String(text[byte=0:start], text[byte = close + 6 :])


def test_the_fixtures_are_the_bytes_named() raises:
    """Each of the seven fixtures has the SHA-256 this file names for it.
    Catches: a fixture changed in place, which would hold both releases to new
    bytes unseen."""
    var names = List[String]()
    var hashes = List[String]()
    names.append("hook_record_single.json")
    hashes.append("29405493196f6ae3ed21aca14b41ba3f4c151ccd4e9bbaa522fbc1ffe10d197e")
    names.append("hook_record_systemd.json")
    hashes.append("bd7a74ac16bf8c2d5fa237b26060b0cdcd6f010c703c14f1debe3b6e591caea2")
    names.append("hook_record_systemd_fs.json")
    hashes.append("17b53e8e69f12189c78ba83574b59152515287bf964d272c7344e880fb1d8b6b")
    names.append("hook_record_systemd_newer.json")
    hashes.append("97d7999ed59b3a3f10c2993f5a0484a7b5b5bb0a39064512d9ed73a2821a9680")
    names.append("hook_record_systemd_reload.json")
    hashes.append("003d3b2fef8ee6fb83ac2f0be36470cf15dfa582056c66a6cfd1ed3b0415a458")
    names.append("hook_record_systemd_rest.json")
    hashes.append("48e83781e36f4d5c9ea7bd79634bd2d3709e4c287639eb2fef3c58b2440e1871")
    names.append("hook_record_systemd_switch.json")
    hashes.append("02cac6509cf7b9a4660aea298c14c451787af6db728e5b4c534862a0844c9783")
    for i in range(len(names)):
        var bytes = _fixture(names[i])
        assert_equal(hex_lower_array_32(sha256(Span(bytes))), hashes[i], names[i])


def test_the_record_of_the_release_before_reads_and_is_written_as_the_fixture() raises:
    """The record as the release before wrote it (no `live`, `next` or `mode`)
    reads as its value with those three absent, and is written back as the
    fixture, byte for byte, and passes the check. Catches: a launchd-arm
    record that differs from the previous release's single-instance record."""
    assert_equal(_decoded(_fixture("hook_record_single.json")), _single())
    _same_bytes(_single().encode(), "hook_record_single.json")
    _checks(_single())


def test_the_systemd_record_fixture_reads_and_is_written_as_the_fixture() raises:
    """The record of the systemd arm with an update in flight reads as its
    value and is written as the fixture: pretty JSON, the keys in order, a
    newline at the end. Catches: a renamed or removed key, or a word of `mode`
    or of an instance that changed."""
    assert_equal(_decoded(_fixture("hook_record_systemd.json")), _systemd())
    _same_bytes(_systemd().encode(), "hook_record_systemd.json")
    _checks(_systemd())


def test_the_fs_record_fixture_reads_and_is_written_as_the_fixture() raises:
    """The record of a node with an fs process reads as its value and is
    written as the fixture, with `fs_live` and `fs_next` among the keys in
    order and the schema still 1; the fixture without those keys reads with
    both absent. Catches: a renamed or removed fs key, and a raised schema,
    which the previous release's hook would refuse."""
    assert_equal(_decoded(_fixture("hook_record_systemd_fs.json")), _systemd_fs())
    _same_bytes(_systemd_fs().encode(), "hook_record_systemd_fs.json")
    _checks(_systemd_fs())
    var without = _decoded(_fixture("hook_record_systemd.json"))
    assert_false(Bool(without.fs_live))
    assert_false(Bool(without.fs_next))
    assert_equal(without.schema, SCHEMA)


def test_a_record_with_fs_live_still_decodes() raises:
    """A record that names `fs_live` and `fs_next`, as an earlier release wrote
    it for the two-process layout, still decodes field for field and holds to
    its rules: this release only reads those keys. Catches: a decoder that
    drops or refuses a key it no longer writes, which a node that has not left
    the earlier layout would meet as an unreadable record."""
    var record = _decoded(_fixture("hook_record_systemd_fs.json"))
    assert_equal(record.fs_live.value().letter(), "a")
    assert_equal(record.fs_next.value().letter(), "b")
    assert_false(record.fs_switch)
    assert_equal(record.live.value().letter(), "a")
    assert_equal(record.next.value().letter(), "b")
    assert_true(record.mode.value() == Mode.HANDOVER)
    assert_true(record.updating)
    assert_equal(len(record.markers), 1)
    assert_true(record.has(Marker.SWAPPED))
    assert_equal(record.version.value(), "0.5.0+0123456789ab")
    _checks(record)


def test_the_switch_record_fixture_reads_and_is_written_as_the_fixture() raises:
    """The record of the switch to one process reads as its value and is
    written as the fixture, with `fs_switch` among the keys in order; the
    fixtures of records without it read as not switched; and the same record
    without the key is the record of an ordinary update. Catches: a renamed or
    removed key, a key written when it is not set (which would change every
    record), and a raised schema."""
    assert_equal(_decoded(_fixture("hook_record_systemd_switch.json")), _systemd_switch())
    _same_bytes(_systemd_switch().encode(), "hook_record_systemd_switch.json")
    _checks(_systemd_switch())
    var others = List[String]()
    others.append("hook_record_single.json")
    others.append("hook_record_systemd.json")
    others.append("hook_record_systemd_fs.json")
    for name in others:
        assert_false(_decoded(_fixture(name)).fs_switch, name)
    var text = _text_of(_fixture("hook_record_systemd_switch.json"))
    var without = text.replace('  "fs_switch": true,\n', "")
    assert_true(without != text)
    assert_false(_decoded(_bytes_of(without)).fs_switch)


def test_the_reload_record_fixture_reads_and_is_written_as_the_fixture() raises:
    """The record of a change applied in place reads as its value and is
    written as the fixture, with `reload` among the keys in order; the fixtures
    of records without it read as none; and the fixture with the key taken out,
    which is what a hook that does not know the key reads of it, is the same
    record with no reload. Catches: a renamed or removed key, a key written
    when it is not set, and a raised schema."""
    assert_equal(_decoded(_fixture("hook_record_systemd_reload.json")), _systemd_reload())
    _same_bytes(_systemd_reload().encode(), "hook_record_systemd_reload.json")
    _checks(_systemd_reload())
    var others = List[String]()
    others.append("hook_record_single.json")
    others.append("hook_record_systemd.json")
    others.append("hook_record_systemd_fs.json")
    others.append("hook_record_systemd_switch.json")
    others.append("hook_record_systemd_rest.json")
    for name in others:
        assert_false(Bool(_decoded(_fixture(name)).reload), name)
    var stripped = _without_reload(_text_of(_fixture("hook_record_systemd_reload.json")))
    var expected = _systemd_reload()
    expected.reload = None
    assert_equal(_decoded(_bytes_of(stripped)), expected)


def test_the_record_fixture_of_a_host_at_rest_is_the_idle_record_both_ways() raises:
    """The record of a systemd host at rest reads as `Record.idle` of the live
    instance, and `Record.idle` is written as the fixture, with the keys it has
    nothing to say for left out. Catches: an idle record written with `null`
    keys, or read as an update in flight."""
    assert_equal(_decoded(_fixture("hook_record_systemd_rest.json")), Record.idle(Optional(Instance.B)))
    _same_bytes(Record.idle(Optional(Instance.B)).encode(), "hook_record_systemd_rest.json")


def test_the_record_ignores_a_key_added_later() raises:
    """A key this hook does not know is ignored, so that a later hook may add
    an optional one and this one still reads the record. Catches: an unknown
    key refused, which would strand a node whose record a newer hook wrote."""
    var names = List[String]()
    var wants = List[Record]()
    names.append("hook_record_single.json")
    wants.append(_single())
    names.append("hook_record_systemd.json")
    wants.append(_systemd())
    names.append("hook_record_systemd_fs.json")
    wants.append(_systemd_fs())
    for i in range(len(names)):
        var text = _text_of(_fixture(names[i]))
        var added = text.replace('"kind"', '"added_later": 1,\n  "kind"')
        assert_true(added != text, names[i])
        assert_equal(_decoded(_bytes_of(added)), wants[i], names[i])


def test_a_record_of_a_raised_schema_with_a_new_key_reads_as_newer() raises:
    """The fixture of a newer hook (schema 2 and a key this hook does not
    know) is refused as NEWER with the schema it has, not as corrupt: the hook
    leaves a record it cannot understand alone. Catches: a newer record read
    as a record, or refused as unreadable."""
    var bytes = _fixture("hook_record_systemd_newer.json")
    var refusal = RecordError.corrupt("not refused")
    try:
        _ = Record.decode(Span(bytes))
    except e:
        refusal = e^
    assert_equal(refusal, RecordError.newer(2))


def main() raises:
    test_the_fixtures_are_the_bytes_named()
    test_the_record_of_the_release_before_reads_and_is_written_as_the_fixture()
    test_the_systemd_record_fixture_reads_and_is_written_as_the_fixture()
    test_the_fs_record_fixture_reads_and_is_written_as_the_fixture()
    test_a_record_with_fs_live_still_decodes()
    test_the_switch_record_fixture_reads_and_is_written_as_the_fixture()
    test_the_reload_record_fixture_reads_and_is_written_as_the_fixture()
    test_the_record_fixture_of_a_host_at_rest_is_the_idle_record_both_ways()
    test_the_record_ignores_a_key_added_later()
    test_a_record_of_a_raised_schema_with_a_new_key_reads_as_newer()
