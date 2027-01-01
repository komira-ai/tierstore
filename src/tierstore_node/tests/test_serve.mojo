# =============================================================================
# test_serve.mojo: the run of `tierstore --config <file>` (serve.mojo), from
# its arguments to its exit status: the refusals, a start that fails, and a
# node that tells the manager it is ready, serves, and on SIGTERM drains and
# exits 0.
# =============================================================================

from std.ffi import external_call
from std.os import makedirs
from std.testing import assert_equal

from libc.at_calls import at_cwd, fchmodat
from libc.unix_datagram import UnixAddress, unix_datagram_bind
from libc.unix_socket import recv_frame
from tierstore_cache import try_take
from tierstore_front.testing import fixture_build
from tierstore_trees import SystemWaits, Waits

from tierstore_node import SystemMounting, serve_node
from tierstore_node.testing import ColdStore, FakeMounting, node_file, node_host, scratch

comptime _SIGTERM = Int32(15)


struct _Stops(Waits):
    """Waits that never sleep: a stop at the `after`-th wait, counted in
    `waited`."""

    var after: Int
    var waited: Int

    def __init__(out self, after: Int):
        self.after = after
        self.waited = 0

    def stopped(mut self) -> Bool:
        return self.waited >= self.after

    def sleep_ms(mut self, ms: UInt64) -> Bool:
        self.waited += 1
        return self.stopped()


def test_arguments_a_start_does_not_take_are_refused_with_status_2() raises:
    """An argument a start does not know, and a start with no `--config`,
    exit 2 before any file is read. Catches: a start that serves a default
    node file, or a refusal that exits 1 like a failed start."""
    var host = node_host(node_file("serve-args", "http://127.0.0.1:1"))
    var unknown = List[String]()
    unknown.append(String("--bogus"))
    assert_equal(serve_node(unknown, host, fixture_build(), String(), FakeMounting(String("/none")), _Stops(1)), 2)
    var none = List[String]()
    assert_equal(serve_node(none, host, fixture_build(), String(), FakeMounting(String("/none")), _Stops(1)), 2)


def test_a_node_file_the_check_refuses_is_status_2() raises:
    """A node file `--check-config` refuses (a cold store kind not served)
    exits 2, as the check does. Catches: a refused file that starts, or exits
    with the status of a failed start."""
    var file = node_file("serve-refused", "http://127.0.0.1:1")
    var text = String()
    with open(file, "r") as f:
        text = f.read()
    with open(file, "w") as f:
        f.write(text.replace('kind = "s3"', 'kind = "memory"'))
    var args = List[String]()
    args.append(String("--config"))
    args.append(file)
    assert_equal(
        serve_node(args, node_host(file), fixture_build(), String(), FakeMounting(String("/none")), _Stops(1)), 2
    )


def test_a_start_that_fails_is_status_1() raises:
    """A start whose cache another process holds exits 1. Catches: a failed
    start that exits 0, or 2 like a refused file."""
    var cold = ColdStore()
    var dir = scratch("serve-held")
    var file = node_file("serve-held", cold.endpoint())
    makedirs(String(dir, "/cache"), exist_ok=True)
    var held = try_take(String(dir, "/cache/.lock"))
    var args = List[String]()
    args.append(String("--config"))
    args.append(file)
    assert_equal(serve_node(args, node_host(file), fixture_build(), String(), FakeMounting(dir), _Stops(1)), 1)
    _ = held^
    _ = cold^


def test_a_node_serves_until_its_stop_and_exits_0() raises:
    """A node tells the manager `READY=1`, serves through its waits, copying
    the gauges between them, and at the stop drains and exits 0. Catches: a
    node that is never ready to systemd, one that ends before its stop, or a
    drain that ends in a failure status."""
    var cold = ColdStore()
    var dir = scratch("serve-run")
    var file = node_file("serve-run", cold.endpoint(), server='drain_lb_wait = "10ms"\n')
    var socket = String(dir, "/notify.sock")
    var manager = unix_datagram_bind(UnixAddress.path(socket))
    var args = List[String]()
    args.append(String("--config"))
    args.append(file)
    var waits = _Stops(3)
    assert_equal(serve_node(args, node_host(file), fixture_build(), socket, FakeMounting(dir), waits^), 0)
    var buffer = List[UInt8](length=64, fill=0)
    var count = recv_frame(manager.raw(), Span(buffer)).byte_count
    assert_equal(String(from_utf8=Span(buffer)[0:count]), "READY=1")
    _ = manager^
    _ = cold^


def test_the_notes_of_the_start_and_a_manager_that_cannot_be_told_do_not_stop_the_node() raises:
    """A node file with a key file the front does not serve (a note of the
    start for standard error) and a service manager socket nothing listens
    on (a warning for standard error) still starts, serves through its waits
    and exits 0. Catches: a note or a failed `READY=1` that ends the run
    with a failure status, which the manager would count as a failed
    start."""
    var cold = ColdStore()
    var dir = scratch("serve-notes")
    var ro = String(dir, "/read-only.key")
    with open(ro, "w") as f:
        f.write("AKIDREADONLY\nfixture-secret-of-read-only\n")
    fchmodat(at_cwd(), ro, 0o600)
    var file = node_file(
        "serve-notes", cold.endpoint(), server=String('drain_lb_wait = "10ms"\nread_only_key_files = ["', ro, '"]\n')
    )
    var args = List[String]()
    args.append(String("--config"))
    args.append(file)
    assert_equal(
        serve_node(args, node_host(file), fixture_build(), String(dir, "/none.sock"), FakeMounting(dir), _Stops(2)), 0
    )
    _ = cold^


def test_sigterm_drains_the_node_and_it_exits_0() raises:
    """SIGTERM, raised with the system's waits installed, ends the node at
    its first wait: it drains and exits 0, and a node with no manager sends
    nothing. Catches: a node that does not take SIGTERM as its stop, or ends
    with another status (the service manager reads it as a failure)."""
    var cold = ColdStore()
    var dir = scratch("serve-term")
    var file = node_file("serve-term", cold.endpoint(), server='drain_lb_wait = "10ms"\n')
    var waits = SystemWaits()
    # raise(3) signals this thread; the latch keeps it until the wait reads it.
    _ = external_call["raise", Int32](_SIGTERM)
    var args = List[String]()
    args.append(String("--config"))
    args.append(file)
    assert_equal(serve_node(args, node_host(file), fixture_build(), String(), FakeMounting(dir), waits^), 0)
    _ = cold^


def test_the_systems_mounting_names_its_device_and_does_nothing_before_an_unmount() raises:
    """The system's mounting clones from `/dev/fuse` and has nothing to do
    before an unmount (the kernel's unmount ends the reads). Catches: a node
    whose other readers clone from another device."""
    var mounting = SystemMounting()
    assert_equal(mounting.device_path(), "/dev/fuse")
    mounting.unmounting()


def main() raises:
    test_arguments_a_start_does_not_take_are_refused_with_status_2()
    test_a_node_file_the_check_refuses_is_status_2()
    test_a_start_that_fails_is_status_1()
    test_a_node_serves_until_its_stop_and_exits_0()
    test_the_notes_of_the_start_and_a_manager_that_cannot_be_told_do_not_stop_the_node()
    test_sigterm_drains_the_node_and_it_exits_0()
    test_the_systems_mounting_names_its_device_and_does_nothing_before_an_unmount()
