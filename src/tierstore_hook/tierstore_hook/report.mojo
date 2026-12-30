# =============================================================================
# report.mojo: the exit status and the JSON object a step writes as the last
# line of its standard output (the Rust release's
# crates/tierstore/src/server/update_hook/report.rs).
#
#   {"class":"release","promotion_pending":false,"reason":"...",
#    "retry_after_secs":300,"reversible":true,"detail":"..."}
#
# `class`, `reversible` and `promotion_pending` are always there; the others
# when set. The keys are written in byte order, as the Rust release's
# `serde_json` map writes them. The updater reads the line leniently (a
# missing or malformed line is `{}`); this module writes it in the shape the
# contract names, so the updater never has to guess. The phase is the
# updater's to assign: the hook says only the class, and whether it can still
# undo.
#
# `Done` is the end of a step: its exit status and its line. Fallible step
# code raises it. Rust's `From<PortError>`, `From<RecordError>` and
# `From<Invalid>` are the `done()` methods of those types.
# =============================================================================

from json import write_json_string, write_u64_dec
from tierstore_config.units import quoted

comptime MAX_REASON_LEN = 64
"""The longest `reason` token."""


def is_reason_token(reason: String) -> Bool:
    """Whether `reason` is a token the updater accepts: lowercase letters,
    digits and `_`, one to `MAX_REASON_LEN` bytes."""
    var bytes = reason.as_bytes()
    if len(bytes) < 1 or len(bytes) > MAX_REASON_LEN:
        return False
    for i in range(len(bytes)):
        var b = bytes[i]
        var lower = b >= 97 and b <= 122
        var digit = b >= 48 and b <= 57
        if not (lower or digit or b == 95):
            return False
    return True


struct Class(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """Whom a failure is blamed on (it decides whether the fleet rolls
    back)."""

    var _id: UInt8

    comptime RELEASE = Class(id=UInt8(0))
    """The new version is wrong. The default."""
    comptime ENVIRONMENT = Class(id=UInt8(1))
    """The host or something shared failed; the release may be fine."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: Class) -> Bool:
        return self._id == other._id

    def __ne__(self, other: Class) -> Bool:
        return self._id != other._id

    def as_str(self) -> String:
        """The word in the JSON."""
        if self._id == 0:
            return "release"
        return "environment"

    def write_to[W: Writer](self, mut writer: W):
        """The word in the JSON."""
        writer.write(self.as_str())


struct Reason(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The machine-readable reasons this hook gives. A closed set, so a token
    cannot be misspelt or too long; a test checks every one against
    `is_reason_token`."""

    var _id: UInt8
    comptime BAD_ARGS = Reason(id=UInt8(0))
    """The command line was refused."""
    comptime BAD_PARAMS = Reason(id=UInt8(1))
    """The `--params` file was unreadable or wrong, or the params do not fit
    the step: `prepare` without `config_file`, params that name another update
    than the one on record, or a `rollback` that needs a previous release and
    has none."""
    comptime LOCKED = Reason(id=UInt8(2))
    """Another step holds the lock of the state directory."""
    comptime STATE_INVALID = Reason(id=UInt8(3))
    """The record is not as the hook requires."""
    comptime OUT_OF_ORDER = Reason(id=UInt8(4))
    """The step does not follow from the record: in this release, a `prepare`
    while an update is past its cutover; `cutover` before `prepare`, and so
    on, are steps of the Rust release."""
    comptime NOT_VERIFIED = Reason(id=UInt8(5))
    """`cleanup` before a `verify` succeeded."""
    comptime COMMITTED = Reason(id=UInt8(6))
    """`rollback` after `cleanup` began: nothing can be undone. A `prepare`
    after `cleanup` began finishes the committed update first, as the Rust
    release's `cleanup` does, and goes on."""
    comptime NOT_CONFIRMED = Reason(id=UInt8(7))
    """`cleanup` could not confirm, freshly, that the new release serves: nothing was committed."""
    comptime HOST_NOT_READY = Reason(id=UInt8(8))
    """The host cannot take the update now (exit 75): both instances run, or a
    first install waits for a program of a unit that is not installed yet."""
    comptime DRAINING = Reason(id=UInt8(9))
    """An instance that gave its sockets away is still draining (exit 75): a
    `rollback` waits for it, and hostkeeper asks again soon."""
    comptime NOT_READY = Reason(id=UInt8(10))
    """No instance answered `/readyz` with 200 on the public port."""
    comptime PROBE_FAILED = Reason(id=UInt8(11))
    """The public port was never answered by the release with the version it
    must report."""
    comptime WRONG_BUILD = Reason(id=UInt8(12))
    """`verify`: the build gauge on the public port is not the target version."""
    comptime HANDOFF_NOT_CONFIGURED = Reason(id=UInt8(13))
    """`prepare`: the node's configuration file is not TOML, or its
    `server.handoff_socket` is an empty string or not a string (when the hot
    tier is not a directory), so it names no socket for the new instance to
    take the old one's by. A `server.handoff_socket` that is left out is not
    this: the release's default socket is used."""
    comptime CONFIG_MISSING = Reason(id=UInt8(14))
    """`prepare`: there is no configuration file at the path `config_file`
    names."""
    comptime CONFIG_REFUSED = Reason(id=UInt8(15))
    """`prepare`: the staged release or the previous one refuses the node's
    configuration when it checks it, so a start or a rollback onto it would
    fail."""
    comptime SERVICE_MANAGER_UNKNOWN = Reason(id=UInt8(16))
    """The params name a service manager this hook does not drive."""
    comptime NO_PREVIOUS_RELEASE = Reason(id=UInt8(17))
    """`rollback` of a first install: there is no release to go back to; what
    `cutover` started is stopped."""
    comptime UNIT_FAILED = Reason(id=UInt8(18))
    """A unit could not be started, stopped or asked."""
    comptime STATE_IO = Reason(id=UInt8(19))
    """The record or a start marker could not be read or written."""
    comptime HOST_FAILED = Reason(id=UInt8(20))
    """The host could not be asked."""
    comptime MODE_UNSUPPORTED = Reason(id=UInt8(21))
    """`prepare`: the node's file has an `fs` interface and the update cannot
    hand its mount over, or the node still runs the two-process layout.
    Nothing is recorded, started or stopped."""
    comptime PROVIDER_REFUSED = Reason(id=UInt8(22))
    """`verify`: the node's mount provider refused a call of the mount check."""
    comptime MOUNTED_TREE_WRONG = Reason(id=UInt8(23))
    """`verify`: a tree the node's mount provider placed for the mount check was
    read back wrong."""
    comptime PROVIDER_BUSY = Reason(id=UInt8(24))
    """`verify`: the node's mount provider answered a call of the mount check
    `UNAVAILABLE` (exit 75): the host, not the release."""
    comptime COUNT = 25
    """How many reasons there are."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: Reason) -> Bool:
        return self._id == other._id

    def __ne__(self, other: Reason) -> Bool:
        return self._id != other._id

    @staticmethod
    def all() -> List[Reason]:
        """Every reason, in the order of the Rust release's `Reason::ALL`."""
        var reasons = List[Reason]()
        for i in range(Reason.COUNT):
            reasons.append(Reason(id=UInt8(i)))
        return reasons^

    def as_str(self) -> String:
        """The token in the JSON."""
        if self._id == 0:
            return "bad_args"
        if self._id == 1:
            return "bad_params"
        if self._id == 2:
            return "locked"
        if self._id == 3:
            return "state_invalid"
        if self._id == 4:
            return "out_of_order"
        if self._id == 5:
            return "not_verified"
        if self._id == 6:
            return "committed"
        if self._id == 7:
            return "not_confirmed"
        if self._id == 8:
            return "host_not_ready"
        if self._id == 9:
            return "draining"
        if self._id == 10:
            return "not_ready"
        if self._id == 11:
            return "probe_failed"
        if self._id == 12:
            return "wrong_build"
        if self._id == 13:
            return "handoff_not_configured"
        if self._id == 14:
            return "config_missing"
        if self._id == 15:
            return "config_refused"
        if self._id == 16:
            return "service_manager_unknown"
        if self._id == 17:
            return "no_previous_release"
        if self._id == 18:
            return "unit_failed"
        if self._id == 19:
            return "state_io"
        if self._id == 20:
            return "host_failed"
        if self._id == 21:
            return "mode_unsupported"
        if self._id == 22:
            return "provider_refused"
        if self._id == 23:
            return "mounted_tree_wrong"
        return "provider_busy"

    def class_(self) -> Class:
        """Whom the reason blames: the host, the node's configuration and the
        hook's own inputs are `environment`; what the new release (or its
        package) does or does not do is `release`."""
        var id = Int(self._id)
        if id <= 3 or id == 8 or id == 9 or (id >= 13 and id <= 15) or (id >= 18 and id <= 21) or id == 24:
            return Class.ENVIRONMENT
        return Class.RELEASE

    def write_to[W: Writer](self, mut writer: W):
        """The token."""
        writer.write(self.as_str())


struct Report(Copyable, Movable, Writable):
    """What a step tells the updater besides its exit code."""

    var class_: Class
    """Whom a failure is blamed on."""
    var reason: Optional[Reason]
    """A short token; prose goes in `detail`."""
    var retry_after_secs: Optional[UInt64]
    """With exit 75: when the updater may order the host again."""
    var reversible: Bool
    """Whether the hook can still undo what it has done. `False` is the
    commit."""
    var promotion_pending: Bool
    """Set by `verify`: serving, but not yet fully its own."""
    var detail: Optional[String]
    """A short text for the log and the alert."""

    def __init__(
        out self,
        class_: Class,
        reason: Optional[Reason],
        retry_after_secs: Optional[UInt64],
        reversible: Bool,
        promotion_pending: Bool,
        detail: Optional[String],
    ):
        self.class_ = class_
        self.reason = reason
        self.retry_after_secs = retry_after_secs
        self.reversible = reversible
        self.promotion_pending = promotion_pending
        self.detail = detail.copy()

    def to_line(self) -> String:
        """The line to print: one JSON object, no newline. Keys are in byte
        order: `class`, `detail`, `promotion_pending`, `reason`,
        `retry_after_secs`, `reversible`."""
        var buf = List[UInt8]()
        buf.extend('{"class":'.as_bytes())
        write_json_string(buf, self.class_.as_str())
        if self.detail:
            buf.extend(',"detail":'.as_bytes())
            write_json_string(buf, self.detail.value())
        buf.extend(',"promotion_pending":'.as_bytes())
        buf.extend(_bool_text(self.promotion_pending).as_bytes())
        if self.reason:
            buf.extend(',"reason":'.as_bytes())
            write_json_string(buf, self.reason.value().as_str())
        if self.retry_after_secs:
            buf.extend(',"retry_after_secs":'.as_bytes())
            write_u64_dec(buf, self.retry_after_secs.value())
        buf.extend(',"reversible":'.as_bytes())
        buf.extend(_bool_text(self.reversible).as_bytes())
        buf.append(0x7D)
        return String(unsafe_from_utf8=Span(buf))

    def write_to[W: Writer](self, mut writer: W):
        """The last line."""
        writer.write(self.to_line())


def _bool_text(value: Bool) -> String:
    """`true` or `false`, as JSON spells them."""
    if value:
        return "true"
    return "false"


struct Outcome(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """How a step ended, as hostkeeper reads it. This hook never halts: a
    record it cannot trust is exit 1, and hostkeeper decides what that means
    for its `rollback`."""

    var _id: UInt8

    comptime SUCCESS = Outcome(id=UInt8(0))
    """Exit 0."""
    comptime FAILURE = Outcome(id=UInt8(1))
    """Exit 1."""
    comptime DEFERRED = Outcome(id=UInt8(2))
    """Exit 75: not now; nothing irreversible was done by this run, try the
    step again later."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: Outcome) -> Bool:
        return self._id == other._id

    def __ne__(self, other: Outcome) -> Bool:
        return self._id != other._id

    def code(self) -> Int:
        """The status a step exits with."""
        if self._id == 0:
            return 0
        if self._id == 1:
            return 1
        return 75

    def write_to[W: Writer](self, mut writer: W):
        """The exit status."""
        writer.write(self.code())


struct Done(Copyable, Movable, Writable):
    """How a step ended and what it tells the updater."""

    var outcome: Outcome
    """The exit status."""
    var report: Report
    """The last line."""

    def __init__(out self, outcome: Outcome, report: Report):
        self.outcome = outcome
        self.report = report.copy()

    @staticmethod
    def _with(outcome: Outcome, reason: Optional[Reason], detail: String) -> Done:
        var class_ = Class.RELEASE
        if reason:
            class_ = reason.value().class_()
        return Done(
            outcome,
            Report(class_, reason, Optional[UInt64](), True, False, Optional(detail)),
        )

    @staticmethod
    def ok(detail: String) -> Done:
        """Success, with a text for the log."""
        return Done._with(Outcome.SUCCESS, Optional[Reason](), detail)

    @staticmethod
    def fail(reason: Reason, detail: String) -> Done:
        """Failure (exit 1) with a reason and a text; the class follows the
        reason."""
        return Done._with(Outcome.FAILURE, Optional(reason), detail)

    @staticmethod
    def deferred(reason: Reason, detail: String, retry_after_secs: UInt64) -> Done:
        """Deferred (exit 75): not now; hostkeeper runs the step again after
        `retry_after_secs`."""
        var done = Done._with(Outcome.DEFERRED, Optional(reason), detail)
        done.report.retry_after_secs = Optional(retry_after_secs)
        return done^

    def led_by(self, first: String) -> Done:
        """The same, with `first` before its detail, when there is anything to
        say first."""
        var done = self.copy()
        if first.byte_length() > 0:
            done.report.detail = Optional(String(first, "; ", self.detail_text()))
        return done^

    def detail_text(self) -> String:
        """The detail, or an empty text when there is none."""
        if self.report.detail:
            return self.report.detail.value()
        return String()

    def write_to[W: Writer](self, mut writer: W):
        """`<exit status> <reason or -> <detail>`, for test messages."""
        writer.write(self.outcome.code(), " ")
        if self.report.reason:
            writer.write(self.report.reason.value())
        else:
            writer.write("-")
        writer.write(" ", self.detail_text())


def debug_option(value: Optional[String]) -> String:
    """`value` as Rust's `{:?}` writes an `Option<&str>`: `Some("...")` with
    the text quoted, or `None`."""
    if value:
        return String("Some(", quoted(value.value()), ")")
    return "None"
