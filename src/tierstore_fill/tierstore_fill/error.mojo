# =============================================================================
# error.mojo: why a call of the fill's client did not give its bytes.
#
# `FillClient.fetch` raises a `FillError`, whose `kind` tells a miss (the
# upstream has no such object: a 404 the S3 front answers `NoSuchKey`) from
# a failure of the fill (the S3 front's 5xx), a wait that ran out, a service
# that stopped, and bytes that were not the file's. `FillClient.span` raises
# the same words as a plain error, so a caller that does not tell them apart
# (the tree core) reads one line. Every message starts with `FillError: `.
# =============================================================================

comptime FILL_MISS = UInt8(0)
"""The upstream has no such object (a definitive miss)."""
comptime FILL_FAILED = UInt8(1)
"""The fill failed: the upstream, the entry or the engine said why."""
comptime FILL_TIMEOUT = UInt8(2)
"""The range was not there within `fetch_timeout_ms`."""
comptime FILL_STOPPED = UInt8(3)
"""The service is stopped or was stopped while the call waited."""
comptime FILL_MISMATCH = UInt8(4)
"""The bytes the fill got do not hash to the digest the caller named."""


struct FillError(Copyable, Movable, Writable):
    """A failed call: its `kind` (`FILL_*`) and the plain line that says it."""

    var kind: UInt8
    var message: String

    def __init__(out self, kind: UInt8, var message: String):
        self.kind = kind
        self.message = message^

    def is_miss(self) -> Bool:
        """Whether the upstream has no such object."""
        return self.kind == FILL_MISS

    def write_to[W: Writer](self, mut writer: W):
        """The message."""
        writer.write(self.message)
