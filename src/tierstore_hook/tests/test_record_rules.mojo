# =============================================================================
# test_record_rules.mojo: the record's codec, its rules (`check`) and its
# questions (`committed`, `has`, `with_marker`, `is_of`, `commits`,
# `nothing_to_roll_back`, `stale`, `ended_by_force`), ported from the Rust
# release's crates/tierstore/src/server/update_hook/record_tests.rs, with the
# cases the Rust tests leave to serde and to the other modules.
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.args import Step
from tierstore_hook.params import Params
from tierstore_hook.ports import Instance
from tierstore_hook.record import (
    Invalid,
    ListCap,
    Marker,
    Mode,
    RECORD_MAX,
    Record,
    RecordError,
    Reload,
    SCHEMA,
    Stale,
)
from tierstore_hook.report import Reason

comptime NONE = -1
"""The kind of the stand-in that says no refusal was raised."""


def _release(name: String) -> String:
    return String("/var/lib/hostkeeper/packages/tierstore/", name)


def _bytes_of(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def _text_of(bytes: List[UInt8]) -> String:
    return String(unsafe_from_utf8=Span(bytes))


def _updating() -> Record:
    """An update in flight: nothing done yet, `a` serves, `b` is next."""
    return Record(
        updating=True,
        from_release=_release("0.4.0"),
        to=_release("0.5.0"),
        version=String("0.5.0+0123456789ab"),
        live=Instance.A,
        next=Instance.B,
        mode=Mode.HANDOVER,
    )


def _rest() -> Record:
    return Record.idle(Optional(Instance.A))


def _marked(var record: Record, *markers: Marker) -> Record:
    for marker in markers:
        record = record.with_marker(marker)
    return record^


def _all(var record: Record) -> Record:
    return _marked(record^, Marker.SWAPPED, Marker.VERIFIED, Marker.STOPPING)


def _found(record: Record) -> Invalid:
    """The rule the record breaks, or the stand-in of kind `NONE`."""
    try:
        record.check()
        return Invalid(NONE)
    except e:
        return e^


def _refusal(bytes: List[UInt8]) -> RecordError:
    """Why the bytes are refused, or the stand-in of kind `NONE`."""
    try:
        _ = Record.decode(Span(bytes))
        return RecordError(NONE)
    except e:
        return e^


def _decoded(text: String) raises -> Record:
    try:
        return Record.decode(Span(_bytes_of(text)))
    except e:
        raise Error(String("the record does not decode: ", e))


def _text(record: Record) -> String:
    return _text_of(record.encode())


def _without_reload(text: String) raises -> String:
    var start = text.find('  "reload": {\n').or_else(-1)
    var close = text.find("\n  },\n", start).or_else(-1)
    assert_true(start >= 0 and close > start, "the text has a reload block")
    return String(text[byte=0:start], text[byte = close + 6 :])


def _ok() -> Invalid:
    return Invalid(NONE)


def _marks(mark: String, needs: String) -> Invalid:
    return Invalid.marks(mark, needs)


def test_a_record_is_written_as_json_and_reads_back() raises:
    """A record of the systemd arm with an update in flight is written as the
    exact text (keys in order, pretty, a newline at the end) and reads back to
    the same record. Catches: a change of the stored format that the previous
    release's hook, which may read the record after a rollback of the package,
    could not follow."""
    var record = _all(_updating())
    var want = String(
        '{\n  "from": "/var/lib/hostkeeper/packages/tierstore/0.4.0",\n  "kind": "single",\n  "live": "a",\n',
        '  "markers": [\n    "swapped",\n    "verified",\n    "stopping"\n  ],\n',
        '  "mode": "handover",\n  "next": "b",\n  "schema": 1,\n',
        '  "to": "/var/lib/hostkeeper/packages/tierstore/0.5.0",\n  "updating": true,\n',
        '  "version": "0.5.0+0123456789ab"\n}\n',
    )
    assert_equal(_text(record), want)
    assert_equal(_decoded(want), record)


def test_an_absent_optional_key_is_left_out() raises:
    """A record with nothing to say leaves its optional keys out, not as
    `null`, and reads back; a restart `mode` is written and read back. Catches:
    an idle record that differs from the one the previous release wrote."""
    var idle = Record.idle(None)
    var text = _text(idle)
    assert_equal(text, '{\n  "kind": "single",\n  "markers": [],\n  "schema": 1,\n  "updating": false\n}\n')
    assert_equal(_decoded(text), idle)
    var live = _text(Record.idle(Optional(Instance.B)))
    assert_true(live.find('"live": "b"').or_else(-1) >= 0)
    assert_equal(live.find("next").or_else(-1), -1)
    assert_equal(live.find("mode").or_else(-1), -1)
    var restart = _updating()
    restart.mode = Mode.RESTART
    var restart_text = _text(restart)
    assert_true(restart_text.find('"mode": "restart"').or_else(-1) >= 0)
    assert_equal(_decoded(restart_text), restart)


def test_the_markers_and_the_commit_follow_the_record() raises:
    """`committed` holds only with `stopping`, `has` answers per marker,
    `with_marker` sets a marker on a copy and leaves the original alone, keeps
    the markers sorted whatever the order they were set in, and sets one twice
    once; the words of modes and markers are the record's. Catches: a commit
    read from another marker, a marker added to the original, or an unsorted
    list that would encode in another order."""
    var record = Record.idle(None)
    assert_false(record.committed())
    assert_false(record.has(Marker.SWAPPED))
    var swapped = record.with_marker(Marker.SWAPPED)
    assert_true(swapped.has(Marker.SWAPPED))
    assert_false(swapped.has(Marker.VERIFIED))
    assert_false(swapped.committed())
    assert_equal(len(record.markers), 0)
    var committed = swapped.with_marker(Marker.VERIFIED).with_marker(Marker.STOPPING)
    assert_true(committed.committed())
    assert_equal(len(committed.markers), 3)
    var backwards = _marked(Record.idle(None), Marker.STOPPING, Marker.SWAPPED, Marker.VERIFIED, Marker.SWAPPED)
    assert_equal(len(backwards.markers), 3)
    assert_equal(backwards, committed)
    assert_equal(String(backwards.markers[0]), "swapped")
    assert_equal(String(backwards.markers[1]), "verified")
    assert_equal(String(backwards.markers[2]), "stopping")
    assert_equal(Mode.HANDOVER.as_str(), "handover")
    assert_equal(Mode.RESTART.as_str(), "restart")
    assert_equal(Marker.SWAPPED.as_str(), "swapped")
    assert_equal(Marker.VERIFIED.as_str(), "verified")
    assert_equal(Marker.STOPPING.as_str(), "stopping")
    assert_equal(String(Mode.RESTART), "restart")
    assert_equal(record.schema, SCHEMA)


def test_idle_names_only_the_live_instance() raises:
    """`Record.idle` is a record at rest: not updating, no markers, no release
    named, `live` as given. Catches: an idle record that carries an update's
    keys."""
    var idle = Record.idle(Optional(Instance.B))
    assert_false(idle.updating)
    assert_equal(len(idle.markers), 0)
    assert_false(Bool(idle.from_release) or Bool(idle.to) or Bool(idle.version))
    assert_false(Bool(idle.next) or Bool(idle.mode) or Bool(idle.fs_live) or Bool(idle.fs_next) or Bool(idle.reload))
    assert_false(idle.fs_switch)
    assert_equal(idle.live.value().letter(), "b")
    assert_false(Bool(Record.idle(None).live))


def test_a_record_that_is_not_one_is_refused() raises:
    """Each way a stored record is refused, with its words: too big, not JSON,
    no schema, a schema newer or older than the hook's, and a body of the right
    schema with a word or a type the hook does not know. Catches: a record that
    is acted on though the hook cannot read it."""
    var big = List[UInt8]()
    for _ in range(RECORD_MAX + 1):
        big.append(32)
    assert_equal(_refusal(big), RecordError.too_big())
    assert_equal(String(RecordError.too_big()), "the record is larger than 65536 bytes")
    var not_records = List[String]()
    not_records.append("not json")
    not_records.append("{}")
    not_records.append('{"schema":"1"}')
    not_records.append("")
    not_records.append("[]")
    not_records.append("null")
    not_records.append('{"schema":1.0}')
    not_records.append('{"schema":-1}')
    not_records.append('{"schema":4294967296}')
    not_records.append('{"schema":1,"schema":1}')
    for text in not_records:
        var refusal = _refusal(_bytes_of(text))
        assert_equal(refusal.kind, RecordError.CORRUPT, text)
        assert_true(String(refusal).startswith("the record is not readable: "), text)
    var newer = _refusal(_bytes_of('{"schema":2}'))
    assert_equal(newer, RecordError.newer(2))
    assert_equal(String(newer), "the record has schema 2, newer than 1")
    assert_equal(_refusal(_bytes_of('{"schema":4294967295}')), RecordError.newer(4294967295))
    var older = _refusal(_bytes_of('{"schema":0}'))
    assert_equal(older, RecordError.older(0))
    assert_equal(String(older), "the record has schema 0, which this hook never wrote")
    var base = String('{"schema":1,"kind":"single","updating":false,"markers":[]}')
    assert_equal(_refusal(_bytes_of(base)).kind, NONE)
    assert_equal(_decoded(base), Record.idle(None))
    var bad = List[String]()
    bad.append(base.replace("single", "double"))
    bad.append(base.replace('"kind":"single"', '"kind":5'))
    bad.append(base.replace("[]", '["done"]'))
    bad.append(base.replace("[]", '[5]'))
    bad.append(base.replace("[]", '"swapped"'))
    bad.append(base.replace("[]", "null"))
    bad.append(base.replace("false", '"no"'))
    bad.append(base.replace("false", "null"))
    bad.append(base.replace("}", ',"live":"c"}'))
    bad.append(base.replace("}", ',"live":1}'))
    bad.append(base.replace("}", ',"next":1}'))
    bad.append(base.replace("}", ',"fs_live":"x"}'))
    bad.append(base.replace("}", ',"mode":"bounce"}'))
    bad.append(base.replace("}", ',"mode":1}'))
    bad.append(base.replace("}", ',"from":5}'))
    bad.append(base.replace("}", ',"to":true}'))
    bad.append(base.replace("}", ',"version":[]}'))
    bad.append(base.replace("}", ',"fs_switch":null}'))
    bad.append(base.replace("}", ',"fs_switch":"yes"}'))
    bad.append(base.replace("}", ',"live":"a","live":"b"}'))
    bad.append(base.replace('"kind":"single",', ""))
    bad.append(base.replace(',"markers":[]', ""))
    bad.append(base.replace('"schema":1,', ""))
    bad.append(base.replace('"updating":false,', ""))
    for text in bad:
        assert_equal(_refusal(_bytes_of(text)).kind, RecordError.CORRUPT, text)


def test_a_null_or_absent_optional_key_reads_as_none() raises:
    """An optional key given as `null` reads as none, as an absent one does;
    a marker named twice folds into one. Catches: a record the previous release
    wrote with a `null` refused, and a duplicate marker kept twice."""
    var text = String(
        '{"schema":1,"kind":"single","updating":false,"markers":["swapped","swapped"],',
        '"from":null,"to":null,"version":null,"live":null,"next":null,"mode":null,',
        '"fs_live":null,"fs_next":null,"reload":null}',
    )
    var record = _decoded(text)
    assert_equal(len(record.markers), 1)
    assert_true(record.has(Marker.SWAPPED))
    assert_false(Bool(record.from_release) or Bool(record.to) or Bool(record.version))
    assert_false(Bool(record.live) or Bool(record.next) or Bool(record.mode))
    assert_false(Bool(record.fs_live) or Bool(record.fs_next) or Bool(record.reload))
    assert_equal(_found(record), Invalid(Invalid.ORPHAN))


def test_a_key_given_twice_or_of_the_wrong_type_inside_reload_is_refused() raises:
    """Each malformed `reload` is refused as unreadable: not an object, a
    `guard` that is not a bool, a cap that is not an object, a cap without
    `from`, `to` or `control_socket`, a negative, fractional, textual or
    oversized number, a `mount` that is not text, and a key given twice.
    Catches: a reload acted on whose cap the hook could not read."""
    var head = String('{"schema":1,"kind":"single","updating":true,"markers":[],"to":"/r","version":"v","reload":')
    var cap = String('{"from":1,"to":2,"control_socket":"/s"}')
    var bad = List[String]()
    bad.append("5")
    bad.append('{"guard":"x"}')
    bad.append('{"guard":null}')
    bad.append('{"guard":true,"guard":false}')
    bad.append('{"tree_list_ram_bytes":5}')
    bad.append('{"tree_list_ram_bytes":{"to":2,"control_socket":"/s"}}')
    bad.append('{"tree_list_ram_bytes":{"from":1,"control_socket":"/s"}}')
    bad.append('{"tree_list_ram_bytes":{"from":1,"to":2}}')
    bad.append('{"tree_list_ram_bytes":{"from":-1,"to":2,"control_socket":"/s"}}')
    bad.append('{"tree_list_ram_bytes":{"from":1.5,"to":2,"control_socket":"/s"}}')
    bad.append('{"tree_list_ram_bytes":{"from":"1","to":2,"control_socket":"/s"}}')
    bad.append('{"tree_list_ram_bytes":{"from":18446744073709551616,"to":2,"control_socket":"/s"}}')
    bad.append('{"tree_list_ram_bytes":{"from":1,"to":2,"control_socket":5}}')
    bad.append('{"tree_list_ram_bytes":{"from":1,"to":2,"control_socket":"/s","mount":5}}')
    for reload in bad:
        assert_equal(_refusal(_bytes_of(String(head, reload, "}"))).kind, RecordError.CORRUPT, reload)
    var good = _decoded(String(head, '{"guard":true,"tree_list_ram_bytes":', cap, "}}"))
    assert_true(good.reload.value().`guard`)
    var read = good.reload.value().tree_list_ram_bytes.value().copy()
    assert_equal(read.from_bytes, 1)
    assert_equal(read.to_bytes, 2)
    assert_false(Bool(read.mount))
    var most = _decoded(String(head, '{"tree_list_ram_bytes":{"from":18446744073709551615,"to":0,"control_socket":"/s","mount":null}}}'))
    assert_equal(most.reload.value().tree_list_ram_bytes.value().from_bytes, 18446744073709551615)


def test_a_string_is_escaped_as_the_rust_release_escapes_it() raises:
    """A release path with a quote, a backslash, a newline and a non-ASCII
    letter is written as serde_json writes it and reads back to itself. Catches:
    an escape the Rust release would write otherwise, or one that does not read
    back."""
    var record = _updating()
    record.to = String('/r/a"b\\c\ndé')
    var text = _text(record)
    assert_true(text.find('"to": "/r/a\\"b\\\\c\\ndé"').or_else(-1) >= 0, text)
    assert_equal(_decoded(text), record)


def test_a_key_added_later_is_ignored() raises:
    """A key the hook does not know is ignored, at the top and inside `reload`
    and its cap, so that a later hook may add an optional one and this one still
    reads the record. Catches: an unknown key refused."""
    var text = _text(_updating())
    var added = text.replace('"kind"', '"added_later": [1, 2],\n  "kind"')
    assert_true(added != text)
    assert_equal(_decoded(added), _updating())
    var reloading = _text(_reloading())
    var nested = reloading.replace('"guard"', '"extra": {"a": 1},\n    "guard"').replace('"from"', '"extra": null,\n      "from"')
    assert_true(nested != reloading)
    assert_equal(_decoded(nested), _reloading())


def test_a_record_that_keeps_the_rules_passes_the_check() raises:
    """The records the rules allow pass `check`: a host at rest, with and
    without a live instance, a first install in flight, an update at each
    stage, one committed and in flight, and one committed and finished
    (`updating` false, the markers and `to` and `version` kept). Catches: a
    rule that refuses a record the steps write."""
    var first_install = _updating()
    first_install.from_release = None
    first_install.live = None
    first_install.mode = None
    var finished = _all(_updating())
    finished.updating = False
    finished.from_release = None
    finished.next = None
    finished.mode = None
    finished.live = Instance.B
    var verified = _marked(_updating(), Marker.SWAPPED, Marker.VERIFIED)
    var launchd = _updating()
    launchd.live = None
    launchd.next = None
    launchd.mode = None
    var no_live = _updating()
    no_live.live = None
    var no_next = _updating()
    no_next.next = None
    var records = List[Record]()
    records.append(Record.idle(None))
    records.append(_rest())
    records.append(_updating())
    records.append(_marked(_updating(), Marker.SWAPPED))
    records.append(verified.copy())
    records.append(verified.with_marker(Marker.STOPPING))
    records.append(first_install^)
    records.append(launchd^)
    records.append(finished^)
    records.append(no_live^)
    records.append(no_next^)
    for record in records:
        assert_equal(_found(record), _ok(), String(record))


def test_a_record_that_breaks_a_rule_fails_the_check() raises:
    """Each rule of `check` and its words: the markers follow each other,
    markers need an update or a commit, an update or a commit names `to` and
    `version`, a record at rest names none of `from`, `next`, `mode`, `to` or
    `version`, and `live` and `next` differ. Catches: a record the steps act on
    though it contradicts itself."""
    var no_to = _updating()
    no_to.to = None
    var no_version = _updating()
    no_version.version = None
    var committed_no_to = _all(_rest())
    committed_no_to.version = String("v")
    var committed_no_version = _all(_rest())
    committed_no_version.to = _release("0.5.0")
    var from_at_rest = _rest()
    from_at_rest.from_release = _release("0.4.0")
    var next_at_rest = _rest()
    next_at_rest.next = Instance.B
    var mode_at_rest = _rest()
    mode_at_rest.mode = Mode.RESTART
    var to_at_rest = _rest()
    to_at_rest.to = _release("0.5.0")
    var version_at_rest = _rest()
    version_at_rest.version = String("0.5.0")
    var same = _updating()
    same.next = Instance.A
    assert_equal(_found(_marked(_updating(), Marker.VERIFIED)), _marks("verified", "swapped"))
    assert_equal(_found(_marked(_updating(), Marker.SWAPPED, Marker.STOPPING)), _marks("stopping", "verified"))
    assert_equal(_found(_marked(_rest(), Marker.SWAPPED)), Invalid(Invalid.ORPHAN))
    assert_equal(_found(no_to), _marks("updating", "to and version"))
    assert_equal(_found(no_version), _marks("updating", "to and version"))
    assert_equal(_found(committed_no_to), _marks("stopping", "to and version"))
    assert_equal(_found(committed_no_version), _marks("stopping", "to and version"))
    assert_equal(_found(from_at_rest), _marks("from", "updating"))
    assert_equal(_found(next_at_rest), _marks("next", "updating"))
    assert_equal(_found(mode_at_rest), _marks("mode", "updating"))
    assert_equal(_found(to_at_rest), _marks("to or version", "updating or stopping"))
    assert_equal(_found(version_at_rest), _marks("to or version", "updating or stopping"))
    assert_equal(_found(same), Invalid(Invalid.SAME))
    assert_equal(String(_marks("next", "updating")), "next is set but updating is not")
    assert_equal(String(Invalid(Invalid.ORPHAN)), "markers are set with no update in flight")
    assert_equal(String(Invalid(Invalid.SAME)), "live and next are the same instance")


def _updating_with_fs() -> Record:
    """An update in flight of a node with an fs process: `a` serves both units, `b` is next for both."""
    var record = _updating()
    record.fs_live = Instance.A
    record.fs_next = Instance.B
    return record^


def test_the_fs_keys_are_additive_and_read_back() raises:
    """The keys of the fs process are written only when set and read back, and
    a record written before they existed decodes with both absent; the schema
    stays 1. Catches: a format change the previous release's record cannot be
    read across."""
    var record = _updating_with_fs()
    var text = _text(record)
    assert_true(text.find('"fs_live": "a"').or_else(-1) >= 0, text)
    assert_true(text.find('"fs_next": "b"').or_else(-1) >= 0, text)
    assert_true(text.find('"schema": 1').or_else(-1) >= 0, text)
    assert_equal(_decoded(text), record)
    var without = _text(_updating())
    assert_equal(without.find("fs_").or_else(-1), -1)
    var old = _decoded(without)
    assert_false(Bool(old.fs_live) or Bool(old.fs_next))
    assert_equal(_text(_rest()).find("fs_").or_else(-1), -1)


def test_the_fs_keys_hold_to_their_rules() raises:
    """A record of the fs process at rest and one in flight pass `check`, and
    the fs keys break the rules they must: `fs_next` only while updating and
    only beside `fs_live`, and never the same instance as `fs_live`. Catches: a
    record that names an fs instance to start from nowhere, which a step would
    act on."""
    var at_rest = _rest()
    at_rest.fs_live = Instance.B
    assert_equal(_found(at_rest), _ok())
    assert_equal(_found(_updating_with_fs()), _ok())
    var no_next = _updating_with_fs()
    no_next.fs_next = None
    assert_equal(_found(no_next), _ok())
    var next_at_rest = at_rest.copy()
    next_at_rest.fs_next = Instance.B
    assert_equal(_found(next_at_rest), _marks("fs_next", "updating"))
    var no_live = _updating_with_fs()
    no_live.fs_live = None
    assert_equal(_found(no_live), _marks("fs_next", "fs_live"))
    var same = _updating_with_fs()
    same.fs_next = Instance.A
    assert_equal(_found(same), Invalid(Invalid.FS_SAME))
    assert_equal(String(Invalid(Invalid.FS_SAME)), "fs_live and fs_next are the same instance")


def _switched() -> Record:
    var record = _updating()
    record.fs_live = Instance.A
    record.fs_switch = True
    return record^


def test_fs_switch_is_written_only_when_set_and_reads_back() raises:
    """`fs_switch` is written only when set (a record without it encodes with
    no such key), reads back, and a record with no such key reads as not
    switched. Catches: a new key that changes the bytes of every record, which
    the previous release's hook would then read."""
    var text = _text(_updating())
    assert_equal(text.find("fs_switch").or_else(-1), -1)
    assert_false(_decoded(text).fs_switch)
    var switched = _text(_switched())
    assert_true(switched.find('"fs_switch": true').or_else(-1) >= 0, switched)
    assert_equal(_decoded(switched), _switched())


def test_fs_switch_holds_to_its_rules() raises:
    """`fs_switch` passes `check` while an update is in flight and after its
    commit, and breaks the rules it must: not at rest with no commit, and not
    beside `fs_next`. Catches: a switch noted on a record that no update owns,
    and a record that both hands the fs process over and drops it."""
    assert_equal(_found(_switched()), _ok())
    var committed = _all(_switched())
    committed.updating = False
    committed.from_release = None
    committed.next = None
    committed.mode = None
    committed.fs_live = None
    assert_equal(_found(committed), _ok())
    var at_rest = _rest()
    at_rest.fs_switch = True
    assert_equal(_found(at_rest), _marks("fs_switch", "updating or stopping"))
    var both = _switched()
    both.fs_next = Instance.B
    assert_equal(_found(both), Invalid(Invalid.FS_SWITCH_NEXT))
    assert_equal(String(Invalid(Invalid.FS_SWITCH_NEXT)), "fs_switch and fs_next are both set")


def _reloading() -> Record:
    """A config update applied in place by `a`, of the cap `from` to `to`, set on the mount `m1`."""
    var record = Record.idle(Optional(Instance.A))
    record.updating = True
    record.to = String("/var/lib/hostkeeper/packages/tierstore-config/1.1.0")
    record.version = String("0.5.0+0123456789ab")
    record.reload = Reload(True, ListCap(536870912, 1 << 30, "/run/tierstore-fs/control.sock", String("m1")))
    return record^


def test_reload_is_written_and_reads_back() raises:
    """The record of an update applied in place is written as the exact text
    (the key `reload`, its cap with the mount, and none of `next` or `mode`) and
    reads back; a reload with no cap, or a cap not set yet, is written with no
    such key and reads back; `{}` reads as the default reload. Catches: a change
    of the stored format the hook of the next release could not read."""
    var want = String(
        '{\n  "kind": "single",\n  "live": "a",\n  "markers": [],\n  "reload": {\n    "guard": true,\n',
        '    "tree_list_ram_bytes": {\n      "control_socket": "/run/tierstore-fs/control.sock",\n',
        '      "from": 536870912,\n      "mount": "m1",\n      "to": 1073741824\n    }\n  },\n',
        '  "schema": 1,\n  "to": "/var/lib/hostkeeper/packages/tierstore-config/1.1.0",\n',
        '  "updating": true,\n  "version": "0.5.0+0123456789ab"\n}\n',
    )
    assert_equal(_text(_reloading()), want)
    assert_equal(_decoded(want), _reloading())
    var bare = _reloading()
    bare.reload = Reload()
    var no_mount = _reloading()
    no_mount.reload = Reload(False, ListCap(536870912, 1 << 30, "/run/tierstore-fs/control.sock"))
    var records = List[Record]()
    records.append(bare^)
    records.append(no_mount^)
    for record in records:
        var text = _text(record)
        assert_equal(text.find("mount").or_else(-1), -1, text)
        assert_equal(_decoded(text), record)
    var empty = _decoded('{"schema":1,"kind":"single","updating":false,"markers":[],"reload":{}}')
    assert_true(empty.reload.value() == Reload())


def test_reload_is_additive_both_ways() raises:
    """A record of this hook with no reload has no key `reload`, which reads
    as none; and a record with the key, read by a hook that does not know it,
    is the same record without it. Catches: a reload key written when it is not
    set, which would change the bytes of every record."""
    var text = _text(_updating())
    assert_equal(text.find("reload").or_else(-1), -1)
    assert_false(Bool(_decoded(text).reload))
    var expected = _reloading()
    expected.reload = None
    assert_equal(_decoded(_without_reload(_text(_reloading()))), expected)


def test_reload_holds_to_its_rules() raises:
    """`reload` passes `check` with an update in flight and after its commit,
    and breaks the rules it must: not at rest with no commit, and not beside a
    key of an update that starts an instance. Catches: a reload noted on a
    record no update owns, and one that also starts the other instance."""
    assert_equal(_found(_reloading()), _ok())
    var committed = _all(_reloading())
    committed.updating = False
    assert_equal(_found(committed), _ok())
    var at_rest = _reloading()
    at_rest.updating = False
    at_rest.to = None
    at_rest.version = None
    assert_equal(_found(at_rest), _marks("reload", "updating or stopping"))
    var next = _reloading()
    next.next = Instance.B
    var mode = _reloading()
    mode.mode = Mode.RESTART
    var fs_next = _reloading()
    fs_next.fs_live = Instance.A
    fs_next.fs_next = Instance.B
    var fs_switch = _reloading()
    fs_switch.fs_live = Instance.A
    fs_switch.fs_switch = True
    var starts = List[Record]()
    starts.append(next^)
    starts.append(mode^)
    starts.append(fs_next^)
    starts.append(fs_switch^)
    for record in starts:
        assert_equal(_found(record), Invalid(Invalid.RELOAD_STARTS), String(record))
    assert_equal(
        String(Invalid(Invalid.RELOAD_STARTS)),
        "reload is set with next, mode, fs_next or fs_switch: a reload starts no instance",
    )


def test_a_refusal_is_reported_as_state_invalid_with_its_message() raises:
    """A `RecordError` and an `Invalid` each become the failure `state_invalid`,
    with their message as the detail. Catches: a record refusal reported under
    another reason, or without its words."""
    var failures = List[RecordError]()
    failures.append(RecordError.too_big())
    failures.append(RecordError.corrupt("x"))
    failures.append(RecordError.newer(2))
    failures.append(RecordError.older(0))
    for error in failures:
        var done = error.done()
        assert_equal(done.outcome.code(), 1)
        assert_true(done.report.reason.value() == Reason.STATE_INVALID)
        assert_equal(done.detail_text(), String(error))
    var invalid = _marks("next", "updating")
    var done = invalid.done()
    assert_equal(done.outcome.code(), 1)
    assert_true(done.report.reason.value() == Reason.STATE_INVALID)
    assert_equal(done.detail_text(), "next is set but updating is not")


def test_a_record_is_shown_on_one_line() raises:
    """A record written for a test message is its JSON on one line, without the
    line breaks or the indent. Catches: a message that spreads a record over
    many lines."""
    assert_equal(
        String(Record.idle(Optional(Instance.A))),
        '{"kind": "single","live": "a","markers": [],"schema": 1,"updating": false}',
    )


def _params(staged: String, previous: Optional[String], after_force: Bool) raises -> Params:
    """The params of a step for the update to `staged` from `previous` (none:
    a boot step, or a first install), with `updater.after_force` set or not."""
    var text = String(
        '"updater.staged_release" = "',
        _release(staged),
        '"\n"updater.target_version" = "',
        staged,
        '+0123456789ab"\n"updater.after_force" = ',
        "true" if after_force else "false",
        "\n",
    )
    if previous:
        text += String(
            '"updater.previous_release" = "',
            _release(previous.value()),
            '"\n"updater.previous_version" = "',
            previous.value(),
            '+0123456789ab"\n',
        )
    try:
        return Params.parse(text)
    except e:
        raise Error(String("the params do not parse: ", e))


def test_is_of_names_the_update_by_release_and_version() raises:
    """A record is of the update whose staged release and version are its `to`
    and `version`, both. Catches: a record taken for another update's, or for
    none when it has no `to`."""
    var params = _params("0.5.0", Optional[String]("0.4.0"), False)
    assert_true(_updating().is_of(params))
    var other_release = _updating()
    other_release.to = _release("0.6.0")
    assert_false(other_release.is_of(params))
    var other_version = _updating()
    other_version.version = String("0.5.0")
    assert_false(other_version.is_of(params))
    var no_version = _updating()
    no_version.version = None
    assert_false(no_version.is_of(params))
    assert_false(_rest().is_of(params))


def test_commits_reads_the_record_as_the_step_finds_it() raises:
    """A record that is committed and in flight is the update's commit for every
    step; one that is committed and at rest is the last update's, which a
    `prepare` does not take for its own, a `rollback` takes only when its params
    name that update, and every other step takes. A record not committed commits
    nothing. Catches: a `rollback` of an update that was never recorded that
    finds the last update's commit, and a `prepare` held back by it."""
    var own = _params("0.5.0", Optional[String]("0.4.0"), False)
    var other = _params("0.6.0", Optional[String]("0.5.0"), False)
    var in_flight = _all(_updating())
    var finished = _all(_updating())
    finished.updating = False
    for step in Step.all():
        assert_true(in_flight.commits(step, own), step.name())
        assert_true(in_flight.commits(step, other), step.name())
        assert_false(_updating().commits(step, own), step.name())
        assert_false(_marked(_updating(), Marker.SWAPPED, Marker.VERIFIED).commits(step, own), step.name())
    assert_false(finished.commits(Step.PREPARE, own))
    assert_false(finished.commits(Step.PREPARE, other))
    assert_true(finished.commits(Step.ROLLBACK, own))
    assert_false(finished.commits(Step.ROLLBACK, other))
    assert_true(finished.commits(Step.VERIFY, other))
    assert_true(finished.commits(Step.CLEANUP, own))
    assert_true(finished.commits(Step.RESTORE, other))


def test_nothing_to_roll_back_says_so_for_an_update_never_recorded() raises:
    """A rollback whose update was never recorded finds the record at rest on
    the last update and says so in the Rust release's words; it says nothing
    for a record of an update in flight, of the update the params name, or of
    none; a record committed and still in flight is told only when the caller
    says a `prepare` finishes it, and then with the words for it; a last update
    with no version reads as of no version. Catches: a rollback that undoes the
    last update because its own never ran, or one that says nothing."""
    var params = _params("0.6.0", Optional[String]("0.5.0"), False)
    var finished = _all(_updating())
    finished.updating = False
    finished.from_release = None
    finished.next = None
    finished.mode = None
    var at_rest = String(
        "nothing to roll back: the update to ",
        _release("0.6.0"),
        " 0.6.0+0123456789ab was never recorded (its prepare failed or never ran); the record is at rest on the last update (",
        _release("0.5.0"),
        " 0.5.0+0123456789ab)",
    )
    assert_equal(finished.nothing_to_roll_back(params).value(), at_rest)
    assert_equal(finished.nothing_to_roll_back_over(params, True).value(), at_rest)
    assert_false(Bool(finished.nothing_to_roll_back(_params("0.5.0", Optional[String]("0.4.0"), False))))
    assert_false(Bool(Record.idle(Optional(Instance.A)).nothing_to_roll_back(params)))
    assert_false(Bool(_updating().nothing_to_roll_back(params)))
    assert_false(Bool(_updating().nothing_to_roll_back_over(params, True)))
    var in_flight = _all(_updating())
    assert_false(Bool(in_flight.nothing_to_roll_back(params)))
    assert_false(Bool(in_flight.nothing_to_roll_back_over(params, False)))
    var told = in_flight.nothing_to_roll_back_over(params, True).value()
    assert_true(told.find("the record is committed, and still in flight, on the last update (").or_else(-1) >= 0, told)
    var unversioned = finished.copy()
    unversioned.version = None
    assert_true(unversioned.nothing_to_roll_back(params).value().endswith(String(_release("0.5.0"), " of no version)")))


def test_a_record_of_the_params_update_or_at_rest_is_not_stale() raises:
    """A record at rest, a committed one, and one of the update the params name
    are not stale: the step goes by its own rules. Catches: an update rolled
    back by the step that is running it."""
    var params = _params("0.5.0", Optional[String]("0.4.0"), False)
    assert_equal(_rest().stale(params).kind, Stale.NOT)
    assert_equal(_all(_updating()).stale(_params("0.6.0", Optional[String]("0.5.0"), False)).kind, Stale.NOT)
    assert_equal(_updating().stale(params).kind, Stale.NOT)


def test_a_stale_update_that_returns_to_the_release_the_params_run_is_rolled_back_with_its_own_params() raises:
    """An update in flight, not committed, of another release, whose `from` is
    the release the params name as the one the host runs, is the params' own
    to roll back, with the params it was written under: its staged release and
    version, the rest of the params, and the previous release and version.
    Catches: a stale update rolled back with the params of the update that found
    it, which would stop the wrong instance."""
    var params = _params("0.6.0", Optional[String]("0.4.0"), True)
    var found = _updating().stale(params)
    assert_equal(found.kind, Stale.OWN)
    var written = found.params.value().copy()
    assert_equal(written.staged_release, _release("0.5.0"))
    assert_equal(written.target_version, "0.5.0+0123456789ab")
    assert_true(written.after_force)
    assert_equal(written.previous.value().release, _release("0.4.0"))
    assert_equal(found.previous.value().release, _release("0.4.0"))
    assert_equal(found.previous.value().version, "0.4.0+0123456789ab")


def test_a_stale_update_the_params_do_not_roll_back_is_kept_with_the_reason() raises:
    """An update in flight, not committed, of another release that the params
    do not roll back is kept, with the Rust release's words: a first install,
    one that returns the host to another release than the params name, and one
    where the params name no previous release. Catches: a first install's
    instance stopped by another update's rollback."""
    var first = _updating()
    first.from_release = None
    first.live = None
    var kept = first.stale(_params("0.6.0", Optional[String]("0.4.0"), False))
    assert_equal(kept.kind, Stale.KEPT)
    assert_equal(
        kept.why,
        "the first install of 0.5.0+0123456789ab is rolled back only with the params it was written under: it stops the instance it started, which no other order may do",
    )
    var elsewhere = _updating().stale(_params("0.6.0", Optional[String]("0.4.7"), False))
    assert_equal(elsewhere.kind, Stale.KEPT)
    assert_equal(
        elsewhere.why,
        String(
            "the update to 0.5.0+0123456789ab returns the host to ",
            _release("0.4.0"),
            ", and the params name ",
            _release("0.4.7"),
            " as the release the host runs: it is rolled back only by params that name the release it started from",
        ),
    )
    var none = _updating().stale(_params("0.6.0", None, False))
    assert_equal(none.kind, Stale.KEPT)
    assert_true(none.why.find("and the params name no release as the release the host runs").or_else(-1) >= 0, none.why)


def test_a_record_a_force_ended_is_set_aside_by_prepare_rollback_and_the_boot_step_alone() raises:
    """Which record a step with `updater.after_force` sets aside, and the words
    it says: the update to 0.5.0 from 0.4.0, in flight and not committed
    (swapped or not), is set aside by a `prepare` and a `rollback` of another
    update (here to 0.6.0 from 0.4.7, the release a force chose) and by the boot
    step, whatever release its params name, that update's own included; and
    nothing is set aside without the key, by `cutover`, `verify`, `cleanup` or
    `uninstall`, by a `prepare` or `rollback` of the update on record, for a
    record at rest or committed, for a first install, or for an update that
    moved the fs process or switched the node to one process. Catches: a
    set-aside that reaches an update whose updater is alive, a commit, the only
    instance of a first install or the way back to the fs process, and a key
    that is read and never acted on."""
    var other = _params("0.6.0", Optional[String]("0.4.7"), True)
    var own = _params("0.5.0", Optional[String]("0.4.0"), True)
    var boot = _params("0.4.7", None, True)
    var said = String(
        "a force ended the update to ",
        _release("0.5.0"),
        " 0.5.0+0123456789ab from ",
        _release("0.4.0"),
        " (updater.after_force): its record is set at rest and its rollback is not run",
    )
    var swapped = _marked(_updating(), Marker.SWAPPED)
    var in_flight = List[Record]()
    in_flight.append(_updating())
    in_flight.append(swapped.copy())
    for record in in_flight:
        assert_equal(record.ended_by_force(Step.PREPARE, other).value(), said)
        assert_equal(record.ended_by_force(Step.ROLLBACK, other).value(), said)
        assert_equal(record.ended_by_force(Step.RESTORE, other).value(), said)
        assert_equal(record.ended_by_force(Step.RESTORE, boot).value(), said)
        assert_equal(record.ended_by_force(Step.RESTORE, own).value(), said)
    var unset = _params("0.6.0", Optional[String]("0.4.7"), False)
    for step in Step.all():
        assert_false(Bool(swapped.ended_by_force(step, unset)), step.name())
    var others = List[Step]()
    others.append(Step.CUTOVER)
    others.append(Step.VERIFY)
    others.append(Step.CLEANUP)
    others.append(Step.UNINSTALL)
    for step in others:
        assert_false(Bool(swapped.ended_by_force(step, other)), step.name())
    assert_false(Bool(swapped.ended_by_force(Step.PREPARE, own)))
    assert_false(Bool(swapped.ended_by_force(Step.ROLLBACK, own)))
    var first_install = swapped.copy()
    first_install.from_release = None
    first_install.live = None
    var moved_fs = swapped.copy()
    moved_fs.fs_live = Instance.A
    moved_fs.fs_next = Instance.B
    var switched = swapped.copy()
    switched.fs_switch = True
    var kept = List[Record]()
    kept.append(_rest())
    kept.append(_all(_updating()))
    kept.append(first_install^)
    kept.append(moved_fs^)
    kept.append(switched^)
    for record in kept:
        assert_false(Bool(record.ended_by_force(Step.PREPARE, other)), String(record))
        assert_false(Bool(record.ended_by_force(Step.ROLLBACK, other)), String(record))
        assert_false(Bool(record.ended_by_force(Step.RESTORE, other)), String(record))


def test_two_records_are_equal_only_when_every_key_is() raises:
    """Records compare by every key: the markers, each optional text and
    instance, the mode, `fs_switch`, `updating` and the reload with its cap.
    Catches: an equality that ignores a key, which would let a test pass over a
    record that lost it."""
    var base = _reloading()
    assert_equal(base, _reloading())
    var changed = List[Record]()
    var r = _reloading()
    r.updating = False
    changed.append(r^)
    r = _reloading()
    r.markers = _marked(Record.idle(None), Marker.SWAPPED).markers.copy()
    changed.append(r^)
    r = _reloading()
    r.to = String("/other")
    changed.append(r^)
    r = _reloading()
    r.version = None
    changed.append(r^)
    r = _reloading()
    r.from_release = String("/f")
    changed.append(r^)
    r = _reloading()
    r.live = Instance.B
    changed.append(r^)
    r = _reloading()
    r.next = Instance.B
    changed.append(r^)
    r = _reloading()
    r.fs_live = Instance.B
    changed.append(r^)
    r = _reloading()
    r.fs_next = Instance.B
    changed.append(r^)
    r = _reloading()
    r.mode = Mode.RESTART
    changed.append(r^)
    r = _reloading()
    r.fs_switch = True
    changed.append(r^)
    r = _reloading()
    r.reload = None
    changed.append(r^)
    r = _reloading()
    r.reload = Reload(False, r.reload.value().tree_list_ram_bytes.value().copy())
    changed.append(r^)
    r = _reloading()
    r.reload = Reload(True)
    changed.append(r^)
    r = _reloading()
    r.reload = Reload(True, ListCap(1, 1 << 30, "/run/tierstore-fs/control.sock", String("m1")))
    changed.append(r^)
    r = _reloading()
    r.reload = Reload(True, ListCap(536870912, 2, "/run/tierstore-fs/control.sock", String("m1")))
    changed.append(r^)
    r = _reloading()
    r.reload = Reload(True, ListCap(536870912, 1 << 30, "/other", String("m1")))
    changed.append(r^)
    r = _reloading()
    r.reload = Reload(True, ListCap(536870912, 1 << 30, "/run/tierstore-fs/control.sock"))
    changed.append(r^)
    for i in range(len(changed)):
        assert_true(changed[i] != base, String("changed record ", i))
        assert_true(base != changed[i], String("changed record ", i))
    var only_mode = _updating()
    var without_mode = _updating()
    without_mode.mode = None
    assert_true(only_mode != without_mode)
    assert_true(without_mode != only_mode)
    var other_mode = _updating()
    other_mode.mode = Mode.RESTART
    assert_true(only_mode != other_mode)


def test_two_records_with_the_same_number_of_different_markers_are_not_equal() raises:
    """Records with one marker each differ when the marker does.
    Catches: an equality that compares only how many markers there are."""
    assert_equal(_marked(_updating(), Marker.SWAPPED), _marked(_updating(), Marker.SWAPPED))
    assert_true(_marked(_updating(), Marker.SWAPPED) != _marked(_updating(), Marker.VERIFIED))


def main() raises:
    test_a_record_is_written_as_json_and_reads_back()
    test_an_absent_optional_key_is_left_out()
    test_the_markers_and_the_commit_follow_the_record()
    test_idle_names_only_the_live_instance()
    test_a_record_that_is_not_one_is_refused()
    test_a_null_or_absent_optional_key_reads_as_none()
    test_a_key_given_twice_or_of_the_wrong_type_inside_reload_is_refused()
    test_a_string_is_escaped_as_the_rust_release_escapes_it()
    test_a_key_added_later_is_ignored()
    test_a_record_that_keeps_the_rules_passes_the_check()
    test_a_record_that_breaks_a_rule_fails_the_check()
    test_the_fs_keys_are_additive_and_read_back()
    test_the_fs_keys_hold_to_their_rules()
    test_fs_switch_is_written_only_when_set_and_reads_back()
    test_fs_switch_holds_to_its_rules()
    test_reload_is_written_and_reads_back()
    test_reload_is_additive_both_ways()
    test_reload_holds_to_its_rules()
    test_a_refusal_is_reported_as_state_invalid_with_its_message()
    test_a_record_is_shown_on_one_line()
    test_is_of_names_the_update_by_release_and_version()
    test_commits_reads_the_record_as_the_step_finds_it()
    test_nothing_to_roll_back_says_so_for_an_update_never_recorded()
    test_a_record_of_the_params_update_or_at_rest_is_not_stale()
    test_a_stale_update_that_returns_to_the_release_the_params_run_is_rolled_back_with_its_own_params()
    test_a_stale_update_the_params_do_not_roll_back_is_kept_with_the_reason()
    test_a_record_a_force_ended_is_set_aside_by_prepare_rollback_and_the_boot_step_alone()
    test_two_records_are_equal_only_when_every_key_is()
    test_two_records_with_the_same_number_of_different_markers_are_not_equal()
