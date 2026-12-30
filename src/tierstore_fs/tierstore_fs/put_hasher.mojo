# =============================================================================
# put_hasher.mojo: the SHA-256 of a staged file, made while it is written (the
# Rust release's crates/tierstore/src/server/treefs/put/hasher.rs).
#
# A staged file's hash follows its writes while each starts where the last
# ended; any other write (one that skips ahead, goes back or rewrites) makes
# the digest unknown for good, and the commit then reads the file once to hash
# it (`StageFiles.hash`). An empty write changes nothing.
# =============================================================================

from std.collections import Optional

from crypto import Sha256
from tstr_codec import TreeDigest


struct InlineHash(Deinitable, Movable):
    """The hash of what was written to a staged file in order."""

    var _known: Bool
    var _hasher: Sha256
    var _hashed: UInt64

    def __init__(out self):
        """The hash of an empty file, known."""
        self._known = True
        self._hasher = Sha256()
        self._hashed = 0

    @staticmethod
    def unknown() -> InlineHash:
        """A hash that is not known (a file opened again after a restart)."""
        var hash = InlineHash()
        hash._known = False
        return hash^

    def is_known(self) -> Bool:
        """Whether every write so far was the next one."""
        return self._known

    def forget(mut self):
        """Makes the digest unknown for good (a write that failed)."""
        self._known = False

    def wrote(mut self, offset: UInt64, bytes: Span[UInt8, _]):
        """Takes the write of `bytes` at `offset` into the hash, if it is the
        next one; else the digest is unknown from now on."""
        if len(bytes) == 0:
            return
        if self._known and offset == self._hashed:
            self._hasher.update(bytes)
            self._hashed += UInt64(len(bytes))
        else:
            self._known = False

    def digest(mut self, size: UInt64) -> Optional[TreeDigest]:
        """The digest of a file of `size` bytes, if every one of them was
        hashed in order."""
        if not self._known or self._hashed != size:
            return None
        var out = List[UInt8](length=32, fill=0)
        self._hasher.finalize_into(Span(out))
        return TreeDigest.from_bytes(Span(out))
