# =============================================================================
# test_mount_grpc.mojo: the mount verb's gRPC client (mount_grpc.mojo: `ask`,
# `prepare_over`, `mount_over`, `release_over`) against the real mount
# provider's front on a loopback socket: a komira `HttpServer` on 127.0.0.1
# (a port the kernel picks), serving HTTP/2 with prior knowledge on the
# cleartext port, with `ProviderFront` as its gRPC dispatch, stepped on one
# thread while the client's calls run on another (mount_grpc_testing.mojo),
# the provider over a MemoryStore with VirtualTicks as in test_mount_verb.mojo.
# The calls go through komira's `KernelTcpConnector` and `GrpcClient`
# with `plaintext_h2c`, as `UnixCalls` goes through its Unix socket. Nothing is
# timed.
# =============================================================================

from std.collections import Optional
from std.testing import assert_equal, assert_true

from http_core.transport.kernel_tcp import KernelTcpConnector
from tierstore_trees.mount_grpc import fault_of, mount_over, prepare_over, release_over
from tierstore_trees.mount_grpc_testing import Leg, Stored
from tierstore_trees.mount_node import absolute, source_of
from tierstore_trees.mount_service import CODE_FAILED_PRECONDITION, CODE_UNAVAILABLE, FAULT_ANSWERED, Fault
from tierstore_trees.mount_testing import dir_of, unknown

comptime _HOST = "127.0.0.1"


struct _Calls(Leg):
    """Prepare, Mount and Release of the tree `key` as the source of `at`,
    each over a connector of its own; what they gave is kept."""

    var at: String
    var key: String
    var dir: String
    var faults: List[Fault]

    def __init__(out self, at: String, key: String):
        self.at = at
        self.key = key
        self.dir = String()
        self.faults = List[Fault]()

    def run(mut self, port: UInt16) raises:
        var source = source_of(self.at)
        try:
            prepare_over(KernelTcpConnector.new(), String(_HOST), port, source, self.key)
        except fault:
            self.faults.append(fault.copy())
            return
        try:
            self.dir = mount_over(KernelTcpConnector.new(), String(_HOST), port, source)
        except fault:
            self.faults.append(fault.copy())
            return
        try:
            release_over(KernelTcpConnector.new(), String(_HOST), port, source)
        except fault:
            self.faults.append(fault.copy())


def test_a_stored_tree_is_prepared_mounted_and_released_over_the_socket() raises:
    """A tree the store holds is prepared, mounted at the directory the
    provider placed (the one `dir_of` names for the source of the path) and
    released, each call succeeding over HTTP/2 on a loopback socket. Catches a
    client that does not speak h2 with prior knowledge to the provider's front,
    a message that does not reach it, or a directory that does not come back."""
    var stored = Stored("grpc_mounted")
    var at = absolute(String(stored.root, "/mnt"))
    var calls = _Calls(at, stored.key)
    stored.serve(calls)
    assert_equal(len(calls.faults), 0, String(calls.faults[0]) if len(calls.faults) > 0 else String())
    assert_equal(calls.dir, dir_of(at))


def test_a_prepare_of_an_unknown_tree_is_answered_failed_precondition_with_the_reason() raises:
    """`Prepare` of a tree the store has no list of is answered with the status
    FAILED_PRECONDITION (9) and the provider's reason, told as the service's
    answer. Catches a status lost on the way (the call silent or closed), the
    wrong code, or a reason that is komira's text instead of the provider's."""
    var stored = Stored("grpc_unknown")
    var at = absolute(String(stored.root, "/mnt"))
    var calls = _Calls(at, String("cas/l/", unknown()))
    stored.serve(calls)
    assert_equal(len(calls.faults), 1)
    var fault = calls.faults[0].copy()
    assert_equal(Int(fault.kind), Int(FAULT_ANSWERED))
    assert_true(fault.is_answered(CODE_FAILED_PRECONDITION))
    assert_equal(fault.why, String("no tree list at cas/l/", unknown()))
    assert_equal(calls.dir, String())


def test_a_fault_is_written_as_its_reason_and_a_status_with_no_reason_has_none() raises:
    """A fault written out is its reason alone, and a status the text of an
    error gives with nothing after its `]` has an empty reason. Catches: a
    fault written with its kind or code, or a reason cut from the wrong
    place."""
    var bare = fault_of("Prepare", "[grpc:14]", 1000)
    assert_true(bare.is_answered(CODE_UNAVAILABLE))
    assert_equal(bare.why, "")
    assert_equal(String(Fault.answered(CODE_UNAVAILABLE, "not prepared here")), "not prepared here")


def test_a_provider_is_served_once() raises:
    """A provider already served is not served again: the second serve raises
    `the provider was already served` and runs nothing. Catches: a front
    served twice from one provider."""
    var stored = Stored("grpc_twice")
    var at = absolute(String(stored.root, "/mnt"))
    var first = _Calls(at, stored.key)
    stored.serve(first)
    var second = _Calls(at, stored.key)
    var said = String()
    try:
        stored.serve(second)
    except e:
        said = String(e)
    assert_equal(said, "the provider was already served")
    assert_equal(second.dir, String())
    assert_equal(len(second.faults), 0)


def main() raises:
    test_a_stored_tree_is_prepared_mounted_and_released_over_the_socket()
    test_a_prepare_of_an_unknown_tree_is_answered_failed_precondition_with_the_reason()
    test_a_fault_is_written_as_its_reason_and_a_status_with_no_reason_has_none()
    test_a_provider_is_served_once()
    print("test_mount_grpc: PASS")
