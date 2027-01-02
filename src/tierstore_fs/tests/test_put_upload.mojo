# =============================================================================
# test_put_upload.mojo: the upload of a commit: the cache's answers, the
# pauses between tries and the deadline (the Rust release's
# crates/tierstore/src/server/treefs/put/upload_tests.rs).
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_true

from tierstore_trees import VirtualTicks
from tstr_codec import TreeDigest

from tierstore_fs.put_upload import PutClient, PutOutcome, Tried, pause_before, read_answer, upload

comptime HEX = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"


struct Answers(PutClient):
    """A cache that gives its answers in turn (none: no answer in time), and
    notes the wait of each try."""

    var answers: List[Optional[String]]
    var waits: List[UInt64]

    def __init__(out self):
        self.answers = List[Optional[String]]()
        self.waits = List[UInt64]()

    def put(mut self, key: String, sha256: String, size: UInt64, path: String, wait_ms: UInt64) -> Optional[String]:
        self.waits.append(wait_ms)
        return self.answers.pop(0)


def _digest(fill: UInt8) -> TreeDigest:
    var bytes = List[UInt8](length=32, fill=fill)
    return TreeDigest.from_bytes(Span(bytes)).value()


def test_each_answer_of_the_cache_comes_to_its_outcome() raises:
    """Each answer of the cache comes to the outcome of the Rust release:
    created, stored already (with and without `created`), each final error
    word, `upstream` asked again, and an unknown word, an empty line, a
    refusal of the put, a line that is not an object and members of the
    wrong type each the upstream's failure. Catches: an answer read as
    another outcome, such as other bytes read as stored."""
    assert_equal(read_answer('{"ok":true,"created":true}'), Tried.done(PutOutcome.CREATED))
    assert_equal(read_answer('{"ok":true,"created":false}'), Tried.done(PutOutcome.ALREADY_STORED))
    assert_equal(read_answer('{"ok":true}'), Tried.done(PutOutcome.ALREADY_STORED))
    assert_equal(read_answer('{"ok":false,"error":"exists_different"}'), Tried.done(PutOutcome.EXISTS_DIFFERENT))
    assert_equal(read_answer('{"ok":false,"error":"checksum"}'), Tried.done(PutOutcome.CHECKSUM))
    assert_equal(read_answer('{"ok":false,"error":"toolarge"}'), Tried.done(PutOutcome.TOO_LARGE))
    assert_equal(read_answer('{"ok":false,"error":"upstream"}'), Tried.ask_again())
    assert_equal(read_answer('{"ok":false,"error":"stage"}'), Tried.done(PutOutcome.UPSTREAM))
    assert_equal(read_answer('{"ok":false}'), Tried.done(PutOutcome.UPSTREAM))
    assert_equal(read_answer(""), Tried.done(PutOutcome.UPSTREAM))
    assert_equal(read_answer("refused the key is not under a prefix"), Tried.done(PutOutcome.UPSTREAM))
    assert_equal(read_answer("[true]"), Tried.done(PutOutcome.UPSTREAM))
    assert_equal(read_answer('{"ok":1}'), Tried.done(PutOutcome.UPSTREAM))
    assert_equal(read_answer('{"ok":true,"created":1}'), Tried.done(PutOutcome.UPSTREAM))
    assert_equal(read_answer('{"ok":false,"error":1}'), Tried.done(PutOutcome.UPSTREAM))
    assert_true(Tried.ask_again() != Tried.done(PutOutcome.UPSTREAM))
    assert_equal(String(Tried.ask_again()), "Again")
    var said = List[String]()
    for value in range(6):
        said.append(String(Tried.done(PutOutcome(value))))
    assert_equal(said[0], "Done(Created)")
    assert_equal(said[1], "Done(AlreadyStored)")
    assert_equal(said[2], "Done(ExistsDifferent)")
    assert_equal(said[3], "Done(Checksum)")
    assert_equal(said[4], "Done(TooLarge)")
    assert_equal(said[5], "Done(Upstream)")


def test_the_pause_doubles_to_a_ceiling_and_is_spread_by_the_digest() raises:
    """The pause is half of 100 ms doubled each try, up to 5 s, and the
    rest spread by the digest: a digest of zeros waits the half, one of
    0xff bytes the whole; a try count past 16 doubles no more. Catches: the
    commits of many files asking the upstream together, or a pause that
    grows without bound."""
    var zeros = _digest(0)
    var full = _digest(0xFF)
    assert_equal(pause_before(0, zeros), 50)
    assert_equal(pause_before(0, full), 100)
    assert_equal(pause_before(1, full), 200)
    assert_equal(pause_before(5, full), 3200)
    assert_equal(pause_before(6, full), 5000)
    assert_equal(pause_before(6, zeros), 2500)
    assert_equal(pause_before(4_000_000_000, full), 5000)
    var hello = TreeDigest.from_hex(HEX)
    # Byte 1 of hello's digest is 0xf2 and byte 31 is 0x24: 100 + 100 * 0xf2 * 0x24 / 65025.
    assert_equal(pause_before(1, hello), 113)


def test_an_upload_asks_again_while_the_upstream_fails_and_its_deadline_leaves_time() raises:
    """An upload asks again after its pause while the answer is `upstream`
    or none, each try waiting no longer than the deadline leaves or the
    most a try waits, and gives the outcome of the first final answer.
    Catches: a commit failed for one upstream error, or a try that waits
    past the commit's deadline."""
    var client = Answers()
    client.answers.append(Optional(String('{"ok":false,"error":"upstream"}')))
    client.answers.append(Optional[String](None))
    client.answers.append(Optional(String('{"ok":true,"created":true}')))
    var ticks = VirtualTicks(1000)
    var digest = _digest(0)
    var outcome = upload(client, ticks, "cas/b/1/n/a", digest, 5, "/stage/x", 10_000, 4_000)
    assert_equal(outcome, PutOutcome.CREATED)
    assert_equal(len(client.waits), 3)
    assert_equal(client.waits[0], 4_000)
    assert_equal(client.waits[1], 4_000)
    assert_equal(len(ticks.sleeps), 2)
    assert_equal(ticks.sleeps[0], 50)
    assert_equal(ticks.sleeps[1], 100)


def test_an_upload_ends_at_its_deadline() raises:
    """An upload whose next pause would reach its deadline ends with the
    upstream's failure; a try near the deadline waits only what is left.
    Catches: a commit that outlives its deadline, holding the job's
    rename."""
    var client = Answers()
    client.answers.append(Optional(String('{"ok":false,"error":"upstream"}')))
    client.answers.append(Optional(String('{"ok":false,"error":"upstream"}')))
    var ticks = VirtualTicks(1000)
    var outcome = upload(client, ticks, "k", _digest(0), 5, "/p", 1_100, 4_000)
    assert_equal(outcome, PutOutcome.UPSTREAM)
    assert_equal(client.waits[0], 100)
    assert_equal(client.waits[1], 50)
    assert_equal(len(ticks.sleeps), 1)
    var late = Answers()
    late.answers.append(Optional(String('{"ok":false,"error":"upstream"}')))
    var past = VirtualTicks(2000)
    assert_equal(upload(late, past, "k", _digest(0), 5, "/p", 1_100, 4_000), PutOutcome.UPSTREAM)
    assert_equal(late.waits[0], 0)


def test_a_pause_past_the_clock_s_last_millisecond_ends_at_the_deadline() raises:
    """A pause that would run past the clock's last millisecond ends the
    upload at its deadline, the end of the pause held there and not wrapped
    round to a time before the deadline. Catches: an upload near the end of
    the clock that pauses and asks again past its deadline."""
    var client = Answers()
    client.answers.append(Optional(String('{"ok":false,"error":"upstream"}')))
    client.answers.append(Optional(String('{"ok":true,"created":true}')))
    var ticks = VirtualTicks(UInt64.MAX - 10)
    var outcome = upload(client, ticks, "k", _digest(0), 5, "/p", UInt64.MAX, 4_000)
    assert_equal(outcome, PutOutcome.UPSTREAM)
    assert_equal(len(client.waits), 1)
    assert_equal(client.waits[0], 10)
    assert_equal(len(ticks.sleeps), 0)


def test_an_answer_with_a_member_of_the_wrong_type_is_no_answer() raises:
    """A member of the wrong type makes the line no answer, the upstream's
    failure, whatever `ok` says: a `created` that is not a bool beside an
    `upstream` error, and an `error` that is not a string beside `ok` true.
    Catches: a broken answer taken as a try again or as stored, where the
    Rust release reads it as no answer."""
    assert_equal(read_answer('{"ok":false,"created":1,"error":"upstream"}'), Tried.done(PutOutcome.UPSTREAM))
    assert_equal(read_answer('{"ok":true,"error":1}'), Tried.done(PutOutcome.UPSTREAM))


def main() raises:
    test_each_answer_of_the_cache_comes_to_its_outcome()
    test_the_pause_doubles_to_a_ceiling_and_is_spread_by_the_digest()
    test_an_upload_asks_again_while_the_upstream_fails_and_its_deadline_leaves_time()
    test_an_upload_ends_at_its_deadline()
    test_a_pause_past_the_clock_s_last_millisecond_ends_at_the_deadline()
    test_an_answer_with_a_member_of_the_wrong_type_is_no_answer()
