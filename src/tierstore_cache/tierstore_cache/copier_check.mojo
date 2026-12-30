# =============================================================================
# copier_check.mojo: the two checks of crates/tierstore/src/put_sha256.rs that
# a copy uses, as values its owner feeds with the bytes.
#
# - `BodyCheck` is `checked`: the body of a put, checked as it passes against
#   the record's length and SHA-256. The check is made when the declared length
#   has passed, in place of the chunk that completes it, so that a store that
#   stops reading at the declared length still sees the error and not the last
#   byte; a body that ends short, or runs past the length, is an error too.
#   Its error is `BAD_DIGEST` naming the key. The owner stops reading at the
#   first error and answers `body_failed`.
# - `CompareCheck` is `read_and_compare`: the read of an object a create-only
#   put found under its key, hashed as it streams. The owner stops at the first
#   byte past the length.
# =============================================================================

from crypto import Sha256
from tstr_codec import TreeDigest

from .copier_error import COPY_ERR_BAD_DIGEST, CopyError


def _digest_of(mut hasher: Sha256) -> TreeDigest:
    """The SHA-256 a hasher has taken."""
    var out = List[UInt8](length=32, fill=0)
    hasher.finalize_into(Span(out))
    return TreeDigest.from_bytes(Span(out)).value()


def _sat_add(a: UInt64, b: UInt64) -> UInt64:
    """`a + b`, or the greatest `UInt64` where the sum would wrap."""
    if b > UInt64.MAX - a:
        return UInt64.MAX
    return a + b


struct BodyCheck(Movable):
    """The check of one body as it passes (module header)."""

    var _key: String
    var _len: UInt64
    var _want: TreeDigest
    var _seen: UInt64
    var _hasher: Sha256
    var _counting: Bool

    def __init__(out self, key: String, len: UInt64, sha256: TreeDigest):
        """A check of a body for `key` that is `len` bytes with the SHA-256
        `sha256`."""
        self._key = key
        self._len = len
        self._want = sha256
        self._seen = 0
        self._hasher = Sha256()
        self._counting = True

    def _bad(self) -> CopyError:
        return CopyError(COPY_ERR_BAD_DIGEST, self._key)

    def take(mut self, chunk: Span[UInt8, _]) -> Optional[CopyError]:
        """Takes a chunk: an error if the body has run past its length, or if
        it completes the length and the whole does not hash to the digest."""
        self._seen = _sat_add(self._seen, UInt64(len(chunk)))
        if self._seen > self._len:
            return Optional[CopyError](self._bad())
        if self._counting:
            self._hasher.update(chunk)
        if self._seen == self._len:
            return self.finish()
        return Optional[CopyError]()

    def finish(mut self) -> Optional[CopyError]:
        """The end of the body, or of its length: the hash is checked once."""
        if not self._counting:
            return Optional[CopyError]()
        self._counting = False
        var got = _digest_of(self._hasher)
        if self._seen == self._len and got == self._want:
            return Optional[CopyError]()
        return Optional[CopyError](self._bad())


struct CompareCheck(Movable):
    """The comparison of an object read from the upstream with a length and a
    SHA-256 (module header)."""

    var _len: UInt64
    var _want: TreeDigest
    var _seen: UInt64
    var _hasher: Sha256

    def __init__(out self, len: UInt64, sha256: TreeDigest):
        """A comparison with `len` bytes of SHA-256 `sha256`."""
        self._len = len
        self._want = sha256
        self._seen = 0
        self._hasher = Sha256()

    def take(mut self, chunk: Span[UInt8, _]) -> Bool:
        """Takes a chunk of the object: false once the object is longer than
        the length (it is not the record's bytes; stop reading)."""
        self._seen = _sat_add(self._seen, UInt64(len(chunk)))
        if self._seen > self._len:
            return False
        self._hasher.update(chunk)
        return True

    def same(mut self) -> Bool:
        """At the end of the object: whether it is the length and the
        SHA-256."""
        if self._seen != self._len:
            return False
        return _digest_of(self._hasher) == self._want
