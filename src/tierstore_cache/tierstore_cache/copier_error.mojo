# =============================================================================
# copier_error.mojo: `CopyError`, an answer of the upstream that a copy did not
# get its way with, as the copier tells it apart.
#
# The Rust release's copier works on `tierstore::Error`, the error of its
# `Backend`; it reads only which of the sixteen variants an answer is and the
# text it carries (a key, a message). This is that: a kind (`COPY_ERR_*`) and
# the text. The copier's owner turns what its object store raised into one of
# these, in the `CopyAnswer` it gives the copier, and the copier never sees the
# store's error type. `tierstore_upstream` has no such kinds: it reads a
# store's error as what became of a request (`fate_of`), which is a different
# question.
# =============================================================================

comptime COPY_ERR_NOT_FOUND = UInt8(0)
"""The key or its bucket is not there (a 404)."""
comptime COPY_ERR_ALREADY_EXISTS = UInt8(1)
"""A create-only put found the key held, or a plain put was refused on it."""
comptime COPY_ERR_CONFLICT = UInt8(2)
"""The store answered 409: the key is being deleted or was."""
comptime COPY_ERR_PRECONDITION_FAILED = UInt8(3)
"""A condition of the write (a tag) did not hold (a 412)."""
comptime COPY_ERR_FULL = UInt8(4)
"""The store has no room."""
comptime COPY_ERR_RESERVED = UInt8(5)
"""The key is reserved."""
comptime COPY_ERR_INVALID_KEY = UInt8(6)
"""The key is not valid."""
comptime COPY_ERR_INVALID_SEGMENT = UInt8(7)
"""A segment of the key is not valid."""
comptime COPY_ERR_BAD_DIGEST = UInt8(8)
"""A body is not the length and SHA-256 it was declared with."""
comptime COPY_ERR_TOO_LARGE = UInt8(9)
"""The object is too large."""
comptime COPY_ERR_INVALID_PART = UInt8(10)
"""A part of an upload is not valid."""
comptime COPY_ERR_UNSUPPORTED = UInt8(11)
"""The store does not do the call."""
comptime COPY_ERR_SLOW_DOWN = UInt8(12)
"""The store is busy (a 429, a 503 `SlowDown`)."""
comptime COPY_ERR_DENIED = UInt8(13)
"""The store refused the caller (a 403)."""
comptime COPY_ERR_UNAVAILABLE = UInt8(14)
"""The store did not answer, or failed in a way that can pass."""
comptime COPY_ERR_OTHER = UInt8(15)
"""An answer the store has no name for."""
comptime COPY_ERR_KINDS = 16
"""How many kinds there are."""


struct CopyError(Copyable, Equatable, Movable, Writable):
    """What an upstream answered: a kind (`COPY_ERR_*`) and its text. It
    writes the kind's name and the text, as the Rust release's `Debug`
    does: `Denied("AccessDenied")`."""

    var kind: UInt8
    var text: String

    def __init__(out self, kind: UInt8, text: String):
        self.kind = kind
        self.text = text

    def name(self) -> String:
        """The name of the kind, as the Rust variant is spelled."""
        var names: List[String] = [
            "NotFound",
            "AlreadyExists",
            "Conflict",
            "PreconditionFailed",
            "Full",
            "Reserved",
            "InvalidKey",
            "InvalidSegment",
            "BadDigest",
            "TooLarge",
            "InvalidPart",
            "Unsupported",
            "SlowDown",
            "Denied",
            "Unavailable",
            "Other",
        ]
        return names[Int(self.kind)]

    def can_pass(self) -> Bool:
        """Whether a copy that meets this answer is tried again (the
        upstream is unavailable or busy, a 409, a full store, a 404): the
        rest are answers that will not change."""
        return (
            self.kind == COPY_ERR_UNAVAILABLE
            or self.kind == COPY_ERR_SLOW_DOWN
            or self.kind == COPY_ERR_CONFLICT
            or self.kind == COPY_ERR_FULL
            or self.kind == COPY_ERR_NOT_FOUND
        )

    def __eq__(self, other: CopyError) -> Bool:
        return self.kind == other.kind and self.text == other.text

    def __ne__(self, other: CopyError) -> Bool:
        return not self == other

    def write_to[W: Writer](self, mut writer: W):
        """`Name("text")`."""
        writer.write(self.name(), "(\"", self.text, "\")")
