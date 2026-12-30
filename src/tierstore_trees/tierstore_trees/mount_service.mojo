# =============================================================================
# mount_service.mojo: the node's mount service as `tierstore mount` and
# `tierstore unmount` ask it (the Rust release's crates/tierstore/src/server/
# verbs/mount_service.rs): the calls `Prepare`, `Mount` and `Release` of
# `tierstore.mount.v1`, and what a person is told when one fails.
#
# `MountCalls` is the seam: the three calls on a socket, each one that does
# not succeed raising a `Fault`. A fault is one of three things. `CLOSED`:
# the socket could not be connected to (`denied` says the system refused the
# user, as against no socket there); the verb tells the two apart. `SILENT`:
# the call passed its bound, or its answer is not one of the protocol; its
# text is `<method>: <why>`. `ANSWERED`: the service answered a gRPC status
# other than OK, with its reason. `said` writes a fault in the Rust release's
# words, naming the socket; `code_name` writes a status as tonic's `Debug`
# does (`Unavailable`, `FailedPrecondition`).
#
# The system's implementation is mount_grpc.mojo (gRPC over the provider's
# Unix socket); the tests' are in mount_testing.mojo (the real provider
# front called in process, and scripted answers).
#
# Where it differs from the Rust release: a `Mount` answers its directory as
# text, not a path, and the bounds below are given to the transport (the
# client's request timeout and the call's stated deadline) instead of a
# timer around the call.
# =============================================================================

from .provider_wire import Source

comptime PREPARE_BOUND_MS: UInt64 = 10_000
"""The bound of a `Prepare`, as jobscheduler's agent gives it."""

comptime MOUNT_BOUND_MS: UInt64 = 30_000
"""The bound of a `Mount`."""

comptime RELEASE_BOUND_MS: UInt64 = 5_000
"""The bound of a `Release`."""

comptime FAULT_CLOSED: UInt8 = 0
"""The socket could not be connected to."""

comptime FAULT_SILENT: UInt8 = 1
"""The call passed its bound, or its answer is not one of the protocol."""

comptime FAULT_ANSWERED: UInt8 = 2
"""The service answered a status other than OK."""

comptime CODE_INVALID_ARGUMENT: Int = 3
comptime CODE_FAILED_PRECONDITION: Int = 9
comptime CODE_UNAVAILABLE: Int = 14


struct Fault(Copyable, Movable, Writable):
    """Why a call of the service did not succeed. It writes its text."""

    var kind: UInt8
    var denied: Bool
    """For `CLOSED`: the system refused the user (EACCES), no socket missing."""
    var code: Int
    """For `ANSWERED`: the gRPC status."""
    var why: String
    """`CLOSED`: the system's error; `SILENT`: `<method>: <why>`;
    `ANSWERED`: the service's reason."""

    def __init__(out self, kind: UInt8, denied: Bool, code: Int, var why: String):
        self.kind = kind
        self.denied = denied
        self.code = code
        self.why = why^

    @staticmethod
    def closed(var error: String, denied: Bool) -> Fault:
        """The socket could not be connected to, with the system's `error`."""
        return Fault(FAULT_CLOSED, denied, 0, error^)

    @staticmethod
    def silent(method: String, why: String) -> Fault:
        """The call of `method` has no answer of the protocol: `why`."""
        return Fault(FAULT_SILENT, False, 0, String(method, ": ", why))

    @staticmethod
    def answered(code: Int, var why: String) -> Fault:
        """The service answered the status `code` with the reason `why`."""
        return Fault(FAULT_ANSWERED, False, code, why^)

    def is_answered(self, code: Int) -> Bool:
        """Whether this is the service's answer with the status `code`."""
        return self.kind == FAULT_ANSWERED and self.code == code

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.why)


def code_name(code: Int) -> String:
    """A gRPC status as tonic's `Debug` writes it; a number that is no status
    is `Unknown`, as tonic reads it."""
    if code == 0:
        return String("Ok")
    if code == 1:
        return String("Cancelled")
    if code == 3:
        return String("InvalidArgument")
    if code == 4:
        return String("DeadlineExceeded")
    if code == 5:
        return String("NotFound")
    if code == 6:
        return String("AlreadyExists")
    if code == 7:
        return String("PermissionDenied")
    if code == 8:
        return String("ResourceExhausted")
    if code == 9:
        return String("FailedPrecondition")
    if code == 10:
        return String("Aborted")
    if code == 11:
        return String("OutOfRange")
    if code == 12:
        return String("Unimplemented")
    if code == 13:
        return String("Internal")
    if code == 14:
        return String("Unavailable")
    if code == 15:
        return String("DataLoss")
    if code == 16:
        return String("Unauthenticated")
    return String("Unknown")


trait MountCalls(Copyable, Deinitable, Movable):
    """The node's mount service on a socket: the three calls of the verbs."""

    def at(self, socket: String) -> Self:
        """The same service on the socket `socket` (the node file's)."""
        ...

    def socket(self) -> String:
        """The socket calls go to, as a person is told it."""
        ...

    def prepare(mut self, source: Source, reference: String) raises Fault:
        """`Prepare` of `source` with the ref `reference`, read-only."""
        ...

    def mount(mut self, source: Source) raises Fault -> String:
        """`Mount` of `source`: the directory of its tree under the node's
        mount."""
        ...

    def release(mut self, source: Source) raises Fault:
        """`Release` of `source`."""
        ...


def said[S: MountCalls](service: S, fault: Fault) -> String:
    """What a person is told of `fault`, a failed call of `service`."""
    var socket = service.socket()
    if fault.kind == FAULT_CLOSED:
        if fault.denied:
            return String(
                "cannot open ", socket, ": permission denied; ask to be added to the mount service's group"
            )
        return String("no mount service at ", socket, ": ", fault.why)
    if fault.kind == FAULT_SILENT:
        return String("the mount service at ", socket, ": ", fault.why)
    return String("the mount service at ", socket, " answered ", code_name(fault.code), ": ", fault.why)
