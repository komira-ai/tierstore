# =============================================================================
# record.mojo: the hook record, `state.json` of the update hook and
# `config-state.json` of the config hook: one codec, the rules a record must
# keep (`check`) and the questions the steps ask of it (the Rust release's
# crates/tierstore/src/server/update_hook/record.rs).
#
# The record is pretty JSON (two spaces, the keys in byte order at every
# level, a newline at the end), the bytes of the seven fixtures
# crates/tierstore/tests/stored_formats/fixtures/hook_record_*.json. A key the
# hook does not know is ignored on reading, so that a record of this hook is
# read by the release before it and the other way round; an absent optional
# key is left out on writing, never written as `null`.
#
# Keys: `schema` (always 1), `kind` (always `single`), `updating` (an update
# is in flight), `markers` (`swapped`, `verified`, `stopping`: each needs the
# one before it), `from` (the release the host ran before the update in
# flight), `to` and `version` (the staged release and the version it must
# report), `live` and `next` (the instances of the systemd arm), `mode`
# (`handover` or `restart`), `fs_live`, `fs_next` and `fs_switch` (the keys of
# the earlier two-process layout, read and never written), and `reload` (a
# configuration update applied in place by the instance that serves).
# =============================================================================

from json import JsonValue, JSON_ARRAY, JSON_BOOL, JSON_NULL, JSON_NUMBER, JSON_OBJECT, JSON_STRING
from json import parse_json_bytes, parse_uint64_text, write_json_string

from tierstore_hook.args import Step
from tierstore_hook.params import AFTER_FORCE_KEY, Params, Previous
from tierstore_hook.ports import Instance
from tierstore_hook.report import Done, Reason

comptime SCHEMA: UInt32 = 1
"""The schema this hook writes and reads."""

comptime RECORD_MAX = 64 * 1024
"""The most bytes of a record that are read. A real record is under a kilobyte."""


struct Mode(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """How the new release of the systemd arm takes over."""

    var _id: UInt8

    comptime HANDOVER = Mode(id=UInt8(0))
    """The new instance takes the old one's listening sockets; no gap."""
    comptime RESTART = Mode(id=UInt8(1))
    """The old instance is stopped, then the new one started: a gap."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: Mode) -> Bool:
        return self._id == other._id

    def __ne__(self, other: Mode) -> Bool:
        return self._id != other._id

    def as_str(self) -> String:
        """The word in the record."""
        if self._id == 0:
            return "handover"
        return "restart"

    def write_to[W: Writer](self, mut writer: W):
        """The word in the record."""
        writer.write(self.as_str())


struct Marker(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """A step of the update that has been done. The order is the order of
    the steps: swapped, verified, stopping."""

    var _id: UInt8

    comptime SWAPPED = Marker(id=UInt8(0))
    """The new release answered on the public port."""
    comptime VERIFIED = Marker(id=UInt8(1))
    """A `verify` succeeded."""
    comptime STOPPING = Marker(id=UInt8(2))
    """`cleanup` has begun: the commit."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: Marker) -> Bool:
        return self._id == other._id

    def __ne__(self, other: Marker) -> Bool:
        return self._id != other._id

    def as_str(self) -> String:
        """The word in the record."""
        if self._id == 0:
            return "swapped"
        if self._id == 1:
            return "verified"
        return "stopping"

    def write_to[W: Writer](self, mut writer: W):
        """The word in the record."""
        writer.write(self.as_str())


struct RecordError(Copyable, Equatable, Movable, Writable):
    """Why a record could not be read. `kind` says which; `why` is the text
    of a CORRUPT one and `found` the schema of a NEWER or an OLDER one."""

    var kind: Int
    """Which refusal: TOO_BIG, CORRUPT, NEWER or OLDER."""
    var why: String
    """For CORRUPT: what is wrong with the bytes."""
    var found: UInt32
    """For NEWER and OLDER: the record's schema."""

    comptime TOO_BIG = 0
    """More than `RECORD_MAX` bytes."""
    comptime CORRUPT = 1
    """Not a record."""
    comptime NEWER = 2
    """A schema newer than `SCHEMA`: read-only to this hook."""
    comptime OLDER = 3
    """A schema older than `SCHEMA`: none was ever written."""

    def __init__(out self, kind: Int, var why: String = String(), found: UInt32 = 0):
        self.kind = kind
        self.why = why^
        self.found = found

    @staticmethod
    def too_big() -> RecordError:
        """The record is larger than `RECORD_MAX` bytes."""
        return RecordError(RecordError.TOO_BIG)

    @staticmethod
    def corrupt(why: String) -> RecordError:
        """The bytes are not a record, for `why`."""
        return RecordError(RecordError.CORRUPT, why.copy())

    @staticmethod
    def newer(found: UInt32) -> RecordError:
        """The record has a schema newer than this hook's."""
        return RecordError(RecordError.NEWER, String(), found)

    @staticmethod
    def older(found: UInt32) -> RecordError:
        """The record has a schema older than this hook's."""
        return RecordError(RecordError.OLDER, String(), found)

    def __eq__(self, other: RecordError) -> Bool:
        return self.kind == other.kind and self.why == other.why and self.found == other.found

    def __ne__(self, other: RecordError) -> Bool:
        return not (self == other)

    def done(self) -> Done:
        """The failure a step reports for it: `state_invalid`, with the message."""
        return Done.fail(Reason.STATE_INVALID, String(self))

    def write_to[W: Writer](self, mut writer: W):
        """The Rust release's message (CORRUPT carries this release's words)."""
        if self.kind == RecordError.TOO_BIG:
            writer.write("the record is larger than ", RECORD_MAX, " bytes")
        elif self.kind == RecordError.CORRUPT:
            writer.write("the record is not readable: ", self.why)
        elif self.kind == RecordError.NEWER:
            writer.write("the record has schema ", self.found, ", newer than ", SCHEMA)
        else:
            writer.write("the record has schema ", self.found, ", which this hook never wrote")


struct Invalid(Copyable, Equatable, Movable, Writable):
    """The rule a record broke. `kind` says which; `mark` and `needs` are
    the names of a MARKS one."""

    var kind: Int
    """Which rule: MARKS, ORPHAN, SAME, FS_SAME, FS_SWITCH_NEXT or RELOAD_STARTS."""
    var mark: String
    """For MARKS: what is set."""
    var needs: String
    """For MARKS: what it needs."""

    comptime MARKS = 0
    """A key is set without the one it follows from."""
    comptime ORPHAN = 1
    """Markers with no update in flight and no commit."""
    comptime SAME = 2
    """`live` and `next` name the same instance."""
    comptime FS_SAME = 3
    """`fs_live` and `fs_next` name the same instance."""
    comptime FS_SWITCH_NEXT = 4
    """`fs_switch` and `fs_next` are both set: the switch hands no fs process over."""
    comptime RELOAD_STARTS = 5
    """`reload` is set with a key of an update that starts an instance."""

    def __init__(out self, kind: Int, var mark: String = String(), var needs: String = String()):
        self.kind = kind
        self.mark = mark^
        self.needs = needs^

    @staticmethod
    def marks(mark: String, needs: String) -> Invalid:
        """`mark` is set but `needs` is not."""
        return Invalid(Invalid.MARKS, mark.copy(), needs.copy())

    def __eq__(self, other: Invalid) -> Bool:
        return self.kind == other.kind and self.mark == other.mark and self.needs == other.needs

    def __ne__(self, other: Invalid) -> Bool:
        return not (self == other)

    def done(self) -> Done:
        """The failure a step reports for it: `state_invalid`, with the message."""
        return Done.fail(Reason.STATE_INVALID, String(self))

    def write_to[W: Writer](self, mut writer: W):
        """The Rust release's message."""
        if self.kind == Invalid.MARKS:
            writer.write(self.mark, " is set but ", self.needs, " is not")
        elif self.kind == Invalid.ORPHAN:
            writer.write("markers are set with no update in flight")
        elif self.kind == Invalid.SAME:
            writer.write("live and next are the same instance")
        elif self.kind == Invalid.FS_SAME:
            writer.write("fs_live and fs_next are the same instance")
        elif self.kind == Invalid.FS_SWITCH_NEXT:
            writer.write("fs_switch and fs_next are both set")
        else:
            writer.write("reload is set with next, mode, fs_next or fs_switch: a reload starts no instance")


struct ListCap(Copyable, Equatable, Movable):
    """The change of the cap of the tree lists a mount keeps mapped
    (`fs.tree_list_ram_bytes`)."""

    var from_bytes: UInt64
    """The value of the file that served: what `rollback` sets again."""
    var to_bytes: UInt64
    """The value of the staged file: what `cutover` sets."""
    var control_socket: String
    """The control socket of the `fs` interface, as both files name it."""
    var mount: Optional[String]
    """The id of the mount the control socket named when `cutover` set the
    cap: the `mount` label of the gauge `verify` reads back."""

    def __init__(out self, from_bytes: UInt64, to_bytes: UInt64, var control_socket: String, var mount: Optional[String] = None):
        self.from_bytes = from_bytes
        self.to_bytes = to_bytes
        self.control_socket = control_socket^
        self.mount = mount^

    def __eq__(self, other: ListCap) -> Bool:
        return (
            self.from_bytes == other.from_bytes
            and self.to_bytes == other.to_bytes
            and self.control_socket == other.control_socket
            and _text_eq(self.mount, other.mount)
        )

    def __ne__(self, other: ListCap) -> Bool:
        return not (self == other)


struct Reload(Copyable, Equatable, Movable):
    """A configuration update that the instance that serves applies in place
    (the key `reload`)."""

    var `guard`: Bool
    """Whether the package changes the guard's file, which `cutover` and
    `rollback` then reload."""
    var tree_list_ram_bytes: Optional[ListCap]
    """`tree_list_ram_bytes` of the `fs` interface, when the package changes it."""

    def __init__(out self, `guard`: Bool = False, var tree_list_ram_bytes: Optional[ListCap] = None):
        self.`guard` = `guard`
        self.tree_list_ram_bytes = tree_list_ram_bytes^

    def __eq__(self, other: Reload) -> Bool:
        if self.`guard` != other.`guard`:
            return False
        if Bool(self.tree_list_ram_bytes) and Bool(other.tree_list_ram_bytes):
            return self.tree_list_ram_bytes.value() == other.tree_list_ram_bytes.value()
        return not Bool(self.tree_list_ram_bytes) and not Bool(other.tree_list_ram_bytes)

    def __ne__(self, other: Reload) -> Bool:
        return not (self == other)


struct Stale(Copyable, Movable):
    """What `Record.stale` finds: NOT, OWN or KEPT."""

    var kind: Int
    """Which finding: NOT, OWN or KEPT."""
    var params: Optional[Params]
    """OWN: the params of the update on record (its staged release and version)."""
    var previous: Optional[Previous]
    """OWN: the previous release and its version (the params')."""
    var why: String
    """KEPT: why it is kept."""

    comptime NOT = 0
    """The record is at rest, committed, or of the update the params name: the
    step goes by its own rules."""
    comptime OWN = 1
    """The record is of another update, in flight and not committed, that
    returns the host to the release the params name as the one it runs:
    a `prepare` or a `rollback` rolls it back first, with these params."""
    comptime KEPT = 2
    """The record is of another update, in flight and not committed, that
    these params do not roll back (`why`): it is kept, and the step refuses."""

    def __init__(out self, kind: Int, var params: Optional[Params] = None, var previous: Optional[Previous] = None, var why: String = String()):
        self.kind = kind
        self.params = params^
        self.previous = previous^
        self.why = why^


struct Record(Copyable, Equatable, Movable, Writable):
    """The hook record. See the header for what each key means."""

    var schema: UInt32
    """The format; see `SCHEMA`."""
    var updating: Bool
    """Whether an update is in flight."""
    var markers: List[Marker]
    """What has been done: sorted (swapped, verified, stopping), no duplicates."""
    var from_release: Optional[String]
    """The release the host ran before the update in flight; none on a first install."""
    var to: Optional[String]
    """The staged release `prepare` recorded."""
    var version: Optional[String]
    """The version `to` must report."""
    var live: Optional[Instance]
    """systemd: the instance that serves at rest, or that served before the update in flight."""
    var next: Optional[Instance]
    """systemd: the instance the update in flight starts."""
    var mode: Optional[Mode]
    """systemd: how the update in flight takes over."""
    var fs_live: Optional[Instance]
    """Read and never written: the `tierstore-fs` instance that served the mount."""
    var fs_next: Optional[Instance]
    """Read and never written: the `tierstore-fs` instance the update in flight started."""
    var fs_switch: Bool
    """Read and never written: the update was the switch to one process."""
    var reload: Optional[Reload]
    """The update in flight, or the last committed one, is applied in place."""

    def __init__(
        out self,
        updating: Bool = False,
        var markers: List[Marker] = List[Marker](),
        var from_release: Optional[String] = None,
        var to: Optional[String] = None,
        var version: Optional[String] = None,
        var live: Optional[Instance] = None,
        var next: Optional[Instance] = None,
        var mode: Optional[Mode] = None,
        var fs_live: Optional[Instance] = None,
        var fs_next: Optional[Instance] = None,
        fs_switch: Bool = False,
        var reload: Optional[Reload] = None,
    ):
        self.schema = SCHEMA
        self.updating = updating
        self.markers = markers^
        self.from_release = from_release^
        self.to = to^
        self.version = version^
        self.live = live^
        self.next = next^
        self.mode = mode^
        self.fs_live = fs_live^
        self.fs_next = fs_next^
        self.fs_switch = fs_switch
        self.reload = reload^

    @staticmethod
    def idle(live: Optional[Instance]) -> Record:
        """The record of a host with no update in flight, `live` serving
        (none for launchd's one job, or for a systemd host nothing serves on)."""
        return Record(live=live.copy())

    def committed(self) -> Bool:
        """Whether `cleanup` has begun: nothing is reversible."""
        return self.has(Marker.STOPPING)

    def has(self, marker: Marker) -> Bool:
        """Whether `marker` is set."""
        for set in self.markers:
            if set == marker:
                return True
        return False

    def with_marker(self, marker: Marker) -> Record:
        """The same record with `marker` set (a copy; the markers stay sorted)."""
        var next = self.copy()
        if not self.has(marker):
            var sorted = List[Marker]()
            var placed = False
            for set in self.markers:
                if not placed and marker._id < set._id:
                    sorted.append(marker)
                    placed = True
                sorted.append(set)
            if not placed:
                sorted.append(marker)
            next.markers = sorted^
        return next^

    def is_of(self, params: Params) -> Bool:
        """Whether the record is of the update `params` name: its `to` and
        `version` are theirs."""
        return _text_is(self.to, params.staged_release) and _text_is(self.version, params.target_version)

    def commits(self, step: Step, params: Params) -> Bool:
        """Whether the record, as a step of the update `params` name finds or
        leaves it, is that update's commit. A record at rest is the last
        update's: a `prepare` starts another one, which nothing has committed
        yet, and a `rollback` of an update that was never recorded (its
        `prepare` failed) finds nothing of it committed."""
        if not self.committed():
            return False
        if self.updating:
            return True
        if step == Step.PREPARE:
            return False
        if step == Step.ROLLBACK:
            return self.is_of(params)
        return True

    def nothing_to_roll_back(self, params: Params) -> Optional[String]:
        """The success text of a `rollback` whose update was never recorded: a
        `prepare` that failed records nothing, and the record is at rest on the
        last update, which the params do not name. None when the record is of
        an update in flight, of the one `params` name, or of none."""
        return self.nothing_to_roll_back_over(params, False)

    def nothing_to_roll_back_over(self, params: Params, finished_by_prepare: Bool) -> Optional[String]:
        """`nothing_to_roll_back`, and, when `finished_by_prepare`, also over a
        record that is committed and still in flight on the last update, which
        a `prepare` of the systemd arm finishes before it records its own."""
        var at_rest = not self.updating or (finished_by_prepare and self.committed())
        if not self.to or not at_rest or self.is_of(params):
            return None
        var how = String("at rest")
        if self.updating:
            how = "committed, and still in flight,"
        var version = String("of no version")
        if self.version:
            version = self.version.value()
        return String(
            "nothing to roll back: the update to ",
            params.staged_release,
            " ",
            params.target_version,
            " was never recorded (its prepare failed or never ran); the record is ",
            how,
            " on the last update (",
            self.to.value(),
            " ",
            version,
            ")",
        )

    def stale(self, params: Params) -> Stale:
        """What a step of the update `params` name makes of a record of another
        update, in flight and not committed, that no updater will finish: an
        updater that started it and is gone left it, and its rollback never
        ran. See `Stale`."""
        if not self.updating or self.committed() or self.is_of(params):
            return Stale(Stale.NOT)
        # `check` holds an update in flight to naming both.
        var to = String()
        if self.to:
            to = self.to.value()
        var version = String()
        if self.version:
            version = self.version.value()
        if not self.from_release:
            return Stale(
                Stale.KEPT,
                why=String(
                    "the first install of ",
                    version,
                    " is rolled back only with the params it was written under: it stops the instance it started, which no other order may do",
                ),
            )
        var from_release = self.from_release.value()
        if Bool(params.previous) and params.previous.value().release == from_release:
            var written = params.copy()
            written.staged_release = to^
            written.target_version = version^
            return Stale(Stale.OWN, written^, params.previous.value().copy())
        var named = String("no release")
        if params.previous:
            named = params.previous.value().release
        return Stale(
            Stale.KEPT,
            why=String(
                "the update to ",
                version,
                " returns the host to ",
                from_release,
                ", and the params name ",
                named,
                " as the release the host runs: it is rolled back only by params that name the release it started from",
            ),
        )

    def ended_by_force(self, step: Step, params: Params) -> Optional[String]:
        """The update on record that a force ended, as a step of the update
        `params` name finds it, with what the step says of it: none unless the
        params say `updater.after_force`.

        A force runs no step of an update: it moves `current` and starts the
        release it names, so an update in flight and not committed that it found
        is over, and no updater runs its rollback. Such a record is set at rest
        by `prepare` and `rollback` when it is of another update than the
        params', and by the boot step (`restore`), whatever it is of. Kept as
        before: a record at rest or committed, a record of the update a
        `prepare` or `rollback` names, every other step, a first install, and an
        update that moved the fs process (`fs_next`) or switched the node to one
        process (`fs_switch`)."""
        var asked = False
        if step == Step.PREPARE or step == Step.ROLLBACK:
            asked = not self.is_of(params)
        elif step == Step.RESTORE:
            asked = True
        if (
            not params.after_force
            or not asked
            or not self.updating
            or self.committed()
            or Bool(self.fs_next)
            or self.fs_switch
        ):
            return None
        if not self.from_release:
            return None
        # `check` holds an update in flight to naming both.
        var to = String()
        if self.to:
            to = self.to.value()
        var version = String()
        if self.version:
            version = self.version.value()
        return String(
            "a force ended the update to ",
            to,
            " ",
            version,
            " from ",
            self.from_release.value(),
            " (",
            AFTER_FORCE_KEY,
            "): its record is set at rest and its rollback is not run",
        )

    def encode(self) -> List[UInt8]:
        """The bytes to store: pretty JSON (two spaces, the keys in byte order
        at every level) and a newline. An absent optional key is left out, so
        a record of the launchd arm is byte for byte the previous release's
        single-instance record."""
        var members = List[String]()
        if self.from_release:
            members.append(String('  "from": ', _json(self.from_release.value())))
        if self.fs_live:
            members.append(String('  "fs_live": ', _json(self.fs_live.value().letter())))
        if self.fs_next:
            members.append(String('  "fs_next": ', _json(self.fs_next.value().letter())))
        if self.fs_switch:
            members.append(String('  "fs_switch": true'))
        members.append(String('  "kind": "single"'))
        if self.live:
            members.append(String('  "live": ', _json(self.live.value().letter())))
        if len(self.markers) == 0:
            members.append(String('  "markers": []'))
        else:
            var items = List[String]()
            for marker in self.markers:
                items.append(String("    ", _json(marker.as_str())))
            members.append(String('  "markers": [\n', _join(items), "\n  ]"))
        if self.mode:
            members.append(String('  "mode": ', _json(self.mode.value().as_str())))
        if self.next:
            members.append(String('  "next": ', _json(self.next.value().letter())))
        if self.reload:
            members.append(String('  "reload": ', _encode_reload(self.reload.value())))
        members.append(String('  "schema": ', self.schema))
        if self.to:
            members.append(String('  "to": ', _json(self.to.value())))
        if self.updating:
            members.append(String('  "updating": true'))
        else:
            members.append(String('  "updating": false'))
        if self.version:
            members.append(String('  "version": ', _json(self.version.value())))
        var text = String("{\n", _join(members), "\n}\n")
        return _bytes_of(text)

    @staticmethod
    def decode(bytes: Span[UInt8, _]) raises RecordError -> Record:
        """Reads stored bytes: the size and the schema first, the rest only
        then. Raises `RecordError`: too big, not a record, or of another schema."""
        if len(bytes) > RECORD_MAX:
            raise RecordError.too_big()
        var text = List[UInt8]()
        text.extend(bytes)
        var root = JsonValue()
        try:
            root = parse_json_bytes(text)
        except e:
            raise RecordError.corrupt(String(e))
        if root.kind != JSON_OBJECT:
            raise RecordError.corrupt("the record is not a JSON object")
        var schema = _u32(_need(root, "schema"), "schema")
        if schema > SCHEMA:
            raise RecordError.newer(schema)
        if schema < SCHEMA:
            raise RecordError.older(schema)
        var kind = _need(root, "kind")
        if kind.kind != JSON_STRING or kind.text != "single":
            raise RecordError.corrupt("`kind` is not \"single\"")
        var record = Record()
        record.schema = schema
        record.updating = _bool(_need(root, "updating"), "updating")
        var marks = _need(root, "markers")
        if marks.kind != JSON_ARRAY:
            raise RecordError.corrupt("`markers` is not an array")
        for item in marks.children:
            record = record.with_marker(_marker(item))
        record.from_release = _text_or_none(root, "from")
        record.to = _text_or_none(root, "to")
        record.version = _text_or_none(root, "version")
        record.live = _instance_or_none(root, "live")
        record.next = _instance_or_none(root, "next")
        record.fs_live = _instance_or_none(root, "fs_live")
        record.fs_next = _instance_or_none(root, "fs_next")
        var mode = _optional(root, "mode")
        if mode:
            if mode.value().kind == JSON_STRING and mode.value().text == "handover":
                record.mode = Mode.HANDOVER
            elif mode.value().kind == JSON_STRING and mode.value().text == "restart":
                record.mode = Mode.RESTART
            else:
                raise RecordError.corrupt("`mode` is not \"handover\" or \"restart\"")
        var fs_switch = _member(root, "fs_switch")
        if fs_switch:
            record.fs_switch = _bool(fs_switch.value(), "fs_switch")
        var reload = _optional(root, "reload")
        if reload:
            record.reload = _reload(reload.value())
        return record^

    def check(self) raises Invalid:
        """Holds the record to the order of its markers and to what it must
        name: an update in flight names `to` and `version`; a committed one
        too; a record at rest names neither, nor `from`, `next`, `mode` or
        `fs_next`; `fs_switch` and `reload` are held to an update in flight or
        a commit, `fs_switch` never goes with `fs_next`, and `reload` never
        with a key of an update that starts an instance. Raises the first
        `Invalid` rule the record breaks."""
        if self.has(Marker.VERIFIED) and not self.has(Marker.SWAPPED):
            raise Invalid.marks("verified", "swapped")
        if self.has(Marker.STOPPING) and not self.has(Marker.VERIFIED):
            raise Invalid.marks("stopping", "verified")
        if not self.updating and len(self.markers) > 0 and not self.committed():
            raise Invalid(Invalid.ORPHAN)
        var named = Bool(self.to) and Bool(self.version)
        if self.updating and not named:
            raise Invalid.marks("updating", "to and version")
        if self.committed() and not named:
            raise Invalid.marks("stopping", "to and version")
        if not self.updating and Bool(self.from_release):
            raise Invalid.marks("from", "updating")
        if not self.updating and Bool(self.next):
            raise Invalid.marks("next", "updating")
        if not self.updating and Bool(self.mode):
            raise Invalid.marks("mode", "updating")
        if not self.updating and Bool(self.fs_next):
            raise Invalid.marks("fs_next", "updating")
        if self.fs_switch and not self.updating and not self.committed():
            raise Invalid.marks("fs_switch", "updating or stopping")
        if self.fs_switch and Bool(self.fs_next):
            raise Invalid(Invalid.FS_SWITCH_NEXT)
        if Bool(self.reload) and not self.updating and not self.committed():
            raise Invalid.marks("reload", "updating or stopping")
        if Bool(self.reload) and (Bool(self.next) or Bool(self.mode) or Bool(self.fs_next) or self.fs_switch):
            raise Invalid(Invalid.RELOAD_STARTS)
        if Bool(self.fs_next) and not self.fs_live:
            raise Invalid.marks("fs_next", "fs_live")
        if not self.updating and not self.committed() and (Bool(self.to) or Bool(self.version)):
            raise Invalid.marks("to or version", "updating or stopping")
        if _instance_eq(self.live, self.next) and Bool(self.live):
            raise Invalid(Invalid.SAME)
        if _instance_eq(self.fs_live, self.fs_next) and Bool(self.fs_live):
            raise Invalid(Invalid.FS_SAME)

    def __eq__(self, other: Record) -> Bool:
        if (
            self.schema != other.schema
            or self.updating != other.updating
            or self.fs_switch != other.fs_switch
            or len(self.markers) != len(other.markers)
        ):
            return False
        for i in range(len(self.markers)):
            if self.markers[i] != other.markers[i]:
                return False
        if self.mode:
            if not other.mode or self.mode.value() != other.mode.value():
                return False
        elif other.mode:
            return False
        if self.reload:
            if not other.reload or self.reload.value() != other.reload.value():
                return False
        elif other.reload:
            return False
        return (
            _text_eq(self.from_release, other.from_release)
            and _text_eq(self.to, other.to)
            and _text_eq(self.version, other.version)
            and _instance_eq(self.live, other.live)
            and _instance_eq(self.next, other.next)
            and _instance_eq(self.fs_live, other.fs_live)
            and _instance_eq(self.fs_next, other.fs_next)
        )

    def __ne__(self, other: Record) -> Bool:
        return not (self == other)

    def write_to[W: Writer](self, mut writer: W):
        """The record on one line (its JSON without the line breaks), for test messages."""
        var encoded = self.encode()
        var one = List[UInt8]()
        var after_break = False
        for i in range(len(encoded)):
            var byte = encoded[i]
            if byte == 10:
                after_break = True
                continue
            if after_break and byte == 32:
                continue
            after_break = False
            one.append(byte)
        writer.write(String(unsafe_from_utf8=Span(one)))


# -----------------------------------------------------------------------------
# Helpers of the equality and of the encoder.
# -----------------------------------------------------------------------------


def _text_eq(a: Optional[String], b: Optional[String]) -> Bool:
    if Bool(a) and Bool(b):
        return a.value() == b.value()
    return not Bool(a) and not Bool(b)


def _text_is(a: Optional[String], b: String) -> Bool:
    if a:
        return a.value() == b
    return False


def _instance_eq(a: Optional[Instance], b: Optional[Instance]) -> Bool:
    if a and b:
        return a.value().letter() == b.value().letter()
    return not a and not b


def _bytes_of(text: String) -> List[UInt8]:
    var out = List[UInt8]()
    out.extend(text.as_bytes())
    return out^


def _json(text: String) -> String:
    var buf = List[UInt8]()
    write_json_string(buf, text)
    return String(unsafe_from_utf8=Span(buf))


def _join(lines: List[String]) -> String:
    var out = String()
    for i in range(len(lines)):
        if i > 0:
            out += ",\n"
        out += lines[i]
    return out^


def _encode_reload(reload: Reload) -> String:
    var members = List[String]()
    if reload.`guard`:
        members.append(String('    "guard": true'))
    else:
        members.append(String('    "guard": false'))
    if reload.tree_list_ram_bytes:
        ref cap = reload.tree_list_ram_bytes.value()
        var inner = List[String]()
        inner.append(String('      "control_socket": ', _json(cap.control_socket)))
        inner.append(String('      "from": ', cap.from_bytes))
        if cap.mount:
            inner.append(String('      "mount": ', _json(cap.mount.value())))
        inner.append(String('      "to": ', cap.to_bytes))
        members.append(String('    "tree_list_ram_bytes": {\n', _join(inner), "\n    }"))
    return String("{\n", _join(members), "\n  }")


# -----------------------------------------------------------------------------
# Helpers of the decoder. Every refusal is CORRUPT, in this release's words.
# -----------------------------------------------------------------------------


def _member(node: JsonValue, key: String) raises RecordError -> Optional[JsonValue]:
    """The member `key` of `object`, none when absent (a `null` is a value). A
    key given twice is refused, as serde refuses a duplicate field."""
    var index = -1
    var count = 0
    for i in range(len(node.obj_keys)):
        if node.obj_keys[i] == key:
            if index < 0:
                index = i
            count += 1
    if count > 1:
        raise RecordError.corrupt(String("duplicate field `", key, "`"))
    if index < 0:
        return None
    return Optional(node.children[index].copy())


def _need(node: JsonValue, key: String) raises RecordError -> JsonValue:
    var found = _member(node, key)
    if not found:
        raise RecordError.corrupt(String("missing field `", key, "`"))
    return found.take()


def _optional(node: JsonValue, key: String) raises RecordError -> Optional[JsonValue]:
    """The member `key`, none when it is absent or `null`."""
    var found = _member(node, key)
    if Bool(found) and found.value().kind == JSON_NULL:
        return None
    return found^


def _bool(value: JsonValue, key: String) raises RecordError -> Bool:
    if value.kind != JSON_BOOL:
        raise RecordError.corrupt(String("`", key, "` is not true or false"))
    return value.bool_val


def _text(value: JsonValue, key: String) raises RecordError -> String:
    if value.kind != JSON_STRING:
        raise RecordError.corrupt(String("`", key, "` is not a string"))
    return value.text


def _u64(value: JsonValue, key: String) raises RecordError -> UInt64:
    if value.kind != JSON_NUMBER or not value.is_integral_number():
        raise RecordError.corrupt(String("`", key, "` is not a whole number"))
    try:
        return parse_uint64_text(value.text)
    except:
        raise RecordError.corrupt(String("`", key, "` is not a number that fits 64 bits"))


def _u32(value: JsonValue, key: String) raises RecordError -> UInt32:
    var wide = _u64(value, key)
    if wide > 4294967295:
        raise RecordError.corrupt(String("`", key, "` does not fit 32 bits"))
    return UInt32(wide)


def _marker(item: JsonValue) raises RecordError -> Marker:
    if item.kind == JSON_STRING:
        if item.text == "swapped":
            return Marker.SWAPPED
        if item.text == "verified":
            return Marker.VERIFIED
        if item.text == "stopping":
            return Marker.STOPPING
    raise RecordError.corrupt("`markers` holds a word that is not swapped, verified or stopping")


def _text_or_none(node: JsonValue, key: String) raises RecordError -> Optional[String]:
    var found = _optional(node, key)
    if not found:
        return None
    return Optional(_text(found.value(), key))


def _instance_or_none(node: JsonValue, key: String) raises RecordError -> Optional[Instance]:
    var found = _optional(node, key)
    if not found:
        return None
    var word = _text(found.value(), key)
    var instance = Instance.from_letter(word)
    if not instance:
        raise RecordError.corrupt(String("`", key, "` is not \"a\" or \"b\""))
    return instance^


def _reload(value: JsonValue) raises RecordError -> Reload:
    if value.kind != JSON_OBJECT:
        raise RecordError.corrupt("`reload` is not an object")
    var reload = Reload()
    var `guard` = _member(value, "guard")
    if `guard`:
        reload.`guard` = _bool(`guard`.value(), "guard")
    var cap = _optional(value, "tree_list_ram_bytes")
    if cap:
        if cap.value().kind != JSON_OBJECT:
            raise RecordError.corrupt("`tree_list_ram_bytes` is not an object")
        reload.tree_list_ram_bytes = ListCap(
            _u64(_need(cap.value(), "from"), "from"),
            _u64(_need(cap.value(), "to"), "to"),
            _text(_need(cap.value(), "control_socket"), "control_socket"),
            _text_or_none(cap.value(), "mount"),
        )
    return reload^
