# =============================================================================
# test_mount_system.mojo: what `tierstore mount` asks of the system, tested
# where it needs no privilege and no network (the Rust release's crates/
# tierstore/src/server/verbs/mount_system_tests.rs): the mount table as the
# verb reads it, the link that stands for a bind on macOS and on Linux without
# CAP_SYS_ADMIN (ordinary file code, on scratch folders), which Linux process
# binds, the refusals of the bind mounter that need no privilege, how a failed
# call of the service is told (`said`, `code_name`, `fault_of`), the gRPC
# client against a socket nobody listens on (a path in the scratch folder, no
# network), and the system's waits at zero milliseconds. The bind itself needs
# root and a mount table of its own: only the Rust release's ignored
# integration test runs it.
# =============================================================================

from std.collections import Optional
from std.os import makedirs
from std.sys.info import CompilationTarget
from std.testing import assert_equal, assert_false, assert_true

from libc.path_calls import FileKind, lstat, readlink
from tierstore_trees.mount_grpc import UnixCalls, fault_of
from tierstore_trees.mount_node import os_words, source_of
from tierstore_trees.mount_service import (
    CODE_FAILED_PRECONDITION,
    CODE_UNAVAILABLE,
    FAULT_ANSWERED,
    FAULT_CLOSED,
    FAULT_SILENT,
    Fault,
    MOUNT_BOUND_MS,
    PREPARE_BOUND_MS,
    RELEASE_BOUND_MS,
    code_name,
    said,
)
from tierstore_trees.mount_system import (
    BindMounter,
    LinkMounter,
    SystemMounter,
    Way,
    _hex_value,
    admin,
    mount_points,
    mounter_of,
    system_mounter,
)
from tierstore_trees.mount_waits import SystemWaits
from tierstore_trees.testing import scratch


def _status(effective: String) -> Optional[String]:
    """A `/proc/<pid>/status` whose effective capabilities are `effective`."""
    return Optional[String](
        String(
            "Name:\ttierstore\nCapInh:\t0000000000000000\nCapPrm:\t000001ffffffffff\nCapEff:\t",
            effective,
            "\nCapBnd:\t000001ffffffffff\n",
        )
    )


def test_the_mount_points_are_the_fifth_fields_with_their_escapes_undone() raises:
    """The mount point is the fifth field of each line of a `mountinfo` table,
    with the kernel's octal escapes of a space, a tab, a new line and a
    backslash undone; a `\\` not followed by three octal digits is kept as it
    is, and a line too short to have a mount point is skipped. Catches a mount
    point of a path with a space that is never found (a mount taken as gone),
    or an escape undone where the kernel wrote none. Ports
    `the_mount_points_are_the_fifth_fields_with_their_escapes_undone`."""
    var table = String(
        "22 1 0:21 / /proc rw,nosuid shared:5 - proc proc rw\n",
        "98 29 0:54 /mount-provider/74/70/0 /home/a\\040b/mnt ro,nosuid,nodev shared:9 - fuse.tierstore tierstore ro\n",
        "99 29 0:54 / /tab\\011new\\012back\\134slash rw - fuse fuse rw\n",
        "100 29 0:54 / /odd\\04x\\9 rw - fuse fuse rw\n",
        "short line\n",
    )
    var points = mount_points(table)
    assert_equal(len(points), 4)
    assert_equal(points[0], "/proc")
    assert_equal(points[1], "/home/a b/mnt")
    assert_equal(points[2], "/tab\tnew\nback\\slash")
    assert_equal(points[3], "/odd\\04x\\9")
    assert_equal(len(mount_points("")), 0)


def test_a_link_is_made_only_where_nothing_is_and_only_a_link_is_removed() raises:
    """The link is made only where nothing is (a path that is a link already,
    or a directory, is refused and left as it was), to a directory that need
    not be there; a path is mounted while it is a link, also one that points
    at nothing; an unmount removes a link and refuses anything else, leaving
    it; and a path that cannot be looked at is an error, not `not mounted`.
    Catches a link made over what is there, a directory removed by an
    unmount, or a path below a file taken as not mounted. Ports
    `a_link_is_made_only_where_nothing_is_and_only_a_link_is_removed`."""
    var root = scratch("msys_link")
    var link = LinkMounter()
    assert_true(link.way() == Way.LINK)
    var at = String(root, "/tree")
    var from_dir = String(root, "/absent/tree")
    assert_false(link.mounted(at))
    link.bind(from_dir, at)
    assert_equal(readlink(at), from_dir)
    assert_true(link.mounted(at))
    var again = Optional[String]()
    try:
        link.bind(String(root, "/other"), at)
    except e:
        again = String(e)
    assert_true(Bool(again))
    assert_true("(errno 17)" in again.value(), again.value())
    assert_equal(readlink(at), from_dir)
    link.unmount(at)
    assert_false(Bool(lstat(at)))
    assert_false(link.mounted(at))
    var absent = Optional[String]()
    try:
        link.unmount(at)
    except e:
        absent = String(e)
    assert_equal(absent.value(), "not a link")

    var held = String(root, "/held")
    makedirs(held, exist_ok=True)
    assert_false(link.mounted(held))
    var refused = Optional[String]()
    try:
        link.bind(from_dir, held)
    except e:
        refused = String(e)
    assert_true(Bool(refused))
    assert_true("(errno 17)" in refused.value(), refused.value())
    var kept = Optional[String]()
    try:
        link.unmount(held)
    except e:
        kept = String(e)
    assert_equal(kept.value(), "not a link")
    assert_true(lstat(held).value().kind == FileKind.DIRECTORY)

    var file = String(root, "/file")
    with open(file, "w") as f:
        f.write("x")
    var below = String(file, "/inner")
    var looked = Optional[String]()
    try:
        _ = link.mounted(below)
    except e:
        looked = String(e)
    assert_equal(os_words(looked.value()), "Not a directory (os error 20)")
    var removed = Optional[String]()
    try:
        link.unmount(below)
    except e:
        removed = String(e)
    assert_equal(os_words(removed.value()), "Not a directory (os error 20)")


def test_only_a_process_with_cap_sys_admin_binds() raises:
    """A process binds only with CAP_SYS_ADMIN in the effective set of its
    status (`CapEff:`), whatever else it has, and is given the link otherwise;
    a set that cannot be read (no status, no `CapEff:` line, a value that is
    not hex) is taken as a yes, so the bind is tried and its refusal said; and
    the system's mounter is chosen by this process's own status. Catches a
    bind tried by a process that cannot make one, or a link given to one that
    can. Ports `on_linux_only_a_process_with_cap_sys_admin_binds`."""
    # Root's whole set; CAP_SYS_ADMIN alone (bit 21); every bit but it; none.
    assert_true(admin(_status("000001ffffffffff")))
    assert_true(admin(_status("0000000000200000")))
    assert_false(admin(_status("000001ffffdfffff")))
    assert_false(admin(_status("0000000000000000")))
    # What cannot be read is taken as a yes: no file, no `CapEff:` line, a value that is not hex.
    assert_true(admin(Optional[String]()))
    assert_true(admin(Optional[String](String("Name:\ttierstore\n"))))
    assert_true(admin(_status("not hex")))
    comptime if CompilationTarget.is_linux():
        assert_true(mounter_of(_status("0000000000200000")).way() == Way.BIND)
        assert_true(mounter_of(_status("0000000000000000")).way() == Way.LINK)
    else:
        assert_true(mounter_of(_status("0000000000200000")).way() == Way.LINK)
        assert_true(system_mounter().way() == Way.LINK)


def test_the_bind_mounter_finds_no_mount_at_a_plain_directory_and_refuses_what_it_cannot_do() raises:
    """A scratch directory is not a mount point, an unmount of it is refused
    and a bind of a source that is not there is refused, leaving nothing
    mounted; a process without CAP_SYS_ADMIN is refused a bind of a directory
    that is there too (a process with it skips that step, saying so, for the
    bind would be made). Catches a plain directory taken as mounted, or a
    refused bind that leaves a mount behind. Ports
    `the_linux_mounter_finds_no_mount_at_a_plain_directory_and_refuses_what_it_cannot_do`."""
    comptime if CompilationTarget.is_linux():
        var root = scratch("msys_bind")
        var plain = String(root, "/plain")
        var source = String(root, "/source")
        makedirs(plain, exist_ok=True)
        makedirs(source, exist_ok=True)
        var bind = BindMounter()
        assert_true(bind.way() == Way.BIND)
        assert_false(bind.mounted(plain))
        var unmounted = Optional[String]()
        try:
            bind.unmount(plain)
        except e:
            unmounted = String(e)
        assert_true(Bool(unmounted))
        var bound = Optional[String]()
        try:
            bind.bind(String(root, "/absent"), plain)
        except e:
            bound = String(e)
        assert_true(Bool(bound))
        assert_false(bind.mounted(plain))
        if system_mounter().way() == Way.LINK:
            var refused = Optional[String]()
            try:
                bind.bind(source, plain)
            except e:
                refused = String(e)
            assert_true(Bool(refused))
            assert_false(bind.mounted(plain))
        else:
            print("skipped: this process has CAP_SYS_ADMIN, so a bind of a directory that is there would be made")
    else:
        print("skipped: the bind mounter is Linux's; this system mounts with links")


def test_every_status_is_written_as_tonic_writes_it() raises:
    """A gRPC status is written as tonic's `Debug` writes it, and a number that
    is no status (and `2`, tonic's `Unknown`) is `Unknown`. Catches a status
    told with a number or another case in the words of a person's error."""
    var names = List[String]()
    names.append("Ok")
    names.append("Cancelled")
    names.append("Unknown")
    names.append("InvalidArgument")
    names.append("DeadlineExceeded")
    names.append("NotFound")
    names.append("AlreadyExists")
    names.append("PermissionDenied")
    names.append("ResourceExhausted")
    names.append("FailedPrecondition")
    names.append("Aborted")
    names.append("OutOfRange")
    names.append("Unimplemented")
    names.append("Internal")
    names.append("Unavailable")
    names.append("DataLoss")
    names.append("Unauthenticated")
    for code in range(len(names)):
        assert_equal(code_name(code), names[code], String(code))
    assert_equal(code_name(17), "Unknown")
    assert_equal(code_name(-1), "Unknown")


def test_a_failed_call_is_told_naming_the_socket() raises:
    """A fault is told in the Rust release's words, each naming the socket: a
    socket that refuses the user asks to be added to the service's group, one
    that is not there says no mount service is at it with the system's error,
    a call with no protocol answer says what it was, and an answered status
    names the status and the reason. Catches a refusal told as a missing
    service, or a status told without its name."""
    var calls = UnixCalls(String("node/mount.sock"))
    assert_equal(
        said(calls, Fault.closed("Permission denied (os error 13)", True)),
        "cannot open node/mount.sock: permission denied; ask to be added to the mount service's group",
    )
    assert_equal(
        said(calls, Fault.closed("No such file or directory (os error 2)", False)),
        "no mount service at node/mount.sock: No such file or directory (os error 2)",
    )
    assert_equal(
        said(calls, Fault.silent("Mount", "no answer within 30000 ms")),
        "the mount service at node/mount.sock: Mount: no answer within 30000 ms",
    )
    assert_equal(
        said(calls, Fault.answered(CODE_FAILED_PRECONDITION, "expired")),
        "the mount service at node/mount.sock answered FailedPrecondition: expired",
    )
    assert_equal(calls.at("/other.sock").socket(), "/other.sock")


def test_the_error_of_a_call_is_a_fault_of_its_kind() raises:
    """The komira error text of a failed call is told as a gRPC status
    (`[grpc:N] reason`, also after leading context), a socket that could not be
    connected to (its errno read as `os error`, and whether the user was
    refused), a request timeout (`no answer within <bound> ms`, for each
    call's bound), or anything else as the call's silence with komira's text.
    Catches a status taken as silence, a refusal of the user taken as a
    missing socket, or a timeout told as a transport error. Ports
    `a_call_with_no_answer_within_its_bound_is_told_so` at the seam its
    timing is read from."""
    var answered = fault_of("Prepare", "[grpc:14] the source is not prepared here", PREPARE_BOUND_MS)
    assert_equal(answered.kind, FAULT_ANSWERED)
    assert_true(answered.is_answered(CODE_UNAVAILABLE))
    assert_equal(answered.why, "the source is not prepared here")
    var context = fault_of("Mount", "call failed: [grpc:9] expired", MOUNT_BOUND_MS)
    assert_true(context.is_answered(CODE_FAILED_PRECONDITION))
    assert_equal(context.why, "expired")

    var missing = fault_of("Mount", "unix_connect('/x.sock'): ENOENT (errno 2)", MOUNT_BOUND_MS)
    assert_equal(missing.kind, FAULT_CLOSED)
    assert_false(missing.denied)
    assert_equal(missing.why, "ENOENT (os error 2)")
    var refused = fault_of("Mount", "unix_connect('/x.sock'): EACCES (errno 13)", MOUNT_BOUND_MS)
    assert_equal(refused.kind, FAULT_CLOSED)
    assert_true(refused.denied)
    assert_equal(refused.why, "EACCES (os error 13)")

    var late = fault_of("Mount", "HttpError[TIMEOUT]: the request passed its time", MOUNT_BOUND_MS)
    assert_equal(late.kind, FAULT_SILENT)
    assert_equal(late.why, "Mount: no answer within 30000 ms")
    assert_equal(fault_of("Prepare", "HttpError[TIMEOUT]", PREPARE_BOUND_MS).why, "Prepare: no answer within 10000 ms")
    assert_equal(fault_of("Release", "HttpError[TIMEOUT]", RELEASE_BOUND_MS).why, "Release: no answer within 5000 ms")

    var other = fault_of("Release", "the stream was reset", RELEASE_BOUND_MS)
    assert_equal(other.kind, FAULT_SILENT)
    assert_equal(other.why, "Release: the stream was reset")


def _closed(told: Optional[Fault]) -> Bool:
    return Bool(told) and told.value().kind == FAULT_CLOSED and not told.value().denied


def test_a_socket_nobody_listens_on_is_told_as_no_mount_service() raises:
    """Each call of the system's client (`Prepare`, `Mount`, `Release`) on a
    socket path in the scratch folder where nothing listens fails as a socket
    that could not be connected to, not refused to the user, with the system's
    error read as `os error 2`, and a person is told `no mount service at
    <socket>`. Catches a missing socket told as a refusal, or as silence."""
    var socket = String(scratch("msys_calls"), "/nobody.sock")
    var source = source_of("/mnt/model")
    var calls = UnixCalls(socket)
    var prepared = Optional[Fault]()
    try:
        calls.prepare(source, "cas/l/x")
    except caught:
        prepared = caught.copy()
    var mounted = Optional[Fault]()
    try:
        _ = calls.mount(source)
    except caught:
        mounted = caught.copy()
    var released = Optional[Fault]()
    try:
        calls.release(source)
    except caught:
        released = caught.copy()
    assert_true(_closed(prepared))
    assert_true(_closed(mounted))
    assert_true(_closed(released))
    var why = prepared.value().why
    assert_true(why.endswith("(os error 2)"), why)
    assert_equal(said(calls, prepared.value()), String("no mount service at ", socket, ": ", why))
    assert_equal(calls.socket(), socket)


def test_a_zero_wait_returns_without_a_stop() raises:
    """The system's wait of zero milliseconds returns at once, giving no stop,
    and no stop is asked. Catches a wait that reports a stop nobody gave, or
    one that waits for a slice at zero."""
    var waits = SystemWaits()
    assert_false(waits.sleep_ms(0))
    assert_false(waits.stopped())
    assert_false(waits.sleep_ms(0))


def test_the_system_mounter_that_binds_refuses_what_it_cannot_do_and_finds_no_mount_at_a_plain_directory() raises:
    """The system's mounter, in its bind form, finds no mount at a scratch
    directory, refuses an unmount of it and a bind of a source that is not
    there, and leaves nothing mounted. Catches: a plain directory taken as
    mounted, or a refused bind that leaves a mount behind."""
    comptime if CompilationTarget.is_linux():
        var root = scratch("msys_system_bind")
        var plain = String(root, "/plain")
        makedirs(plain, exist_ok=True)
        var mounter = SystemMounter(False)
        assert_true(mounter.way() == Way.BIND)
        assert_false(mounter.mounted(plain))
        var unmounted = Optional[String]()
        try:
            mounter.unmount(plain)
        except e:
            unmounted = String(e)
        assert_true(Bool(unmounted))
        var bound = Optional[String]()
        try:
            mounter.bind(String(root, "/absent"), plain)
        except e:
            bound = String(e)
        assert_true(Bool(bound))
        assert_false(mounter.mounted(plain))
    else:
        print("skipped: the bind mounter is Linux's; this system mounts with links")


def test_a_capability_set_is_read_as_at_most_sixteen_hex_digits_of_either_case() raises:
    """A hex number of one to sixteen digits, of lower or upper case, is read;
    an empty text, a text of seventeen digits and a text with a digit that is
    not hex are none. Catches: a value read past 64 bits, or an upper-case
    digit refused."""
    assert_equal(_hex_value("ff").value(), UInt64(255))
    assert_equal(_hex_value("ABCDEF").value(), UInt64(0xABCDEF))
    assert_equal(_hex_value("ffffffffffffffff").value(), UInt64.MAX)
    assert_false(Bool(_hex_value("")))
    assert_false(Bool(_hex_value("00000000000000000")))
    assert_false(Bool(_hex_value("12g4")))


def main() raises:
    test_the_mount_points_are_the_fifth_fields_with_their_escapes_undone()
    test_a_link_is_made_only_where_nothing_is_and_only_a_link_is_removed()
    test_only_a_process_with_cap_sys_admin_binds()
    test_the_bind_mounter_finds_no_mount_at_a_plain_directory_and_refuses_what_it_cannot_do()
    test_every_status_is_written_as_tonic_writes_it()
    test_a_failed_call_is_told_naming_the_socket()
    test_the_error_of_a_call_is_a_fault_of_its_kind()
    test_a_socket_nobody_listens_on_is_told_as_no_mount_service()
    test_a_zero_wait_returns_without_a_stop()
    test_the_system_mounter_that_binds_refuses_what_it_cannot_do_and_finds_no_mount_at_a_plain_directory()
    test_a_capability_set_is_read_as_at_most_sixteen_hex_digits_of_either_case()
    print("test_mount_system: PASS")
