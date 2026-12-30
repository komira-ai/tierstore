# =============================================================================
# test_front_polls.mojo: the loop of a thread of the front (front.mojo's
# `_serve_polls`) over a fake server whose polls fail or serve as the test
# says: the pause after a failed poll, and the settle and the stop that end
# it. Nothing sleeps: the fake's pause writes down how long it was asked to
# wait.
# =============================================================================

from std.memory import ArcPointer
from std.testing import assert_equal

from tierstore_front.front import _Polls, _Stop, _serve_polls
from tierstore_service import RequestGate


struct _Turns(_Polls):
    """A server whose every poll fails (`failing`) or serves, writing down
    each call of the loop in `said`. Once its pauses add up to `end_ms`
    (when `end_ms` > 0), or once it has polled `end_polls` times (when
    `end_polls` > 0), it settles the gate, or sets the stop when `by_stop`.
    It is drained once it has polled `drained_after` times after its
    drain began (`drained_after` < 0: at once)."""

    var said: List[String]
    var failing: Bool
    var gate: RequestGate
    var stop: ArcPointer[_Stop]
    var end_ms: Int
    var end_polls: Int
    var by_stop: Bool
    var drained_after: Int
    var paused_ms: Int
    var polls: Int
    var polls_draining: Int
    var draining: Bool

    def __init__(
        out self,
        failing: Bool,
        gate: RequestGate,
        stop: ArcPointer[_Stop],
        *,
        end_ms: Int = 0,
        end_polls: Int = 0,
        by_stop: Bool = False,
        drained_after: Int = -1,
    ):
        self.said = List[String]()
        self.failing = failing
        self.gate = gate.copy()
        self.stop = stop.copy()
        self.end_ms = end_ms
        self.end_polls = end_polls
        self.by_stop = by_stop
        self.drained_after = drained_after
        self.paused_ms = 0
        self.polls = 0
        self.polls_draining = 0
        self.draining = False

    def _end(mut self):
        if self.by_stop:
            _ = self.stop[].word.fetch_add(Int64(1))
        else:
            self.gate.settle()

    def poll(mut self) raises:
        self.said.append("poll")
        self.polls += 1
        if self.draining:
            self.polls_draining += 1
        if self.end_polls > 0 and self.polls == self.end_polls:
            self._end()
        if self.failing:
            raise Error("epoll_wait: Bad file descriptor")

    def begin_drain(mut self):
        self.said.append("drain")
        self.draining = True

    def is_drained(self) -> Bool:
        return self.drained_after < 0 or self.polls_draining >= self.drained_after

    def pause(mut self, ms: Int):
        self.said.append(String("pause ", ms))
        self.paused_ms += ms
        if self.end_ms > 0 and self.paused_ms == self.end_ms:
            self._end()


def _said(*words: String) -> List[String]:
    var out = List[String]()
    for w in words:
        out.append(String(w))
    return out^


def _text(said: List[String]) -> String:
    var out = String()
    for i in range(len(said)):
        if i > 0:
            out += ", "
        out += said[i]
    return out^


def test_a_poll_that_fails_every_time_is_followed_each_time_by_the_whole_pause() raises:
    """Every poll fails and `server.accept_pause` is 50 ms: each failed poll
    is followed by 50 ms of pause, in slices of at most the poll's 20 ms
    (20, 20, 10), before the next poll; after 150 ms of pause the gate
    settles and the loop begins the drain and ends, counting 3 failed polls.
    Catches: a loop that polls again at once after a failure (a core spent
    on a reactor that keeps failing), one that hides the failures, or one
    that waits less or more than the setting."""
    var gate = RequestGate()
    var stop = ArcPointer[_Stop](_Stop())
    var turns = _Turns(True, gate, stop, end_ms=150)
    var failed = _serve_polls(turns, gate, stop, 50)
    assert_equal(failed, 3)
    var once = List[String]()
    for _ in range(3):
        once.extend(_said("poll", "pause 20", "pause 20", "pause 10"))
    once.append("drain")
    assert_equal(_text(turns.said), _text(once))


def test_a_pause_of_the_least_setting_is_one_slice() raises:
    """`server.accept_pause` at its least, 1 ms: each failed poll is followed
    by one pause of 1 ms. Catches: a pause rounded down to none."""
    var gate = RequestGate()
    var stop = ArcPointer[_Stop](_Stop())
    var turns = _Turns(True, gate, stop, end_ms=2)
    assert_equal(_serve_polls(turns, gate, stop, 1), 2)
    assert_equal(_text(turns.said), "poll, pause 1, poll, pause 1, drain")


def test_a_poll_that_serves_is_followed_by_no_pause() raises:
    """Polls that serve: the loop polls again at once, with no pause, and
    counts no failure. Catches: a pause after every poll, which would slow
    a healthy front."""
    var gate = RequestGate()
    var stop = ArcPointer[_Stop](_Stop())
    var turns = _Turns(False, gate, stop, end_polls=3)
    assert_equal(_serve_polls(turns, gate, stop, 100), 0)
    assert_equal(_text(turns.said), "poll, poll, poll, drain")


def test_a_settle_during_the_pause_begins_the_drain_at_once() raises:
    """The gate settles after the first 20 ms of a 100 ms pause: the loop
    gives up the rest of the pause and begins the drain at once. Catches: a
    drain held back by a pause, as the Rust release's drain cuts its accept
    loop's."""
    var gate = RequestGate()
    var stop = ArcPointer[_Stop](_Stop())
    var turns = _Turns(True, gate, stop, end_ms=20)
    assert_equal(_serve_polls(turns, gate, stop, 100), 1)
    assert_equal(_text(turns.said), "poll, pause 20, drain")


def test_a_stop_during_the_pause_ends_the_loop_at_once() raises:
    """The front's stop comes after the first 20 ms of a 100 ms pause: the
    loop ends without the rest of the pause, and without a drain. Catches:
    a `Front.stop` held back by a pause."""
    var gate = RequestGate()
    var stop = ArcPointer[_Stop](_Stop())
    var turns = _Turns(True, gate, stop, end_ms=20, by_stop=True)
    assert_equal(_serve_polls(turns, gate, stop, 100), 1)
    assert_equal(_text(turns.said), "poll, pause 20")


def test_a_poll_that_fails_while_draining_is_paused_after_too() raises:
    """The gate has settled before the loop starts, and the server is
    drained only after two polls of its drain, each of which fails: the
    drain begins first, the first failed poll is followed by its pause, and
    the loop ends once the server is drained, counting both. Catches: a
    draining thread that spins on a failing reactor until its connections
    end."""
    var gate = RequestGate()
    gate.settle()
    var stop = ArcPointer[_Stop](_Stop())
    var turns = _Turns(True, gate, stop, drained_after=2)
    assert_equal(_serve_polls(turns, gate, stop, 50), 2)
    assert_equal(_text(turns.said), "drain, poll, pause 20, pause 20, pause 10, poll")


def main() raises:
    test_a_poll_that_fails_every_time_is_followed_each_time_by_the_whole_pause()
    test_a_pause_of_the_least_setting_is_one_slice()
    test_a_poll_that_serves_is_followed_by_no_pause()
    test_a_settle_during_the_pause_begins_the_drain_at_once()
    test_a_stop_during_the_pause_ends_the_loop_at_once()
    test_a_poll_that_fails_while_draining_is_paused_after_too()
