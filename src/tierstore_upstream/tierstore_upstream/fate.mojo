# =============================================================================
# fate.mojo: how far a request to an endpoint got, read from the error its
# store raised.
#
# The upstream decides by this what a failure means (the Rust release's
# `Failed { unsent, stalled }`, crates/objstore-s3/src/s3/failover.rs):
#
#   ANSWERED  the store answered, whatever it answered (an error of any
#             status: not found, a precondition, throttled, ...). The
#             endpoint is alive.
#   UNSENT    `NOT_SENT`: the request never reached a store (the name, the
#             connect, the TLS handshake or the credentials failed). Sending
#             it again, or elsewhere, cannot apply it twice.
#   STALLED   `STALLED`: it was sent and no byte of an answer came within the
#             request timeout. It may have been applied.
#   CUT       `TRANSPORT`, or an error that names no store kind (a body or a
#             sink that raised): the request went and its answer, if any, was
#             lost. It may have been applied.
#   REFUSED   `MALFORMED`, `INVALID_KEY`, `NOT_IMPLEMENTED`: refused by the
#             caller's side before anything was sent; it says nothing of the
#             endpoint.
# =============================================================================

from objectstore import (
    STORE_ERR_INVALID_KEY,
    STORE_ERR_MALFORMED,
    STORE_ERR_NOT_IMPLEMENTED,
    STORE_ERR_NOT_SENT,
    STORE_ERR_STALLED,
    STORE_ERR_TRANSPORT,
    StoreError,
)

comptime FATE_ANSWERED = UInt8(0)
"""The store answered the request."""
comptime FATE_UNSENT = UInt8(1)
"""The request never reached a store."""
comptime FATE_STALLED = UInt8(2)
"""The request was sent and no answer began in time."""
comptime FATE_CUT = UInt8(3)
"""The request went and got no whole answer."""
comptime FATE_REFUSED = UInt8(4)
"""The request was refused before it was sent."""


def fate_of(message: String) -> UInt8:
    """The fate of a request whose store raised `message` (module header)."""
    var kind = StoreError.kind_of(message)
    if kind == UInt8(0) or kind == STORE_ERR_TRANSPORT:
        return FATE_CUT
    if kind == STORE_ERR_NOT_SENT:
        return FATE_UNSENT
    if kind == STORE_ERR_STALLED:
        return FATE_STALLED
    if kind == STORE_ERR_MALFORMED or kind == STORE_ERR_INVALID_KEY or kind == STORE_ERR_NOT_IMPLEMENTED:
        return FATE_REFUSED
    return FATE_ANSWERED

