# =============================================================================
# provider_error.mojo: how a call of the mount provider fails (the Rust
# release's crates/tierstore/src/server/provider/mod.rs, `ProviderError`, and
# service.rs, `status_of`).
#
# The contract (mount.proto) gives a call three answers besides success:
# INVALID_ARGUMENT for a request wrong in itself, FAILED_PRECONDITION for what
# the request names that cannot be used, now or later, and UNAVAILABLE for
# "not now, ask again". A reason travels with each, cut to at most 256 bytes
# at a character boundary.
# =============================================================================

from connect import GRPC_STATUS_FAILED_PRECONDITION, GRPC_STATUS_INVALID_ARGUMENT, GRPC_STATUS_UNAVAILABLE

comptime MAX_REASON_BYTES = 256
"""The longest reason a refusal carries, in bytes, as the contract bounds
it."""

comptime NOT_PREPARED_HERE = "the source is not prepared here"
"""What a `Mount` of a source the provider holds nothing of, and finds no
placement of, is answered (UNAVAILABLE): after a `Release`, the proof that the
source's placement is gone."""

comptime ANOTHER_REF = "the source was prepared with another ref, "
"""What the refusal of a `Prepare` of a source prepared before with another
ref begins with; that ref follows."""

comptime NO_TREE_LIST = "no tree list at "
"""What the refusal of a tree the store has neither a manifest nor a list of
begins with; the ref follows."""

comptime READ_ONLY_TREES = "tierstore makes read-only trees: the mode must be READ_ONLY"
"""What a `Prepare` of any mode but read-only (or none) is refused with."""

comptime TREE_GONE = "the tree is gone: it is being prepared again"
"""What a `Mount` of a placed source whose placement ended without a release
is answered (UNAVAILABLE): its preparation begins again."""


struct ProviderError(Copyable, Movable, Writable):
    """Why a call of the provider did not succeed: the gRPC status of the
    contract (`code`, one of INVALID_ARGUMENT, FAILED_PRECONDITION and
    UNAVAILABLE) and the reason. It writes the reason."""

    var code: UInt8
    var reason: String

    def __init__(out self, code: UInt8, var reason: String):
        self.code = code
        self.reason = reason^

    @staticmethod
    def invalid(var reason: String) -> ProviderError:
        """The request is wrong in itself: INVALID_ARGUMENT."""
        return ProviderError(GRPC_STATUS_INVALID_ARGUMENT, reason^)

    @staticmethod
    def refused(var reason: String) -> ProviderError:
        """What the request names cannot be used: FAILED_PRECONDITION."""
        return ProviderError(GRPC_STATUS_FAILED_PRECONDITION, reason^)

    @staticmethod
    def unavailable(var reason: String) -> ProviderError:
        """Not now, and the agent asks again: UNAVAILABLE."""
        return ProviderError(GRPC_STATUS_UNAVAILABLE, reason^)

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.reason)


def bounded_reason(reason: String) -> String:
    """`reason` cut at the last character boundary at or below
    `MAX_REASON_BYTES` bytes."""
    var bytes = reason.as_bytes()
    if len(bytes) <= MAX_REASON_BYTES:
        return reason
    var end = MAX_REASON_BYTES
    # A byte 10xxxxxx continues a character: the cut goes before its start.
    while end > 0 and (bytes[end] & 0xC0) == 0x80:
        end -= 1
    return String(unsafe_from_utf8=bytes[0:end])
