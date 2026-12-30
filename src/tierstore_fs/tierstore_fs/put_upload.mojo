# =============================================================================
# put_upload.mojo: the upload of a commit (the Rust release's
# crates/tierstore/src/server/treefs/put/upload.rs and commit.rs's
# `PutOutcome`).
#
# A commit's bytes are put by the cache, which reads the staged file once,
# hashing and storing it in one pass while it streams it upstream, create-only
# and with its checksum. The cache answers each try with one JSON line,
# `{"ok":bool,"created":bool,"error":"word"}`; `read_answer` says what it
# comes to. `upload` asks again, after `pause_before`, while the answer says
# the upstream failed and the commit's deadline leaves time; the deadline
# passed is `UPSTREAM`. `PutClient` is the cache's side of a try (what asks
# it, and how long a try may wait for the answer); the pauses are `Ticks`'.
# =============================================================================

from std.collections import Optional

from json import parse_json_value
from tierstore_trees.seams import Ticks
from tstr_codec import TreeDigest
import log as log
from log import ArgStr

comptime FIRST_PAUSE_MS: UInt64 = 100
"""The pause before the second try."""
comptime MOST_PAUSE_MS: UInt64 = 5_000
"""The longest pause between two tries."""


@fieldwise_init
struct PutOutcome(Equatable, ImplicitlyCopyable, Movable, Writable):
    """What the upstream answered a commit's put."""

    var value: Int

    comptime CREATED = PutOutcome(0)
    """The object was created."""
    comptime ALREADY_STORED = PutOutcome(1)
    """The key held these bytes already."""
    comptime EXISTS_DIFFERENT = PutOutcome(2)
    """The key holds other bytes."""
    comptime CHECKSUM = PutOutcome(3)
    """The upstream refused the bytes for their checksum."""
    comptime TOO_LARGE = PutOutcome(4)
    """The upstream refused an object that large."""
    comptime UPSTREAM = PutOutcome(5)
    """The put did not finish."""

    def __eq__(self, other: PutOutcome) -> Bool:
        return self.value == other.value

    def __ne__(self, other: PutOutcome) -> Bool:
        return self.value != other.value

    def write_to[W: Writer](self, mut writer: W):
        if self.value == 0:
            writer.write("Created")
        elif self.value == 1:
            writer.write("AlreadyStored")
        elif self.value == 2:
            writer.write("ExistsDifferent")
        elif self.value == 3:
            writer.write("Checksum")
        elif self.value == 4:
            writer.write("TooLarge")
        else:
            writer.write("Upstream")


@fieldwise_init
struct Tried(Equatable, ImplicitlyCopyable, Movable, Writable):
    """What one answer of the cache comes to: an outcome, or a try again."""

    var again: Bool
    var outcome: PutOutcome

    @staticmethod
    def done(outcome: PutOutcome) -> Tried:
        """The upload ends with `outcome`."""
        return Tried(False, outcome)

    @staticmethod
    def ask_again() -> Tried:
        """The upstream failed: ask again."""
        return Tried(True, PutOutcome.UPSTREAM)

    def __eq__(self, other: Tried) -> Bool:
        return self.again == other.again and (self.again or self.outcome == other.outcome)

    def __ne__(self, other: Tried) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        if self.again:
            writer.write("Again")
        else:
            writer.write("Done(", self.outcome, ")")


def _warn(text: String):
    log.warn["tierstore fs: {}", "tierstore_fs"](ArgStr(text))


def read_answer(line: String) -> Tried:
    """What the cache's answer `line` comes to: `ok` true is `CREATED` if
    `created`, else `ALREADY_STORED`; `ok` false is the outcome of its
    `error` word (`exists_different`, `checksum`, `toolarge`), and
    `upstream` is a try again; any other word, and a line that is no answer
    (a refusal of the put, `refused <why>`), is said and is `UPSTREAM`."""
    try:
        var answer = parse_json_value(line)
        var ok = answer.get("ok")
        if not ok.is_bool():
            raise Error("no ok")
        if ok.as_bool():
            if answer.has("created"):
                var created = answer.get("created")
                if not created.is_bool():
                    raise Error("created is not a bool")
                if created.as_bool():
                    return Tried.done(PutOutcome.CREATED)
            return Tried.done(PutOutcome.ALREADY_STORED)
        var word = String()
        if answer.has("error"):
            var error = answer.get("error")
            if not error.is_string():
                raise Error("error is not a string")
            word = error.as_string()
        if word == "exists_different":
            return Tried.done(PutOutcome.EXISTS_DIFFERENT)
        if word == "checksum":
            return Tried.done(PutOutcome.CHECKSUM)
        if word == "toolarge":
            return Tried.done(PutOutcome.TOO_LARGE)
        if word == "upstream":
            return Tried.ask_again()
        _warn(String("the put failed: ", word))
        return Tried.done(PutOutcome.UPSTREAM)
    except:
        _warn(String("the cache's answer to a put is not one: ", line))
        return Tried.done(PutOutcome.UPSTREAM)


def pause_before(tries: UInt32, sha256: TreeDigest) -> UInt64:
    """The milliseconds to wait before the try after `tries` tries: 100 ms
    doubled each try up to 5 s, half of it always and the rest spread by the
    digest, so that the commits of many files do not ask together."""
    var shift = min(Int(tries), 16)
    var full = min(FIRST_PAUSE_MS * (UInt64(1) << UInt64(shift)), MOST_PAUSE_MS)
    var half = full // 2
    var spread = UInt64(sha256.byte(Int(tries % 32))) * UInt64(sha256.byte(31))
    return half + half * spread // (255 * 255)


trait PutClient(Movable):
    """What asks the cache to put a staged file."""

    def put(mut self, key: String, sha256: String, size: UInt64, path: String, wait_ms: UInt64) -> Optional[String]:
        """The cache's answer line to the put of the staged file at `path` as
        `key`, or none if the cache did not answer within `wait_ms` (or is
        not read-write)."""
        ...


def upload[C: PutClient, T: Ticks](
    mut client: C,
    mut ticks: T,
    key: String,
    sha256: TreeDigest,
    size: UInt64,
    path: String,
    deadline_ms: UInt64,
    most_ms: UInt64,
) -> PutOutcome:
    """Puts the staged file at `path` as `key` until an answer ends it or
    `deadline_ms` (on `ticks`) leaves no time for the next try; each try
    waits at most `most_ms` for its answer."""
    var hex = sha256.hex()
    var tries = UInt32(0)
    while True:
        var now = ticks.now_ms()
        var left = min(deadline_ms - now if deadline_ms > now else 0, most_ms)
        var answer = client.put(key, hex, size, path, left)
        var tried: Tried
        if answer:
            tried = read_answer(answer.value())
        else:
            _warn(String("the put of ", key, ": the cache did not answer"))
            tried = Tried.ask_again()
        if not tried.again:
            return tried.outcome
        var pause = pause_before(tries, sha256)
        if ticks.now_ms() + pause >= deadline_ms:
            _warn(String("the put of ", key, " did not finish by its deadline"))
            return PutOutcome.UPSTREAM
        ticks.sleep_ms(pause)
        tries += 1
