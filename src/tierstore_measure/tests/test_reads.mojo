# =============================================================================
# test_reads.mojo: the pieces of an arm's reads (tierstore_measure/reads.mojo):
# every answer checked before it is counted, the pages and objects read, and
# a request the mount refuses or a thread the kernel will not confine failing
# by name.
# =============================================================================

from std.memory import ArcPointer
from std.testing import assert_equal, assert_true

from fuse import EntryOut, FuseDevice, Opcode
from tierstore_fs.serving import serve_connection
from tierstore_fs.testing import BIG_LEN, FakeKernel, KernelEnd, name_body
from tierstore_service.testing import scratch
from tierstore_trees import ROOT

from tierstore_measure import OBJECTS, READ_BYTES
from tierstore_measure.reads import ask, check_object, check_page, confine, init_body, object_bytes, object_key, require, tree_core, tree_offset


def _page(offset: Int) -> List[UInt8]:
    var out = List[UInt8]()
    for j in range(READ_BYTES):
        out.append(UInt8((offset + j) % 251))
    return out^


def _page_refusal(errno: Int, body: List[UInt8], offset: Int) -> String:
    try:
        check_page(errno, Span(body), offset)
        return String("taken")
    except e:
        return String(e)


def _object_refusal(answer: String, i: Int) -> String:
    try:
        check_object(answer, i)
        return String("taken")
    except e:
        return String(e)


def _answer(status: String, body: List[UInt8]) -> String:
    return String("HTTP/1.1 ", status, "\r\nContent-Length: ", len(body), "\r\n\r\n", String(unsafe_from_utf8=Span(body)))


def test_a_page_is_counted_only_when_it_is_the_page_asked_for() raises:
    """The page of big.bin at an offset passes; a refusal, a short answer and
    a wrong byte are each refused, naming the offset.
    Catches: a refused or wrong read timed and counted as a read."""
    assert_equal(_page_refusal(0, _page(4096), 4096), "taken")
    assert_equal(_page_refusal(2, _page(4096), 4096), "shared-host: a read of big.bin at 4096 was refused with errno 2")
    var short = List[UInt8]()
    for j in range(100):
        short.append(UInt8((4096 + j) % 251))
    assert_equal(_page_refusal(0, short, 4096), "shared-host: a read of big.bin at 4096 answered 100 bytes")
    var wrong = _page(4096)
    wrong[17] = wrong[17] + 1
    assert_equal(_page_refusal(0, wrong, 4096), "shared-host: a read of big.bin at 4096 answered a wrong byte at 4113")


def test_an_object_is_counted_only_when_it_is_the_object_asked_for() raises:
    """A 200 with the object's bytes passes; another status and other bytes
    are each refused, naming the key.
    Catches: a refused GET (a 403 of a bad signature, a 404) timed and
    counted as a read."""
    assert_equal(_object_refusal(_answer("200 OK", object_bytes(3)), 3), "taken")
    assert_equal(
        _object_refusal(_answer("404 Not Found", List[UInt8]()), 3), "shared-host: a GET of t26/object-3 answered 404 Not Found"
    )
    assert_equal(
        _object_refusal(_answer("200 OK", object_bytes(4)), 3), "shared-host: a GET of t26/object-3 answered other bytes"
    )


def test_the_reads_cover_big_bin_and_the_objects_are_letters() raises:
    """Every read starts on a page of big.bin and ends inside it, the first 73
    reads start on 73 different pages, and each object is `READ_BYTES`
    letters.
    Catches: a read past the end of the file, answered short and refused,
    or reads of one page only, which the kernel's cache would answer."""
    var seen = List[Bool](length=BIG_LEN // READ_BYTES + 1, fill=False)
    var distinct = 0
    for i in range(1000):
        var offset = tree_offset(i)
        assert_equal(offset % READ_BYTES, 0)
        assert_true(offset + READ_BYTES <= BIG_LEN)
        if i < 73 and not seen[offset // READ_BYTES]:
            seen[offset // READ_BYTES] = True
            distinct += 1
    assert_equal(distinct, 73)
    assert_equal(tree_offset(0), 0)
    assert_equal(tree_offset(1), 35 * READ_BYTES)
    assert_equal(object_key(OBJECTS - 1), "t26/object-63")
    var bytes = object_bytes(1)
    assert_equal(len(bytes), READ_BYTES)
    assert_equal(Int(bytes[0]), 98)
    assert_equal(Int(bytes[25]), 97)


def test_a_request_the_mount_refuses_fails_by_name() raises:
    """An UNLINK, which the read-only mount refuses, fails with its errno,
    and a LOOKUP of `files` answers its entry.
    Catches: a refusal of the mount taken as an answer, so the reads would
    read a handle that is not there."""
    var wire = FakeKernel()
    _ = wire.send(Opcode.INIT.code(), 0, init_body())
    var none = List[ArcPointer[FuseDevice]]()
    var readers = serve_connection(tree_core(scratch("t26-ask")), wire.device, none, KernelEnd.none())
    var failure = String("taken")
    try:
        _ = ask(wire, Opcode.UNLINK.code(), ROOT, name_body("files"))
    except e:
        failure = String(e)
    assert_equal(failure, String("shared-host: the mount refused request ", Opcode.UNLINK.code(), " on 1 with errno 30"))
    var files = EntryOut.decode(ask(wire, Opcode.LOOKUP.code(), ROOT, name_body("files")).body)
    assert_true(files.nodeid > ROOT)
    _ = wire.send(Opcode.DESTROY.code(), 0, List[UInt8]())
    _ = readers.join()


def test_a_thread_the_kernel_will_not_confine_fails_by_name() raises:
    """A confinement to no CPU fails naming who and where; `require` raises
    what it is given.
    Catches: tierstore or a client run unconfined in the reserved arm
    without a word."""
    var failure = String("taken")
    try:
        confine(List[Int](), "an S3 client")
    except e:
        failure = String(e)
    assert_equal(failure, "shared-host: an S3 client could not be confined to the CPUs none")
    var not_done = String("taken")
    try:
        require(False, "it was not done")
    except e:
        not_done = String(e)
    assert_equal(not_done, "shared-host: it was not done")
    require(True, "never raised")


def main() raises:
    test_a_page_is_counted_only_when_it_is_the_page_asked_for()
    test_an_object_is_counted_only_when_it_is_the_object_asked_for()
    test_the_reads_cover_big_bin_and_the_objects_are_letters()
    test_a_request_the_mount_refuses_fails_by_name()
    test_a_thread_the_kernel_will_not_confine_fails_by_name()
