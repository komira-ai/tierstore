# =============================================================================
# look.mojo: the looks at the service that both arms make, over the instances'
# answers and the clock of the ports alone: `/readyz` of the public port, the
# build gauge of `/metricz` through it, and what a step makes of a start.
#
# Ports `look.rs` and `probe.rs` of the Rust release
# (crates/tierstore/src/server/update_hook/), without
# `tree_list_ram_bytes_of`, which the steps of this release do not use.
# `Look { config }` of the Rust release is the `config` argument of each
# function: `None` asks for the build alone.
# =============================================================================

from std.collections import Optional

from .ports import Answers, PUBLIC_PORT, Reply
from .report import Done, Reason

comptime POLL_INTERVAL_MS: UInt64 = 1000
"""The time between two looks, in milliseconds."""
comptime READY_ATTEMPTS = 1000
"""How many looks a step gives a release it started to answer: `/readyz`, and,
after a start, the build gauge naming the release. A new instance answers only
once it has opened its local cache, and in a hand-over the old instance
answers until then, so this is the bound of the start itself."""
comptime PROBE_ATTEMPTS = 60
"""How many looks a probe of the build makes."""
comptime PROBE_HITS = 3
"""How many answers in a row by the expected version a probe needs."""

comptime _BUILD_SERIES = "tierstore_build_info{"
comptime _CONFIG_SERIES = "tierstore_config_info{"


struct CacheMode(Copyable, Equatable, ImplicitlyCopyable, Movable, Writable):
    """The mode a cache node's cache says it is in."""

    var _id: UInt8

    comptime READ_ONLY = CacheMode(id=UInt8(0))
    """`ready read-only`: the instance serves and does not write; it does not
    hold the lock."""
    comptime READ_WRITE = CacheMode(id=UInt8(1))
    """`ready read-write`: it holds the lock."""
    comptime PLAIN = CacheMode(id=UInt8(2))
    """`ready`: a node with no cache lock (a storage node), which says no
    mode."""

    def __init__(out self, *, id: UInt8):
        self._id = id

    def __eq__(self, other: CacheMode) -> Bool:
        return self._id == other._id

    def __ne__(self, other: CacheMode) -> Bool:
        return self._id != other._id

    def write_to[W: Writer](self, mut writer: W):
        """The words of the `/readyz` body."""
        if self._id == 0:
            writer.write("ready read-only")
        elif self._id == 1:
            writer.write("ready read-write")
        else:
            writer.write("ready")


def readiness(reply: Optional[Reply]) -> Optional[CacheMode]:
    """The mode in a `/readyz` answer; none when the instance is not ready: no
    answer, a status other than 200 (draining is 503), or a body that is none
    of the three."""
    if not reply:
        return None
    ref answer = reply.value()
    if answer.status != 200:
        return None
    var body = String(answer.body.strip())
    if body == "ready read-only":
        return CacheMode.READ_ONLY
    if body == "ready read-write":
        return CacheMode.READ_WRITE
    if body == "ready":
        return CacheMode.PLAIN
    return None


@fieldwise_init
struct Build(Copyable, Equatable, Movable, Writable):
    """The `tierstore_build_info` gauge of an instance."""

    var version: String
    """The `version` label."""
    var commit: Optional[String]
    """The `commit` label, when there is one."""
    var slot: Optional[UInt16]
    """The `slot` label, when the build says it; the hook does not read it."""

    def is_version(self, version: String) -> Bool:
        """Whether this build runs `version`: the crate version the gauge
        names, or that, `+` and the commit (the form hostkeeper's versions
        take)."""
        if self.version == version:
            return True
        if self.commit:
            return String(self.version, "+", self.commit.value()) == version
        return False


def _label(labels: String, name: String) -> Optional[String]:
    """The value of the label `name` in the text between the braces of a
    sample."""
    var needle = String(name, '="')
    var at = labels.find(needle).or_else(-1)
    if at < 0:
        return None
    var start = at + needle.byte_length()
    var rest = String(labels[byte=start:])
    var end = rest.find('"').or_else(-1)
    if end < 0:
        return None
    return String(rest[byte=0:end])


def _braced(line: String) -> Optional[String]:
    """The text between the first `{` of `line` and the first `}` after it.
    `line` is a series line, which starts with its name and `{`."""
    var open = line.find("{").or_else(-1)
    var rest = String(line[byte = open + 1 :])
    var close = rest.find("}").or_else(-1)
    if close < 0:
        return None
    return String(rest[byte=0:close])


def _series(metrics: String, prefix: String) -> Optional[String]:
    """The first line of `metrics` that starts with `prefix`, without a
    trailing carriage return."""
    for part in metrics.split("\n"):
        var line = String(part)
        if line.startswith(prefix):
            if line.endswith("\r"):
                return String(line[byte = 0 : line.byte_length() - 1])
            return line^
    return None


def _parse_u16(text: String) -> Optional[UInt16]:
    """A `u16` as Rust's `parse` reads it: digits, with an optional `+`."""
    var digits = text
    if digits.startswith("+"):
        var rest = String(digits[byte=1:])
        digits = rest^
    if digits.byte_length() == 0:
        return None
    var value = 0
    for byte in digits.as_bytes():
        if byte < 48 or byte > 57:
            return None
        value = value * 10 + Int(byte) - 48
        if value > 65535:
            return None
    return UInt16(value)


def build_of(metrics: String) -> Optional[Build]:
    """The build gauge in the text of `/metricz`; none if there is none or it
    names no version."""
    var line = _series(metrics, _BUILD_SERIES)
    if not line:
        return None
    var labels = _braced(line.value())
    if not labels:
        return None
    var version = _label(labels.value(), "version")
    if not version:
        return None
    var slot = Optional[UInt16](None)
    var slot_text = _label(labels.value(), "slot")
    if slot_text:
        slot = _parse_u16(slot_text.value())
    return Build(
        version=version.value(),
        commit=_label(labels.value(), "commit"),
        slot=slot,
    )


def config_of(metrics: String) -> Optional[String]:
    """The `sha256` label of the `tierstore_config_info` gauge in the text of
    `/metricz`: the digest of the configuration file the instance read at its
    start; none if there is no such sample (a release before the gauge, or a
    server not started from a file)."""
    var line = _series(metrics, _CONFIG_SERIES)
    if not line:
        return None
    var labels = _braced(line.value())
    if not labels:
        return None
    return _label(labels.value(), "sha256")


def _asked[P: Answers](mut ports: P, path: String) -> Optional[Reply]:
    """The answer of the public port to a request, none for no answer."""
    try:
        return Optional[Reply](ports.get(PUBLIC_PORT, path))
    except:
        return None


def ready[P: Answers](mut ports: P) -> Optional[CacheMode]:
    """One look at `/readyz` of the public port."""
    return readiness(_asked(ports, "/readyz"))


def answered_by[P: Answers](mut ports: P, version: String, config: Optional[String]) -> Bool:
    """Whether one request to the public port was answered by a build of
    `version` (that read the file whose digest is `config`, when there is
    one)."""
    var reply = _asked(ports, "/metricz")
    if not reply:
        return False
    ref answer = reply.value()
    if answer.status != 200:
        return False
    var build = build_of(answer.body)
    if not build or not build.value().is_version(version):
        return False
    if config:
        var seen = config_of(answer.body)
        return Bool(seen) and seen.value() == config.value()
    return True


def answers[P: Answers](mut ports: P, version: String, config: Optional[String]) -> Bool:
    """One look at `/readyz` and one request of the build: whether `version`
    (on the file of `config`) answers now. What a config update of a Mac asks
    before it hands over: its one process answers for itself, so one answer
    tells whether the image on the new file serves already."""
    if not ready(ports):
        return False
    return answered_by(ports, version, config)


def probe[P: Answers](mut ports: P, version: String, config: Optional[String]) -> Bool:
    """Whether `PROBE_HITS` requests in a row to the public port were answered
    by a build of `version`, within `PROBE_ATTEMPTS` looks."""
    var streak = 0
    for _ in range(PROBE_ATTEMPTS):
        if answered_by(ports, version, config):
            streak += 1
        else:
            streak = 0
        if streak >= PROBE_HITS:
            return True
        ports.pause_ms(POLL_INTERVAL_MS)
    return False


def _named(version: String, config: Optional[String]) -> String:
    """`version`, and the file it must have read when the look asks for one."""
    if config:
        return String(version, " on the configuration file of sha256 ", config.value())
    return version


def _not_answered_by(version: String, config: Optional[String]) -> Done:
    """The failure of a start whose release was not seen to serve."""
    return Done.fail(
        Reason.PROBE_FAILED,
        String("no request to port ", PUBLIC_PORT, " was answered by ", _named(version, config)),
    )


def serves[P: Answers](mut ports: P, version: String, config: Optional[String]) raises Done -> CacheMode:
    """Waits for `version` to serve, then probes for it: what a step does
    after it started a release. The wait is up to `READY_ATTEMPTS` looks for
    one that `/readyz` answers and the build gauge names `version`; then the
    probe needs `PROBE_HITS` answers in a row. `NOT_READY` when `/readyz` was
    never answered, `PROBE_FAILED` when it was and `version` was not seen to
    serve."""
    var answered = False
    for _ in range(READY_ATTEMPTS):
        var mode = ready(ports)
        if mode:
            answered = True
            if answered_by(ports, version, config):
                if probe(ports, version, config):
                    return mode.value()
                raise _not_answered_by(version, config)
        ports.pause_ms(POLL_INTERVAL_MS)
    if answered:
        raise _not_answered_by(version, config)
    raise Done.fail(Reason.NOT_READY, String("port ", PUBLIC_PORT, " does not answer /readyz"))


def observed[P: Answers](mut ports: P, version: String, config: Optional[String]) raises Done -> CacheMode:
    """One look at `/readyz`, then the probe for `version`, with no wait for
    `/readyz`: what `verify` observes. `NOT_READY` or `WRONG_BUILD` when it is
    not seen."""
    var mode = ready(ports)
    if not mode:
        raise Done.fail(Reason.NOT_READY, String("port ", PUBLIC_PORT, " does not answer /readyz"))
    if not probe(ports, version, config):
        raise Done.fail(
            Reason.WRONG_BUILD,
            String("port ", PUBLIC_PORT, " is not answered by ", _named(version, config)),
        )
    return mode.value()


def writable(mode: CacheMode, what: String, retry_secs: UInt64) raises Done -> CacheMode:
    """`mode` when the new release may be verified in it before the commit; a
    cache node whose cache is still read-only defers `verify` with `NOT_READY`
    and `retry_secs` instead: `what` serves, but its node's jobs cannot fill
    their trees yet. Nothing is recorded while it defers."""
    if mode == CacheMode.READ_ONLY:
        raise Done.deferred(
            Reason.NOT_READY,
            String(what, " serves read-only: its cache has not taken the write role yet"),
            retry_secs,
        )
    return mode


def verified(mode: CacheMode, version: String) -> Done:
    """The success of a `verify` that observed the new release in `mode`: a
    cache node that still serves read-only says `promotion_pending`, and
    hostkeeper runs `verify` again until it does not."""
    var pending = mode == CacheMode.READ_ONLY
    var done: Done
    if pending:
        done = Done.ok(String(version, " serves on port ", PUBLIC_PORT, " read-only: the promotion is pending"))
    else:
        done = Done.ok(String(version, " serves on port ", PUBLIC_PORT))
    done.report.promotion_pending = pending
    return done^
