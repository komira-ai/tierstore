# =============================================================================
# test_nfs_fill_wait.mojo: a READ of the NFS front that waits for its fill
# while the front answers every other call, and is answered NFS3ERR_JUKEBOX
# once `fs.nfs.jukebox_after` passes (the Rust release's crates/tierstore/
# src/server/treefs/nfs/engine_read_tests.rs, `a_served_read_that_outwaits_
# the_patience_is_jukebox_and_the_next_answers`). The front is served over
# TCP on a loopback port the system picks, its wait read on a `ManualClock`
# the test moves, behind a fill that does not answer until the test opens
# its gate (`FillGate`). A reply is waited for at most `ANSWER_WAIT_MS`: a
# front that never answers fails the test instead of hanging it.
# =============================================================================

from std.testing import assert_equal

from clock import ManualClock
from nfs3_server import MOUNT_PROGRAM, NfsStatus
from tierstore_trees import LinesSpeaker, VirtualTicks
from tierstore_trees.fs_testing import FillGate, PackFiles

from tierstore_fs.nfs_front import NfsFront, NfsLanes
from tierstore_fs.nfs_testing import GETATTR, LOOKUP, READ, NfsClient, be32, be64, fh, named, nfs_of, opaque, reply_of

comptime ManualFront = NfsFront[PackFiles, VirtualTicks, LinesSpeaker, ManualClock]
"""A front of the sample tree on a clock the test moves."""
comptime JUKEBOX_MS = 20_000
"""`fs.nfs.jukebox_after` of the test: the default."""
comptime T0_NS: UInt64 = 1_000_000_000
"""Where the test's clock starts."""


def _mount(mut client: NfsClient) raises -> List[UInt8]:
    var args = List[UInt8]()
    opaque(args, "/".as_bytes())
    var reply = client.call(client.wire.frame(MOUNT_PROGRAM, 1, True, 0, 0, args))
    assert_equal(reply.status(), 0)
    return reply.body.opaque()


def _tool(mut client: NfsClient) raises -> List[UInt8]:
    """The handle of `files/bin/tool`, looked up over `client`."""
    var at = _mount(client)
    for name in [String("files"), String("bin"), String("tool")]:
        var reply = client.call(client.wire.me(LOOKUP, named(at, name)))
        assert_equal(reply.status(), 0, String("LOOKUP ", name))
        at = reply.body.opaque()
    return at^


def _read_args(handle: List[UInt8]) -> List[UInt8]:
    """The arguments of a READ of the first 100 bytes of `handle`."""
    var args = fh(handle)
    be64(args, 0)
    be32(args, 100)
    return args^


def test_a_read_waiting_for_its_fill_holds_up_no_other_call_and_is_answered_jukebox_after_the_wait() raises:
    """With two connections, a READ of `files/bin/tool` whose fill does not
    answer: a GETATTR and a LOOKUP on the other connection are answered
    while it waits; once `fs.nfs.jukebox_after` passes on the clock the READ
    is answered NFS3ERR_JUKEBOX; once the fill lands a READ again is
    answered with the bytes, and the fill was asked once. Catches: a fill
    that holds every call of every connection for its length (a hang on a
    hard mount), a READ that waits for its fill past `fs.nfs.jukebox_after`,
    or a READ after the fill that fills again."""
    var gate = FillGate()
    var nfs = nfs_of("nfs-front-jukebox")
    nfs.core().spans().gate = gate.copy()
    var clock = ManualClock(start_ns=T0_NS)
    var front = ManualFront.serve(
        "127.0.0.1:0", nfs^, NfsLanes(2, 2, 8, 8), JUKEBOX_MS, clock.copy(), LinesSpeaker()
    )
    var reader = NfsClient(front.port())
    var tool = _tool(reader)
    var other = NfsClient(front.port())
    var root = _mount(other)
    reader.send(Span(reader.wire.me(READ, _read_args(tool))))
    var waiting_xid = reader.wire.xid
    gate.wait_entered(1)
    var attr = other.call(other.wire.me(GETATTR, fh(root)))
    assert_equal(attr.status(), 0, "a GETATTR while the fill waits")
    var looked = other.call(other.wire.me(LOOKUP, named(root, "files")))
    assert_equal(looked.status(), 0, "a LOOKUP while the fill waits")
    clock.advance_ns(UInt64(JUKEBOX_MS) * 1_000_000)
    var waited = reply_of(reader.record(), waiting_xid)
    assert_equal(waited.status(), NfsStatus.JUKEBOX.value, "the READ past the wait")
    gate.open()
    var reply = reader.call(reader.wire.me(READ, _read_args(tool)))
    assert_equal(reply.status(), 0)
    _ = reply.body.post_op_attr()
    assert_equal(reply.body.u32(), 10)
    assert_equal(reply.body.u32(), 1)
    assert_equal(String(from_utf8=Span(reply.body.opaque())), "tool bytes")
    assert_equal(gate.entered(), 1, "the fill was asked once")
    var counts = front^.stop()
    assert_equal(counts.served, 2)
    _ = reader^
    _ = other^


def main() raises:
    test_a_read_waiting_for_its_fill_holds_up_no_other_call_and_is_answered_jukebox_after_the_wait()
