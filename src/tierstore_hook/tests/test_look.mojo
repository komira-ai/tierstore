# =============================================================================
# test_look.mojo: the looks at the public port (readiness, the build probe) and
# what a step makes of a start, over a port that answers `/readyz` and
# `/metricz` from a script of replies and counts its pauses (the Rust release's
# look_tests.rs and probe_tests.rs of
# crates/tierstore/src/server/update_hook/, without the test of the tree-list
# cap, which the steps of this release do not read).
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_false, assert_true

from tierstore_hook.look import (
    CacheMode,
    POLL_INTERVAL_MS,
    PROBE_ATTEMPTS,
    PROBE_HITS,
    READY_ATTEMPTS,
    answered_by,
    answers,
    build_of,
    config_of,
    observed,
    probe,
    readiness,
    ready,
    serves,
    verified,
    writable,
)
from tierstore_hook.ports import Answers, PUBLIC_PORT, PortError, PortKind, Reply
from tierstore_hook.report import Done, Outcome, Reason


struct Channel(Copyable, Movable):
    """The answers of one path: a script for the first requests, then `rest`
    for every one after it. None is no answer."""

    var script: List[Optional[Reply]]
    var rest: Optional[Reply]
    var asked: Int

    def __init__(out self, var script: List[Optional[Reply]], var rest: Optional[Reply]):
        self.script = script^
        self.rest = rest^
        self.asked = 0

    @staticmethod
    def always(var reply: Optional[Reply]) -> Channel:
        """The same answer to every request."""
        return Channel(List[Optional[Reply]](), reply^)

    @staticmethod
    def switching(first: Int, var before: Optional[Reply], var after: Optional[Reply]) -> Channel:
        """`before` for the first `first` requests, then `after`."""
        var script = List[Optional[Reply]]()
        for _ in range(first):
            script.append(before.copy())
        return Channel(script^, after^)

    def next(mut self) -> Optional[Reply]:
        var n = self.asked
        self.asked += 1
        if n < len(self.script):
            return self.script[n].copy()
        return self.rest.copy()


struct Port(Answers):
    """The public port's answers, and a count of the pauses."""

    var readyz: Channel
    var metricz: Channel
    var pauses: Int
    var now: UInt64
    var other_port: Bool
    var odd_pause: Bool
    var odd_path: Bool

    def __init__(out self, var readyz: Channel, var metricz: Channel):
        self.readyz = readyz^
        self.metricz = metricz^
        self.pauses = 0
        self.now = 0
        self.other_port = False
        self.odd_pause = False
        self.odd_path = False

    def get(mut self, port: UInt16, path: String) raises Done -> Reply:
        if port != PUBLIC_PORT:
            self.other_port = True
        var answer: Optional[Reply]
        if path == "/readyz":
            answer = self.readyz.next()
        else:
            if path != "/metricz":
                self.odd_path = True
            answer = self.metricz.next()
        if not answer:
            raise PortError.failed(PortKind.INSTANCES, "refused").done()
        return answer.value().copy()

    def pause_ms(mut self, ms: UInt64):
        if ms != POLL_INTERVAL_MS:
            self.odd_pause = True
        self.pauses += 1
        self.now += ms

    def now_ms(self) -> UInt64:
        return self.now


def _reply(status: UInt16, body: String) -> Optional[Reply]:
    return Optional[Reply](Reply(status, body))


def _refused() -> Optional[Reply]:
    return Optional[Reply](None)


def _gauge(version: String, commit: String) -> String:
    return String(
        "# TYPE tierstore_build_info gauge\ntierstore_build_info{version=\"",
        version,
        "\",commit=\"",
        commit,
        "\"} 1\n",
    )


def _config_gauge(sha: String) -> String:
    return String("# TYPE tierstore_config_info gauge\ntierstore_config_info{sha256=\"", sha, "\"} 1\n")


def _ready() -> Channel:
    return Channel.always(_reply(200, "ready read-write"))


def _serving(version: String) -> Channel:
    return Channel.always(_reply(200, _gauge(version, "0123456789ab")))


def _repeat(letter: String, count: Int) -> String:
    var out = String()
    for _ in range(count):
        out += letter
    return out


def _failed_serves[P: Answers](mut port: P, version: String, config: Optional[String]) raises -> Done:
    """The `Done` a call of `serves` raises; fails the test when it returns."""
    try:
        _ = serves(port, version, config)
    except done:
        return done.copy()
    raise Error("serves returned a mode where a failure was expected")


def _failed_observed[P: Answers](mut port: P, version: String, config: Optional[String]) raises -> Done:
    """The `Done` a call of `observed` raises; fails the test when it returns."""
    try:
        _ = observed(port, version, config)
    except done:
        return done.copy()
    raise Error("observed returned a mode where a failure was expected")


def _failed_writable(mode: CacheMode, what: String, retry_secs: UInt64) raises -> Done:
    """The `Done` a call of `writable` raises; fails the test when it returns."""
    try:
        _ = writable(mode, what, retry_secs)
    except done:
        return done.copy()
    raise Error("writable returned a mode where a deferral was expected")


def _no_config() -> Optional[String]:
    return Optional[String](None)


def _is(mode: Optional[CacheMode], expected: CacheMode) -> Bool:
    return Bool(mode) and mode.value() == expected


def _reason_is(done: Done, reason: Reason) -> Bool:
    return Bool(done.report.reason) and done.report.reason.value() == reason


# ----- probe.rs: what is read off the answers ------------------------------


def test_readiness_is_read_from_the_status_and_the_body() raises:
    """The three bodies of a 200 give their modes (a trailing newline is
    ignored), and anything else gives none: another word, a 503, an empty body
    and no answer. Catches: a draining instance (503) or an answer that is not
    tierstore's taken for ready."""
    assert_true(_is(readiness(_reply(200, "ready read-only")), CacheMode.READ_ONLY))
    assert_true(_is(readiness(_reply(200, "ready read-write\n")), CacheMode.READ_WRITE))
    assert_true(_is(readiness(_reply(200, "ready")), CacheMode.PLAIN))
    assert_false(Bool(readiness(_reply(200, "ready read-sideways"))))
    assert_false(Bool(readiness(_reply(503, "draining"))))
    assert_false(Bool(readiness(_reply(503, "ready"))))
    assert_false(Bool(readiness(_reply(200, ""))))
    assert_false(Bool(readiness(_refused())))


def test_a_cache_mode_is_written_as_the_readyz_body_says_it() raises:
    """Each mode writes the words of its `/readyz` body. Catches: a mode
    whose text in a message is not the one the service says."""
    assert_equal(String(CacheMode.READ_ONLY), "ready read-only")
    assert_equal(String(CacheMode.READ_WRITE), "ready read-write")
    assert_equal(String(CacheMode.PLAIN), "ready")
    assert_true(CacheMode.READ_ONLY != CacheMode.PLAIN)


comptime GAUGE = (
    "# TYPE tierstore_build_info gauge\n"
    'tierstore_build_info{version="0.4.0",commit="abc123",slot="9302"} 1\n'
)


def test_the_build_gauge_is_read_from_the_metrics() raises:
    """The gauge is found among other lines and its labels are read; a gauge
    with no commit or slot, or a slot that is no number, a number above
    65535 or a number with a sign, still reads, and a line that ends in a
    carriage return too. Catches: a reader that needs the whole gauge or takes
    a slot from the wrong label."""
    var text = String("tierstore_hits_total 3\n", GAUGE, "tierstore_other 1\n")
    var build = build_of(text).value().copy()
    assert_equal(build.version, "0.4.0")
    assert_equal(build.commit.value(), "abc123")
    assert_equal(build.slot.value(), 9302)
    var bare = build_of('tierstore_build_info{version="1"} 1\n').value().copy()
    assert_false(Bool(bare.commit))
    assert_false(Bool(bare.slot))
    for odd in ["x", "", "70000", "-1", "1x"]:
        var gauge = String('tierstore_build_info{version="1",slot="', odd, '"} 1\n')
        assert_false(Bool(build_of(gauge).value().slot), odd)
    var plus = build_of('tierstore_build_info{version="1",slot="+7"} 1\n').value().copy()
    assert_equal(plus.slot.value(), 7)
    var top = build_of('tierstore_build_info{version="1",slot="65535"} 1\n').value().copy()
    assert_equal(top.slot.value(), 65535)
    var crlf = build_of('tierstore_build_info{version="2"} 1\r\nother 1\r\n').value().copy()
    assert_equal(crlf.version, "2")


def test_a_metrics_text_without_a_usable_gauge_gives_none() raises:
    """No gauge, no version label, an unclosed label and an unclosed brace
    give none. Catches: a reader that invents a build from text that names
    none."""
    assert_false(Bool(build_of("tierstore_hits_total 3\n")))
    assert_false(Bool(build_of("")))
    assert_false(Bool(build_of('tierstore_build_info{commit="a"} 1\n')))
    assert_false(Bool(build_of('tierstore_build_info{version="1} 1\n')))
    assert_false(Bool(build_of('tierstore_build_info{version="1" 1\n')))


def test_the_digest_of_the_file_is_read_from_the_config_gauge() raises:
    """The digest is read from the config gauge among other series and after
    the build gauge; no gauge, no `sha256` label, an unclosed label or brace,
    and a series whose name only starts like it give none. Catches: a reader
    that takes another series' label for the digest, which would let a Mac's
    cutover take the old image for the one on the new file."""
    var sha = _repeat("c", 64)
    var text = String("tierstore_hits_total 3\n", GAUGE, _config_gauge(sha), "tierstore_other 1\n")
    assert_equal(config_of(text).value(), sha)
    assert_equal(config_of('tierstore_config_info{sha256="d"} 1\r\n').value(), "d")
    assert_false(Bool(config_of(GAUGE)))
    assert_false(Bool(config_of("")))
    assert_false(Bool(config_of('tierstore_config_info{other="a"} 1\n')))
    assert_false(Bool(config_of('tierstore_config_info{sha256="a} 1\n')))
    assert_false(Bool(config_of('tierstore_config_info{sha256="a" 1\n')))
    assert_false(Bool(config_of('tierstore_config_info_x{sha256="a"} 1\n')))


def test_a_build_is_a_version_when_the_version_or_the_version_and_commit_agree() raises:
    """A build runs the version its gauge names, or that, `+` and the commit,
    and no other. Catches: a probe that takes the old release's answer for the
    new one's, which would let a cutover pass with traffic still on the old
    release."""
    var build = build_of(GAUGE).value().copy()
    assert_true(build.is_version("0.4.0"))
    assert_true(build.is_version("0.4.0+abc123"))
    assert_false(build.is_version("0.3.0"))
    assert_false(build.is_version("0.4.0+other"))
    assert_false(build.is_version("0.4.0+"))
    assert_false(build.is_version("abc123"))
    assert_false(build.is_version(""))
    var no_commit = build_of('tierstore_build_info{version="0.4.0"} 1\n').value().copy()
    assert_true(no_commit.is_version("0.4.0"))
    assert_false(no_commit.is_version("0.4.0+abc123"))


def test_the_reader_reads_the_gauge_in_the_form_the_server_renders() raises:
    """The gauge as the server renders it, with a slot label and without, reads
    to its version, commit and slot, and the build is the version and the
    version with its commit. Catches: a server and a hook that no longer agree
    on a label."""
    var with_slot = build_of(
        '# TYPE tierstore_build_info gauge\ntierstore_build_info{version="1.2.3",commit="ffeedd",slot="9301"} 1\n'
    ).value().copy()
    assert_equal(with_slot.slot.value(), 9301)
    assert_true(with_slot.is_version("1.2.3"))
    assert_true(with_slot.is_version("1.2.3+ffeedd"))
    var without = build_of(
        '# TYPE tierstore_build_info gauge\ntierstore_build_info{version="1.2.3",commit="ffeedd"} 1\n'
    ).value().copy()
    assert_false(Bool(without.slot))
    assert_equal(without.commit.value(), "ffeedd")
    assert_true(without.is_version("1.2.3+ffeedd"))


# ----- look.rs: the looks ---------------------------------------------------


def test_one_look_reads_readyz_of_the_public_port() raises:
    """One look asks `/readyz` of the public port once, waits for nothing, and
    gives the mode of a 200 and none for a refusal, a 503 (draining) or a body
    that is not tierstore's. Catches: a look that asks another port or pauses
    between two looks."""
    var script = List[Optional[Reply]]()
    script.append(_reply(200, "ready read-only"))
    script.append(_reply(200, "ready"))
    script.append(_reply(503, "draining"))
    script.append(_reply(200, "ready read-sideways"))
    var port = Port(Channel(script^, _refused()), _serving("0.5.0"))
    assert_true(_is(ready(port), CacheMode.READ_ONLY))
    assert_true(_is(ready(port), CacheMode.PLAIN))
    assert_false(Bool(ready(port)))
    assert_false(Bool(ready(port)))
    assert_false(Bool(ready(port)))
    assert_equal(port.readyz.asked, 5)
    assert_equal(port.metricz.asked, 0)
    assert_equal(port.pauses, 0)
    assert_false(port.other_port)
    assert_false(port.odd_path)


def test_serves_looks_until_it_answers_or_the_attempts_run_out() raises:
    """`serves` pauses one interval between looks and stops waiting at the
    first look that `/readyz` answers with the version serving; a port that
    never answers is looked at READY_ATTEMPTS times with a pause after each and
    no request of the build, then is `not_ready`. Catches: a wait that gives up
    early, or one that never does."""
    var port = Port(Channel.switching(3, _refused(), _reply(200, "ready read-write")), _serving("0.5.0"))
    assert_true(serves(port, "0.5.0", _no_config()) == CacheMode.READ_WRITE)
    assert_equal(port.readyz.asked, 4)
    # Three pauses of the wait, then two between the probe's three hits.
    assert_equal(port.pauses, 5)
    assert_equal(POLL_INTERVAL_MS, 1000)
    assert_false(port.odd_pause)

    var silent = Port(Channel.always(_refused()), _serving("0.5.0"))
    var done = _failed_serves(silent, "0.5.0", _no_config())
    assert_true(_reason_is(done, Reason.NOT_READY))
    assert_equal(silent.readyz.asked, READY_ATTEMPTS)
    assert_equal(silent.metricz.asked, 0)
    assert_equal(silent.pauses, READY_ATTEMPTS)


def test_serves_waits_out_the_old_release_until_the_new_one_answers() raises:
    """In a hand-over, where the old release answers `/readyz` and the build
    gauge until the new instance has opened its cache, `serves` waits for the
    new version and not for any answer: a new instance that first answers at
    look 66 serves, and one that first answers at the last of the
    READY_ATTEMPTS looks still does. Catches: a wait that ended at the old
    release's `/readyz` and left the start only the looks of the probe, which
    failed such a start with `probe_failed`."""
    var firsts = List[Int]()
    firsts.append(65)
    firsts.append(READY_ATTEMPTS - 1)
    for first in firsts:
        var old = _reply(200, _gauge("0.4.0", "abc"))
        var new = _reply(200, _gauge("0.5.0", "abc"))
        var port = Port(_ready(), Channel.switching(first, old^, new^))
        assert_true(serves(port, "0.5.0", _no_config()) == CacheMode.READ_WRITE)
        assert_equal(port.readyz.asked, first + 1)
        # The wait's looks, the first hit among them, then the probe's own hits.
        assert_equal(port.metricz.asked, first + 1 + PROBE_HITS)
        assert_equal(port.pauses, first + PROBE_HITS - 1)


def test_serves_fails_with_probe_failed_once_readyz_was_answered() raises:
    """Once `/readyz` was answered: an old release that answers every one of
    READY_ATTEMPTS looks is `probe_failed` after exactly those looks; a port
    that answered `/readyz` once and then only 503, never with the version, is
    `probe_failed` and not `not_ready`; a version seen once and then lost
    fails the probe that follows with `probe_failed`. Catches: a start that is
    called good because the old release still answers, or one called
    `not_ready` when the port did answer."""
    var old = Port(_ready(), _serving("0.4.0"))
    var done = _failed_serves(old, "0.5.0", _no_config())
    assert_true(_reason_is(done, Reason.PROBE_FAILED))
    assert_equal(old.readyz.asked, READY_ATTEMPTS)
    assert_equal(old.metricz.asked, READY_ATTEMPTS)
    assert_equal(old.pauses, READY_ATTEMPTS)

    var drained = Port(Channel.switching(1, _reply(200, "ready read-write"), _reply(503, "draining")), _serving("0.4.0"))
    done = _failed_serves(drained, "0.5.0", _no_config())
    assert_true(_reason_is(done, Reason.PROBE_FAILED))
    assert_equal(done.detail_text(), "no request to port 9300 was answered by 0.5.0")
    assert_equal(drained.metricz.asked, 1)

    var lost = Port(
        _ready(),
        Channel.switching(1, _reply(200, _gauge("0.5.0", "abc")), _reply(200, _gauge("0.4.0", "abc"))),
    )
    done = _failed_serves(lost, "0.5.0", _no_config())
    assert_true(_reason_is(done, Reason.PROBE_FAILED))
    assert_equal(lost.readyz.asked, 1)
    assert_equal(lost.metricz.asked, 1 + PROBE_ATTEMPTS)


def test_a_probe_needs_hits_in_a_row_from_the_version() raises:
    """A probe needs PROBE_HITS answers in a row from a build of the version,
    as the version alone or with its commit; it returns at the third without a
    pause after it; a miss between hits starts the count again. Catches: a
    probe that takes one answer of the new release, among those of the old, for
    a cutover."""
    var port = Port(_ready(), _serving("0.5.0"))
    assert_true(probe(port, "0.5.0", _no_config()))
    assert_equal(port.metricz.asked, PROBE_HITS)
    assert_equal(port.pauses, PROBE_HITS - 1)
    assert_true(probe(port, "0.5.0+0123456789ab", _no_config()))
    var other = Port(_ready(), _serving("0.5.0"))
    assert_false(probe(other, "0.4.0", _no_config()))
    assert_false(probe(other, "0.5.0+other", _no_config()))

    # hit, hit, miss, then three: the miss resets the count.
    var script = List[Optional[Reply]]()
    var hit = _reply(200, _gauge("0.5.0", "abc"))
    script.append(hit.copy())
    script.append(hit.copy())
    script.append(_refused())
    script.append(hit.copy())
    script.append(hit.copy())
    script.append(hit.copy())
    var scripted = Port(_ready(), Channel(script^, _refused()))
    assert_true(probe(scripted, "0.5.0", _no_config()))
    assert_equal(scripted.metricz.asked, 6)


def test_an_answer_that_is_not_a_hit_is_never_counted() raises:
    """Each kind of answer that is not a hit is no hit, even when its body
    names the version: an old build, a 503 with the right gauge, a body with no
    gauge and a refusal. The probe then gives up after PROBE_ATTEMPTS looks
    with a pause after each. Catches: a probe that counts a status or a body it
    should not."""
    var misses = List[Channel]()
    misses.append(_serving("0.4.0"))
    misses.append(Channel.always(_reply(503, _gauge("0.5.0", "abc"))))
    misses.append(Channel.always(_reply(200, "tierstore_hits_total 3\n")))
    misses.append(Channel.always(_refused()))
    for metricz in misses:
        var port = Port(_ready(), metricz.copy())
        assert_false(probe(port, "0.5.0", _no_config()))
        assert_equal(port.metricz.asked, PROBE_ATTEMPTS)
        assert_equal(port.pauses, PROBE_ATTEMPTS)


def test_a_probe_counts_the_last_looks() raises:
    """Hits in the last looks the probe has still count: the version first
    answers at look PROBE_ATTEMPTS - PROBE_HITS + 1. Catches: a probe that
    stops one look short."""
    var first = PROBE_ATTEMPTS - PROBE_HITS
    var port = Port(
        _ready(),
        Channel.switching(first, _reply(200, _gauge("0.4.0", "abc")), _reply(200, _gauge("0.5.0", "abc"))),
    )
    assert_true(probe(port, "0.5.0", _no_config()))
    assert_equal(port.metricz.asked, PROBE_ATTEMPTS)


def test_serves_waits_for_readiness_and_then_for_the_version() raises:
    """`serves` waits for readiness, then probes, and answers the cache mode; a
    port that never answers is `not_ready` (the release's fault) with its words
    and without a probe, and a port that answers as another version is
    `probe_failed` with the version named. Catches: a start that is called good
    because the old release still answers."""
    var port = Port(Channel.switching(2, _refused(), _reply(200, "ready read-only")), _serving("0.5.0"))
    assert_true(serves(port, "0.5.0", _no_config()) == CacheMode.READ_ONLY)
    assert_equal(port.readyz.asked, 3)

    var silent = Port(Channel.always(_refused()), _serving("0.5.0"))
    var done = _failed_serves(silent, "0.5.0", _no_config())
    assert_true(done.outcome == Outcome.FAILURE)
    assert_true(_reason_is(done, Reason.NOT_READY))
    assert_equal(done.detail_text(), "port 9300 does not answer /readyz")
    assert_equal(silent.metricz.asked, 0)

    var old = Port(_ready(), _serving("0.4.0"))
    done = _failed_serves(old, "0.5.0", _no_config())
    assert_true(done.outcome == Outcome.FAILURE)
    assert_true(_reason_is(done, Reason.PROBE_FAILED))
    assert_equal(done.detail_text(), "no request to port 9300 was answered by 0.5.0")


def test_observed_looks_once_and_names_what_it_did_not_see() raises:
    """`observed` makes one look at `/readyz` and no wait: a port that does not
    answer is `not_ready` after one request and no pause, one that answers as
    another build is `wrong_build` with the version named, and a node with no
    cache lock gives its plain mode. Catches: a verify that waits out a release
    that does not serve, or calls the old release the new."""
    var silent = Port(Channel.always(_refused()), _serving("0.5.0"))
    var done = _failed_observed(silent, "0.5.0", _no_config())
    assert_true(_reason_is(done, Reason.NOT_READY))
    assert_equal(done.detail_text(), "port 9300 does not answer /readyz")
    assert_equal(silent.readyz.asked, 1)
    assert_equal(silent.metricz.asked, 0)
    assert_equal(silent.pauses, 0)

    var old = Port(_ready(), _serving("0.4.0"))
    done = _failed_observed(old, "0.5.0", _no_config())
    assert_true(done.outcome == Outcome.FAILURE)
    assert_true(_reason_is(done, Reason.WRONG_BUILD))
    assert_equal(done.detail_text(), "port 9300 is not answered by 0.5.0")
    assert_equal(old.readyz.asked, 1)

    var plain = Port(Channel.always(_reply(200, "ready")), _serving("0.5.0"))
    assert_true(observed(plain, "0.5.0", _no_config()) == CacheMode.PLAIN)


def test_a_read_only_node_is_a_verified_with_a_promotion_pending() raises:
    """A verify that saw a cache node still read-only is a success with
    `promotion_pending` set that says so, and a node that is read-write or has
    no cache lock is a plain success. Catches: a promotion taken for finished
    before the cache lock is held."""
    var pending = verified(CacheMode.READ_ONLY, "0.5.0")
    assert_true(pending.outcome == Outcome.SUCCESS)
    assert_true(pending.report.promotion_pending)
    assert_true(pending.report.reversible)
    assert_equal(
        pending.detail_text(),
        "0.5.0 serves on port 9300 read-only: the promotion is pending",
    )
    var modes = List[CacheMode]()
    modes.append(CacheMode.READ_WRITE)
    modes.append(CacheMode.PLAIN)
    for mode in modes:
        var done = verified(mode, "0.5.0")
        assert_true(done.outcome == Outcome.SUCCESS)
        assert_false(done.report.promotion_pending)
        assert_equal(done.detail_text(), "0.5.0 serves on port 9300")


def test_a_read_only_node_is_deferred_before_the_commit_and_the_others_pass() raises:
    """Before the commit a node whose cache is read-only is no verdict:
    `writable` defers it, `not_ready` with the retry it is given and a detail
    that names what serves, while a node that is read-write, or has no cache
    lock, passes with its mode. Catches: a verify that lets a node be committed
    while its jobs cannot fill their trees."""
    var deferred = _failed_writable(CacheMode.READ_ONLY, "tierstore@b", 7)
    assert_true(deferred.outcome == Outcome.DEFERRED)
    assert_true(_reason_is(deferred, Reason.NOT_READY))
    assert_equal(deferred.report.retry_after_secs.value(), 7)
    assert_equal(
        deferred.detail_text(),
        "tierstore@b serves read-only: its cache has not taken the write role yet",
    )
    assert_true(writable(CacheMode.READ_WRITE, "tierstore@b", 7) == CacheMode.READ_WRITE)
    assert_true(writable(CacheMode.PLAIN, "tierstore@b", 7) == CacheMode.PLAIN)


def test_a_look_for_a_file_counts_only_the_answers_on_that_file() raises:
    """A look that asks for the file an instance read counts only the answers
    whose config gauge names it, beside the build: `serves` waits through the
    old image (the same build, the file before) and an answer with no config
    gauge, ends at the first answer on the new file, and probes it; `observed`
    of an instance on another file is `wrong_build`, and a `serves` that never
    sees the file is `probe_failed`, each naming the file it looked for.
    Catches: a cutover of a Mac's config update that takes the image before the
    hand-over for the one after it."""
    var old = _repeat("a", 64)
    var new = _repeat("b", 64)
    var build = _gauge("0.5.0", "0123456789ab")
    var before = _reply(200, String(build, _config_gauge(old)))
    var bare = _reply(200, build)
    var after = _reply(200, String(build, _config_gauge(new)))
    var script = List[Optional[Reply]]()
    script.append(before^)
    script.append(bare^)
    var port = Port(_ready(), Channel(script^, after^))
    assert_true(serves(port, "0.5.0", Optional[String](new)) == CacheMode.READ_WRITE)
    # Two looks waited out, then the probe's pauses between its hits.
    assert_equal(port.pauses, 2 + PROBE_HITS - 1)

    var wrong = _failed_observed(port, "0.5.0", Optional[String](old))
    assert_true(_reason_is(wrong, Reason.WRONG_BUILD))
    assert_true(wrong.detail_text().find(String("sha256 ", old)).or_else(-1) >= 0)
    var never = _failed_serves(port, "0.5.0", Optional[String](old))
    assert_true(_reason_is(never, Reason.PROBE_FAILED))
    assert_true(
        never.detail_text().find(String("0.5.0 on the configuration file of sha256 ", old)).or_else(-1) >= 0
    )
    assert_true(observed(port, "0.5.0", _no_config()) == CacheMode.READ_WRITE)


def test_a_look_for_a_file_refuses_an_answer_with_no_config_gauge() raises:
    """With a file asked for, an answer by the right build that carries no
    config gauge is no answer by it, and an answer on a status other than 200
    is none either; with no file asked for, the build alone counts. Catches: a
    release before the gauge taken for an instance that read the new file."""
    var sha = _repeat("b", 64)
    var bare = Port(_ready(), _serving("0.5.0"))
    assert_false(answered_by(bare, "0.5.0", Optional[String](sha)))
    assert_true(answered_by(bare, "0.5.0", _no_config()))
    var unwell = Port(_ready(), Channel.always(_reply(500, _gauge("0.5.0", "abc"))))
    assert_false(answered_by(unwell, "0.5.0", _no_config()))
    var no_gauge = Port(_ready(), Channel.always(_reply(200, "tierstore_hits_total 1\n")))
    assert_false(answered_by(no_gauge, "0.5.0", _no_config()))


def test_answers_is_one_look_at_the_build_and_the_file() raises:
    """`answers` makes one look at `/readyz` and one request of the build, and
    pauses never: true for the version on the file asked for, false for another
    file, a port that is not ready (the build is then not asked), and another
    build. Catches: a config cutover of a Mac that probes the old image for a
    minute before it hands over, or takes it for the new one."""
    var old = _repeat("a", 64)
    var new = _repeat("b", 64)
    var body = String(_gauge("0.5.0", "0123456789ab"), _config_gauge(new))
    var script = List[Optional[Reply]]()
    script.append(_reply(200, "ready read-write"))
    script.append(_reply(200, "ready read-write"))
    script.append(_refused())
    var port = Port(Channel(script^, _reply(200, "ready read-write")), Channel.always(_reply(200, body)))
    assert_true(answers(port, "0.5.0", Optional[String](new)))
    assert_false(answers(port, "0.5.0", Optional[String](old)))
    assert_false(answers(port, "0.5.0", Optional[String](new)))
    assert_false(answers(port, "0.6.0", Optional[String](new)))
    assert_equal(port.readyz.asked, 4)
    assert_equal(port.metricz.asked, 3)
    assert_equal(port.pauses, 0)


def main() raises:
    test_readiness_is_read_from_the_status_and_the_body()
    test_a_cache_mode_is_written_as_the_readyz_body_says_it()
    test_the_build_gauge_is_read_from_the_metrics()
    test_a_metrics_text_without_a_usable_gauge_gives_none()
    test_the_digest_of_the_file_is_read_from_the_config_gauge()
    test_a_build_is_a_version_when_the_version_or_the_version_and_commit_agree()
    test_the_reader_reads_the_gauge_in_the_form_the_server_renders()
    test_one_look_reads_readyz_of_the_public_port()
    test_serves_looks_until_it_answers_or_the_attempts_run_out()
    test_serves_waits_out_the_old_release_until_the_new_one_answers()
    test_serves_fails_with_probe_failed_once_readyz_was_answered()
    test_a_probe_needs_hits_in_a_row_from_the_version()
    test_an_answer_that_is_not_a_hit_is_never_counted()
    test_a_probe_counts_the_last_looks()
    test_serves_waits_for_readiness_and_then_for_the_version()
    test_observed_looks_once_and_names_what_it_did_not_see()
    test_a_read_only_node_is_a_verified_with_a_promotion_pending()
    test_a_read_only_node_is_deferred_before_the_commit_and_the_others_pass()
    test_a_look_for_a_file_counts_only_the_answers_on_that_file()
    test_a_look_for_a_file_refuses_an_answer_with_no_config_gauge()
    test_answers_is_one_look_at_the_build_and_the_file()
