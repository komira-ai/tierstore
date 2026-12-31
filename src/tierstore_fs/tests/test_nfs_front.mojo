# =============================================================================
# test_nfs_front.mojo: the NFS front served over TCP on a loopback port the
# system picks, each connection a task of its runtime and each call a job of
# its I/O lane, and its start and stop with the mount's commands run by a
# fake runner (the Rust release's crates/tierstore/src/server/treefs/nfs/
# run_tests.rs and wire_tests.rs's `serve`). A reply is waited for at most
# `ANSWER_WAIT_MS`: a front that never answers fails the test instead of
# hanging it. The accepts that fail are turned by hand (`NfsAcceptor.turn`)
# on a listener that refuses while the test says so, on a `ManualClock` the
# test moves.
# =============================================================================

from std.os import makedirs
from std.testing import assert_equal, assert_true

from clock import ManualClock, MonotonicClock
from libc.process_calls import geteuid
from nfs3_server import MOUNT_PROGRAM, NFS_PROGRAM
from tierstore_trees import LinesSpeaker, VirtualTicks
from tierstore_trees.fs_testing import PackFiles
from tierstore_trees.testing import scratch, write_file

from tierstore_fs.nfs_front import ACCEPT_BACKOFF_MS, NfsAcceptor, NfsFront, NfsLanes, start_nfs
from tierstore_fs.nfs_mount import Mounter, mounted_from
from tierstore_fs.nfs_settings import NfsSettings
from tierstore_fs.nfs_testing import (
    ECONNABORTED,
    EMFILE,
    GETATTR,
    LOOKUP,
    ME_GID,
    ME_UID,
    NULL,
    READ,
    FakeRunner,
    NfsClient,
    Refusals,
    RefusingListener,
    TestNfs,
    answers_null,
    be32,
    be64,
    fh,
    joined_calls,
    named,
    nfs_of,
    opaque,
    reply_of,
)
from tierstore_fs.testing import BIG_LEN, pattern



comptime TestFront = NfsFront[PackFiles, VirtualTicks, LinesSpeaker]
"""A front of the sample tree, on the machine's clock."""
comptime JUKEBOX_MS = 20_000
"""`fs.nfs.jukebox_after` of the tests: the default."""


def _lanes() -> NfsLanes:
    """Two workers, two I/O threads, a queue of 8, 8 connections."""
    return NfsLanes(2, 2, 8, 8)


def _serve(name: String, lanes: NfsLanes) raises -> TestFront:
    """A front of the sample core of `name` on a port the system picks."""
    return TestFront.serve("127.0.0.1:0", nfs_of(name), lanes, JUKEBOX_MS, MonotonicClock(), LinesSpeaker())


def _mount(mut client: NfsClient) raises -> List[UInt8]:
    var args = List[UInt8]()
    opaque(args, "/".as_bytes())
    var reply = client.call(client.wire.frame(MOUNT_PROGRAM, 1, True, 0, 0, args))
    assert_equal(reply.status(), 0)
    return reply.body.opaque()


def _lookup(mut client: NfsClient, dir: List[UInt8], name: String) raises -> List[UInt8]:
    var reply = client.call(client.wire.me(LOOKUP, named(dir, name)))
    assert_equal(reply.status(), 0, String("LOOKUP ", name))
    return reply.body.opaque()


def _tool(mut client: NfsClient) raises -> List[UInt8]:
    """The handle of `files/bin/tool`, looked up over `client`."""
    var at = _mount(client)
    for name in [String("files"), String("bin"), String("tool")]:
        at = _lookup(client, at, name)
    return at^


def _read_args(handle: List[UInt8]) -> List[UInt8]:
    """The arguments of a READ of the first 100 bytes of `handle`."""
    var args = fh(handle)
    be64(args, 0)
    be32(args, 100)
    return args^


def _read_tool(mut client: NfsClient) raises -> String:
    """The bytes of `files/bin/tool`, read over `client`."""
    var reply = client.call(client.wire.me(READ, _read_args(_tool(client))))
    assert_equal(reply.status(), 0)
    _ = reply.body.post_op_attr()
    assert_equal(reply.body.u32(), 10)
    assert_equal(reply.body.u32(), 1)
    return String(from_utf8=Span(reply.body.opaque()))


def test_the_front_serves_calls_of_several_connections_over_tcp() raises:
    """Two connections at once each mount, walk to `files/bin/tool` and read
    it, their calls answered in turn; a stop while both are open ends both
    and counts them. Catches: a front that serves one connection at a time,
    or loses a call between two."""
    var front = _serve("nfs-front-two", _lanes())
    assert_true(front.port() != 0)
    var first = NfsClient(front.port())
    var second = NfsClient(front.port())
    assert_equal(_read_tool(first), "tool bytes")
    assert_equal(_read_tool(second), "tool bytes")
    assert_equal(_read_tool(first), "tool bytes")
    var counts = front^.stop()
    assert_equal(counts.served, 2)
    assert_equal(counts.refused, 0)
    assert_equal(counts.ended_otherwise, 2)
    assert_true(first.ended())
    assert_true(second.ended())


def test_a_call_split_across_writes_and_calls_sent_together_are_answered_in_order() raises:
    """A call written a byte, then a few, then the rest is answered once
    whole; two calls written in one piece are answered both, in order, each
    naming its own xid. Catches: a record reader that answers part of a
    call, or drops the second of two calls read together."""
    var front = _serve("nfs-front-pieces", _lanes())
    var client = NfsClient(front.port())
    var root = _mount(client)
    var frame = client.wire.me(GETATTR, fh(root))
    client.send(Span(frame)[0:1])
    client.send(Span(frame)[1:7])
    client.send(Span(frame)[7:])
    var reply = client.call(List[UInt8]())
    assert_equal(reply.status(), 0)
    var first = client.wire.me(GETATTR, fh(root))
    var first_xid = client.wire.xid
    var both = first.copy()
    both.extend(Span(client.wire.me(LOOKUP, named(root, "files"))))
    client.send(Span(both))
    var one = client.record()
    var two = client.record()
    assert_equal((UInt32(one[0]) << 24) | (UInt32(one[1]) << 16) | (UInt32(one[2]) << 8) | UInt32(one[3]), first_xid)
    assert_equal((UInt32(two[0]) << 24) | (UInt32(two[1]) << 16) | (UInt32(two[2]) << 8) | UInt32(two[3]), first_xid + 1)
    var counts = front^.stop()
    assert_equal(counts.served, 1)
    _ = client^


def test_a_record_too_large_or_not_a_call_ends_its_connection_and_no_other() raises:
    """A record mark of 2 MiB (more than the largest call) and a record that
    is a reply each end their connection, and the front goes on answering
    another; a stop counts them, and the one it ends, as ended otherwise
    than by their client.
    Catches: a front that buffers whatever a client announces, or that
    stops serving everyone for one bad client."""
    var front = _serve("nfs-front-bad", _lanes())
    var large = NfsClient(front.port())
    var mark = List[UInt8]()
    be32(mark, 0x8000_0000 | UInt32(2 << 20))
    large.send(Span(mark))
    assert_true(large.ended(), "the connection of a record too large ends")
    var reply_record = NfsClient(front.port())
    var record = List[UInt8]()
    be32(record, 0x8000_0000 | 8)
    be32(record, 7)
    be32(record, 1)
    reply_record.send(Span(record))
    assert_true(reply_record.ended(), "the connection of a record that is not a call ends")
    var good = NfsClient(front.port())
    assert_equal(_read_tool(good), "tool bytes")
    var counts = front^.stop()
    assert_equal(counts.served, 3)
    assert_equal(counts.ended_otherwise, 3)
    _ = large^
    _ = reply_record^
    _ = good^


def test_a_client_that_reads_its_replies_late_gets_every_one_whole_and_in_order() raises:
    """A client that sends a hundred READs of all of `big.bin` (300000 bytes
    each, more than the sockets hold) before it reads a reply gets every
    reply, whole and in order: the front waits for the socket instead of
    dropping what it cannot write yet. Catches: a reply cut where the
    socket was full, or a connection ended for a slow reader."""
    var front = _serve("nfs-front-late", _lanes())
    var client = NfsClient(front.port())
    var at = _mount(client)
    for name in [String("files"), String("big.bin")]:
        at = _lookup(client, at, name)
    var first_xid = client.wire.xid + 1
    for _ in range(100):
        var args = fh(at)
        be64(args, 0)
        be32(args, UInt32(BIG_LEN))
        client.send(Span(client.wire.me(READ, args)))
    var want = pattern(BIG_LEN, 251)
    for i in range(100):
        var reply = reply_of(client.record(), first_xid + UInt32(i))
        assert_equal(reply.status(), 0)
        _ = reply.body.post_op_attr()
        assert_equal(Int(reply.body.u32()), BIG_LEN)
        assert_equal(reply.body.u32(), 1)
        assert_true(reply.body.opaque() == want, String("reply ", i))
    var counts = front^.stop()
    assert_equal(counts.served, 1)
    _ = client^


def test_a_connection_cut_inside_a_call_ends_and_the_front_serves_on() raises:
    """A client that sends the first ten bytes of a call and closes its
    connection ends it; the front answers the next connection. Catches: a
    connection task that waits for the rest of a call that never comes."""
    var front = _serve("nfs-front-cut", _lanes())
    var cut = NfsClient(front.port())
    var root = _mount(cut)
    var frame = cut.wire.me(GETATTR, fh(root))
    cut.send(Span(frame)[0:10])
    _ = cut^
    var next = NfsClient(front.port())
    assert_equal(_read_tool(next), "tool bytes")
    var counts = front^.stop()
    assert_equal(counts.served, 2)
    assert_equal(counts.ended_otherwise, 2)
    _ = next^


def test_a_connection_beyond_the_most_served_at_once_is_closed_and_counted() raises:
    """With one connection at most, a second one is closed at once and
    counted as refused, while the first is served. Catches: a front that
    takes more connections than its runtime was made for."""
    var front = _serve("nfs-front-full", NfsLanes(1, 2, 2, 1))
    var first = NfsClient(front.port())
    _ = _mount(first)
    var second = NfsClient(front.port())
    assert_true(second.ended(), "the connection beyond the most is closed")
    assert_equal(_read_tool(first), "tool bytes")
    var counts = front^.stop()
    assert_equal(counts.refused, 1)
    assert_equal(counts.served, 1)
    _ = first^


def test_a_listen_address_that_is_not_an_ipv4_address_and_a_port_is_refused() raises:
    """An address with no port, three octets, an octet above 255 or not a
    number, a port above 65535, empty or not a number is refused,
    `fs.nfs.listen <address>: not an IPv4 address and a port`, before
    anything is bound. Catches: an address read as another (an octet that
    spills into the next) or a port that wraps."""
    var bad = [
        String("127.0.0.1"),
        String("127.0.0:1"),
        String("256.0.0.1:1"),
        String("a.0.0.1:1"),
        String("127.0.0.1:70000"),
        String("127.0.0.1:"),
        String("127.0.0.1:x"),
    ]
    for listen in bad:
        var said = String()
        try:
            _ = TestFront.serve(listen, nfs_of("nfs-front-listen"), _lanes(), JUKEBOX_MS, MonotonicClock(), LinesSpeaker())
        except e:
            said = String(e)
        assert_equal(said, String("fs.nfs.listen ", listen, ": not an IPv4 address and a port"))


def test_a_stop_ends_a_connection_its_client_keeps_open() raises:
    """A client that made a call and keeps its connection open does not hold
    the stop: the connection is ended and counted. Catches: a stop that
    waits for every client to leave, which a Mac's mount never does."""
    var front = _serve("nfs-front-open", _lanes())
    var client = NfsClient(front.port())
    _ = _mount(client)
    var counts = front^.stop()
    assert_equal(counts.served, 1)
    assert_equal(counts.ended_otherwise, 1)
    assert_true(client.ended(), "the client sees its connection closed")


def test_an_address_that_cannot_be_bound_is_refused_by_name() raises:
    """A second front on the port of a first is refused, `fs.nfs.listen
    <address>: <why>`. Catches: a start that serves nothing without saying
    so."""
    var front = _serve("nfs-front-taken", _lanes())
    var taken = String("127.0.0.1:", front.port())
    try:
        _ = TestFront.serve(taken, nfs_of("nfs-front-taken-2"), _lanes(), JUKEBOX_MS, MonotonicClock(), LinesSpeaker())
        raise Error("a taken address was bound")
    except e:
        assert_true(String(e).startswith(String("fs.nfs.listen ", taken, ": ")), String(e))
    _ = front^.stop()


def _settings(root: String, mount: Bool, user: Optional[String] = None) raises -> NfsSettings:
    var run = String(root, "/run")
    makedirs(run, exist_ok=True)
    return NfsSettings(String(root, "/mnt"), run, "127.0.0.1:0", mount, user, 2000, 1000, 64, 64, 20_000, 90_000, 20_000)


def test_a_start_serves_then_mounts_and_a_stop_unmounts_while_still_serving() raises:
    """A start serves first, then runs the listing and `mount_nfs` with the
    port it serves on, makes the mount point and notes the address; a stop
    lists, runs `umount` while the front still answers a NULL call, and
    only then stops serving. Catches: a mount of a port nothing serves yet
    (mount_nfs would wait), or a stop that closes the socket under the
    mount (every reader of it would hang)."""
    var root = scratch("nfs-start-mount")
    var settings = _settings(root, True)
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = Mounter[FakeRunner, LinesSpeaker](runner.copy(), speaker.copy(), settings, geteuid())
    var serving = start_nfs(settings, nfs_of("nfs-start-mount-fs"), mounter^, _lanes())
    var port = serving.front().port()
    assert_true(not serving.problem())
    var calls = joined_calls(runner.calls())
    assert_equal(len(calls), 2)
    assert_equal(calls[0], "/sbin/mount")
    assert_true(calls[1].startswith("/sbin/mount_nfs -o "))
    assert_true(calls[1].find(String(",port=", port, ",mountport=", port, " 127.0.0.1:/ ", settings.mountpoint)).or_else(-1) >= 0)
    assert_equal(mounted_from(settings.runtime_dir).value(), String("127.0.0.1:", port))
    assert_true(answers_null(port))
    runner.answer("/sbin/mount", True, stdout=String("127.0.0.1:/ on ", settings.mountpoint, " (nfs, read-only)\n"))
    runner.probe_while_unmounting(port)
    _ = serving^.stop()
    var programs = runner.programs()
    assert_equal(len(programs), 4)
    assert_equal(programs[2], "/sbin/mount")
    assert_equal(programs[3], "/sbin/umount")
    var probes = runner.probes()
    assert_equal(len(probes), 1)
    assert_true(probes[0], "the front answered while umount ran")


def test_a_start_whose_mount_fails_serves_and_says_why() raises:
    """When `mount_nfs` is refused at every try, the start still serves, its
    problem is `not mounted: <point> (mounting <point> did not succeed in 2
    tries: <the refusal on one line>)`, and its stop unmounts nothing.
    Catches: a node that does not start because its Mac's mount is busy, or
    a stop that unmounts a mount that is not its own."""
    var root = scratch("nfs-start-fails")
    var settings = _settings(root, True)
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    for _ in range(2):
        runner.answer("/sbin/mount_nfs", False, stderr="mount_nfs: can't mount\n  busy\n")
    var mounter = Mounter[FakeRunner, LinesSpeaker](runner.copy(), speaker.copy(), settings, geteuid())
    var serving = start_nfs(settings, nfs_of("nfs-start-fails-fs"), mounter^, _lanes())
    assert_equal(
        serving.problem().value(),
        String(
            "not mounted: ",
            settings.mountpoint,
            " (mounting ",
            settings.mountpoint,
            " did not succeed in 2 tries: mount_nfs: can't mount; busy)",
        ),
    )
    assert_true(answers_null(serving.front().port()))
    var before = len(runner.calls())
    _ = serving^.stop()
    assert_equal(len(runner.calls()), before, "a stop unmounts nothing it did not mount")


def test_a_mount_found_at_the_point_is_kept_or_replaced_by_its_address() raises:
    """A mount listed at the point with no note of its address is kept (no
    `mount_nfs`) and unmounted at the stop; one noted as made from another
    address is unmounted and mounted again from this one. Catches: a
    restart that mounts a second time over its own mount, or one that keeps
    a mount of a server that is gone."""
    var root = scratch("nfs-start-found")
    var settings = _settings(root, True)
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var listed = String("127.0.0.1:/ on ", settings.mountpoint, " (nfs, read-only)\n")
    runner.answer("/sbin/mount", True, stdout=listed)
    var mounter = Mounter[FakeRunner, LinesSpeaker](runner.copy(), speaker.copy(), settings, geteuid())
    var kept = start_nfs(settings, nfs_of("nfs-start-found-fs"), mounter^, _lanes())
    assert_equal(len(runner.programs()), 1)
    runner.answer("/sbin/mount", True, stdout=listed)
    _ = kept^.stop()
    var programs = runner.programs()
    assert_equal(len(programs), 3)
    assert_equal(programs[2], "/sbin/umount")
    var other_root = scratch("nfs-start-other")
    var other_settings = _settings(other_root, True)
    makedirs(other_settings.mountpoint, exist_ok=True)
    var other_runner = FakeRunner()
    var other_listed = String("127.0.0.1:/ on ", other_settings.mountpoint, " (nfs, read-only)\n")
    with open(String(other_settings.runtime_dir, "/nfs-mounted"), "w") as file:
        file.write("127.0.0.1:1")
    other_runner.answer("/sbin/mount", True, stdout=other_listed)
    other_runner.answer("/sbin/mount", True, stdout=other_listed)
    var other_mounter = Mounter[FakeRunner, LinesSpeaker](other_runner.copy(), speaker.copy(), other_settings, geteuid())
    var replaced = start_nfs(other_settings, nfs_of("nfs-start-other-fs"), other_mounter^, _lanes())
    var replacing = other_runner.programs()
    assert_equal(len(replacing), 4)
    assert_equal(replacing[0], "/sbin/mount")
    assert_equal(replacing[1], "/sbin/mount")
    assert_equal(replacing[2], "/sbin/umount")
    assert_equal(replacing[3], "/sbin/mount_nfs")
    assert_equal(mounted_from(other_settings.runtime_dir).value(), String("127.0.0.1:", replaced.front().port()))
    _ = replaced^.stop()


def test_a_mount_point_that_cannot_be_made_is_a_problem_and_a_note_not_written_fails() raises:
    """A mount point below a file cannot be made: the start serves, its
    problem names the mount point, and no `mount_nfs` runs. A mount whose
    address cannot be noted (the runtime folder is a file) is unmounted and
    the start fails, saying so. Catches: a mount made that the next start
    cannot tell for its own, or a start that fails for a mount point it
    could serve without."""
    var root = scratch("nfs-start-made")
    var a_file = String(root, "/a-file")
    write_file(a_file, List[UInt8](), 0o644)
    var below = NfsSettings(String(a_file, "/mnt"), root, "127.0.0.1:0", True, None, 2000, 1000, 64, 64, 20_000, 90_000, 20_000)
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = Mounter[FakeRunner, LinesSpeaker](runner.copy(), speaker.copy(), below, geteuid())
    var serving = start_nfs(below, nfs_of("nfs-start-made-fs"), mounter^, _lanes())
    var problem = serving.problem().value().copy()
    assert_true(problem.startswith(String("not mounted: ", below.mountpoint, " (fs.mountpoint ", below.mountpoint, ": ")), problem)
    assert_true(answers_null(serving.front().port()))
    _ = serving^.stop()
    var programs = runner.programs()
    assert_equal(len(programs), 1)
    assert_equal(programs[0], "/sbin/mount")
    var unnoted = NfsSettings(String(root, "/mnt"), a_file, "127.0.0.1:0", True, None, 2000, 1000, 64, 64, 20_000, 90_000, 20_000)
    var noting = FakeRunner()
    var note_mounter = Mounter[FakeRunner, LinesSpeaker](noting.copy(), speaker.copy(), unnoted, geteuid())
    var said = String()
    try:
        _ = start_nfs(unnoted, nfs_of("nfs-start-unnoted-fs"), note_mounter^, _lanes())
    except e:
        said = String(e)
    assert_true(said.startswith("writing the address of the mount: "), said)
    var ran = noting.programs()
    assert_equal(len(ran), 3)
    assert_equal(ran[0], "/sbin/mount")
    assert_equal(ran[1], "/sbin/mount_nfs")
    assert_equal(ran[2], "/sbin/mount")


def test_a_start_with_mount_off_runs_no_command_and_one_of_an_unknown_user_fails() raises:
    """With `fs.nfs.mount` off the front serves and neither its start nor
    its stop runs a command; a start whose mount user the machine lacks
    fails, saying so, having run only `id`. Catches: a mount made where the
    node file says not to, or a start that serves before it knows who
    mounts."""
    var root = scratch("nfs-start-off")
    var settings = _settings(root, False)
    var runner = FakeRunner()
    var speaker = LinesSpeaker()
    var mounter = Mounter[FakeRunner, LinesSpeaker](runner.copy(), speaker.copy(), settings, geteuid())
    var serving = start_nfs(settings, nfs_of("nfs-start-off-fs"), mounter^, _lanes())
    assert_true(answers_null(serving.front().port()))
    _ = serving^.stop()
    assert_equal(len(runner.calls()), 0)
    var ghost_settings = _settings(scratch("nfs-start-ghost"), True, String("ghost"))
    var ghost_runner = FakeRunner()
    ghost_runner.answer("/usr/bin/id", False, stderr="id: ghost: no such user\n")
    var ghost = Mounter[FakeRunner, LinesSpeaker](ghost_runner.copy(), speaker.copy(), ghost_settings, 0)
    try:
        _ = start_nfs(ghost_settings, nfs_of("nfs-start-ghost-fs"), ghost^, _lanes())
        raise Error("a start with an unknown mount user served")
    except e:
        assert_equal(String(e), "fs.nfs.mount_user ghost: id: ghost: no such user")
    var programs = ghost_runner.programs()
    assert_equal(len(programs), 1)
    assert_equal(programs[0], "/usr/bin/id")


comptime RefusingAcceptor = NfsAcceptor[PackFiles, VirtualTicks, LinesSpeaker, ManualClock, RefusingListener]
"""The acceptor of a listener that refuses while the test says so."""
comptime T0_NS: UInt64 = 1_000_000_000
"""Where the manual clocks of the tests start."""


def _answers_null(mut client: NfsClient) raises -> Bool:
    var reply = client.call(client.wire.frame(NFS_PROGRAM, NULL, True, ME_UID, ME_GID, List[UInt8]()))
    return reply.accepted == 0 and reply.body.done()


def test_a_failed_accept_is_counted_said_once_and_not_retried_until_a_connection_ends_or_the_backoff_passes() raises:
    """With a connection waiting and every accept failing EMFILE (the
    process out of descriptors, which leaves the connection waiting and the
    listener readable): the first turn asks one accept, counts it and says
    so on stderr; three more turns ask none; once the backoff passes on the
    clock one turn asks one more, counted, not said again (the same
    episode); once accepts succeed, the next accept after the backoff takes
    the connection and serves it. A second episode is said again, and the
    end of a connection lets the acceptor ask again with no backoff passed.
    Catches: an acceptor that asks again at once while the listener stays
    readable (a thread spinning at full CPU), a failure not counted or said
    at every ask, or one that waits for the backoff when a connection's end
    freed a descriptor."""
    var refusals = Refusals()
    refusals.refuse(EMFILE)
    var clock = ManualClock(start_ns=T0_NS)
    var speaker = LinesSpeaker()
    var backoff_ns = UInt64(ACCEPT_BACKOFF_MS) * 1_000_000
    var said = String(
        "tierstore fs: an NFS accept failed (errno 24): no connection is accepted until one ends or ",
        ACCEPT_BACKOFF_MS,
        " ms pass",
    )
    var acceptor = RefusingAcceptor(
        RefusingListener(refusals), nfs_of("nfs-accept-refused"), _lanes(), JUKEBOX_MS, clock.copy(), speaker.copy()
    )
    var first = NfsClient(acceptor.port())
    acceptor.turn()
    assert_equal(refusals.calls(), 1, "the waiting connection is asked for")
    assert_equal(acceptor.counts.accept_failed, 1)
    for _ in range(3):
        acceptor.turn()
    assert_equal(refusals.calls(), 1, "no accept is asked while the failure holds")
    assert_equal(len(speaker.err_lines()), 1)
    assert_equal(speaker.err_lines()[0], said)
    clock.advance_ns(backoff_ns)
    acceptor.turn()
    assert_equal(refusals.calls(), 2, "the backoff passed: one accept more")
    assert_equal(acceptor.counts.accept_failed, 2)
    assert_equal(len(speaker.err_lines()), 1, "an episode is said once")
    refusals.allow()
    clock.advance_ns(backoff_ns)
    acceptor.turn()
    assert_equal(refusals.calls(), 3)
    assert_true(_answers_null(first), "the connection accepted at last is served")
    refusals.refuse(EMFILE)
    var second = NfsClient(acceptor.port())
    acceptor.turn()
    assert_equal(refusals.calls(), 4)
    assert_equal(len(speaker.err_lines()), 2, "a new episode is said again")
    assert_equal(speaker.err_lines()[1], said)
    _ = first^
    var turns = 0
    while refusals.calls() == 4 and turns < 200:
        acceptor.turn()
        turns += 1
    assert_equal(refusals.calls(), 5, "a connection's end lets the acceptor ask again")
    var counts = acceptor.finish()
    assert_equal(counts.accept_failed, 4)
    assert_equal(counts.served, 1)
    assert_equal(counts.ended_otherwise, 0)
    assert_equal(len(speaker.err_lines()), 2)
    _ = second^

def test_an_accept_its_client_aborted_is_counted_and_asked_again_at_the_next_turn() raises:
    """An accept that fails ECONNABORTED (the client gone before it was
    taken, which takes it off the queue) is counted, not said, and the next
    turn asks again with no backoff; once accepts succeed the connection is
    served. Catches: an aborted connection that holds every other one for
    the backoff."""
    var refusals = Refusals()
    refusals.refuse(ECONNABORTED)
    var speaker = LinesSpeaker()
    var acceptor = RefusingAcceptor(
        RefusingListener(refusals), nfs_of("nfs-accept-aborted"), _lanes(), JUKEBOX_MS, ManualClock(T0_NS), speaker.copy()
    )
    var client = NfsClient(acceptor.port())
    acceptor.turn()
    assert_equal(refusals.calls(), 1)
    acceptor.turn()
    assert_equal(refusals.calls(), 2, "asked again at the next turn")
    assert_equal(acceptor.counts.accept_failed, 2)
    assert_equal(len(speaker.err_lines()), 0)
    refusals.allow()
    acceptor.turn()
    assert_equal(refusals.calls(), 3)
    assert_true(_answers_null(client))
    var counts = acceptor.finish()
    assert_equal(counts.accept_failed, 2)
    assert_equal(counts.served, 1)
    _ = client^


def test_lanes_whose_queue_cannot_hold_a_call_of_every_connection_are_refused() raises:
    """Lanes of 4 connections and a queue of 3 are refused, `NfsLanes: an
    I/O queue of 3 holds fewer calls than the 4 connections`, and a queue of
    4 serves. Catches: a lane that can be full when a connection hands it its
    call, which the connection could only try again and again."""
    var said = String()
    try:
        _ = _serve("nfs-front-lanes", NfsLanes(1, 1, 3, 4))
    except e:
        said = String(e)
    assert_equal(said, "NfsLanes: an I/O queue of 3 holds fewer calls than the 4 connections")
    var front = _serve("nfs-front-lanes-ok", NfsLanes(1, 1, 4, 4))
    assert_true(answers_null(front.port()))
    _ = front^.stop()


def test_a_failure_after_the_backoff_passed_with_no_connection_waiting_is_said_again() raises:
    """A failed accept (EMFILE) is said; its connection then goes away
    before any accept takes it, and once the backoff passes a turn finds no
    connection waiting, which ends the row of failures; a failure of the
    next connection is said again, with no accept having succeeded between.
    Catches: a row of failures that lasts through a quiet listener, so a
    failure days later is never said."""
    var refusals = Refusals()
    refusals.refuse(EMFILE)
    var clock = ManualClock(start_ns=T0_NS)
    var speaker = LinesSpeaker()
    var acceptor = RefusingAcceptor(
        RefusingListener(refusals), nfs_of("nfs-accept-quiet"), _lanes(), JUKEBOX_MS, clock.copy(), speaker.copy()
    )
    var first = NfsClient(acceptor.port())
    acceptor.turn()
    assert_equal(refusals.calls(), 1)
    assert_equal(len(speaker.err_lines()), 1)
    assert_equal(acceptor.listener.drop_waiting(), 1, "the waiting connection goes away")
    clock.advance_ns(UInt64(ACCEPT_BACKOFF_MS) * 1_000_000)
    acceptor.turn()
    assert_equal(refusals.calls(), 1, "a quiet listener asks no accept")
    var second = NfsClient(acceptor.port())
    acceptor.turn()
    assert_equal(refusals.calls(), 2)
    assert_equal(acceptor.counts.accept_failed, 2)
    assert_equal(len(speaker.err_lines()), 2, "the failure after the quiet turn is said again")
    assert_equal(speaker.err_lines()[1], speaker.err_lines()[0])
    var counts = acceptor.finish()
    assert_equal(counts.served, 0)
    _ = first^
    _ = second^


def main() raises:
    test_the_front_serves_calls_of_several_connections_over_tcp()
    test_a_call_split_across_writes_and_calls_sent_together_are_answered_in_order()
    test_a_record_too_large_or_not_a_call_ends_its_connection_and_no_other()
    test_a_client_that_reads_its_replies_late_gets_every_one_whole_and_in_order()
    test_a_connection_cut_inside_a_call_ends_and_the_front_serves_on()
    test_a_connection_beyond_the_most_served_at_once_is_closed_and_counted()
    test_a_listen_address_that_is_not_an_ipv4_address_and_a_port_is_refused()
    test_a_stop_ends_a_connection_its_client_keeps_open()
    test_an_address_that_cannot_be_bound_is_refused_by_name()
    test_a_failed_accept_is_counted_said_once_and_not_retried_until_a_connection_ends_or_the_backoff_passes()
    test_a_failure_after_the_backoff_passed_with_no_connection_waiting_is_said_again()
    test_an_accept_its_client_aborted_is_counted_and_asked_again_at_the_next_turn()
    test_lanes_whose_queue_cannot_hold_a_call_of_every_connection_are_refused()
    test_a_start_serves_then_mounts_and_a_stop_unmounts_while_still_serving()
    test_a_start_whose_mount_fails_serves_and_says_why()
    test_a_mount_found_at_the_point_is_kept_or_replaced_by_its_address()
    test_a_mount_point_that_cannot_be_made_is_a_problem_and_a_note_not_written_fails()
    test_a_start_with_mount_off_runs_no_command_and_one_of_an_unknown_user_fails()
