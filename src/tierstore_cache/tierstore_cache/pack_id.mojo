# =============================================================================
# pack_id.mojo: what names a cache entry of `packs-v2/`, and who holds one.
#
# A pack is one object of the upstream that the cache keeps cell by cell. Its
# id is its key and the root that pins its bytes (the Rust release's `PackId`
# and `PackRoot`, crates/tierstore-fetch-api/src/ids.rs):
#
#   - a digest root: the 32 bytes of `pack_root`, computed from the cell
#     digests of the pack's list, so two lists that name the same bytes give
#     the same root and a changed pack never reuses an entry;
#   - an ETag root: the 16 bytes of the object's generation, for an object of
#     the S3 front that has no cell digests.
#
# A holder is a reader that keeps an entry from being removed: a mount
# session or a Prepare (the Rust release's `HolderId`).
#
# Every error raised here starts with `EntryError:`.
# =============================================================================

comptime DIGEST_ROOT_BYTES = 32
comptime ETAG_ROOT_BYTES = 16
# The byte of the root's kind in the input of an entry's file hash
# (pack_layout.mojo): 0 for a digest, 1 for an ETag, as the Rust release has it.
comptime _DIGEST_KIND = UInt8(0)
comptime _ETAG_KIND = UInt8(1)


struct PackRoot(Copyable, Equatable, Movable):
    """What pins a pack's bytes: a digest (`PackRoot.digest`) or an ETag
    (`PackRoot.etag`)."""

    var _kind: UInt8
    var _bytes: List[UInt8]

    def __init__(out self, *, _kind: UInt8, var _bytes: List[UInt8]):
        """Private (`PackRoot.digest` and `PackRoot.etag` are the way in): it
        checks neither the kind nor the length."""
        self._kind = _kind
        self._bytes = _bytes^

    @staticmethod
    def digest(var bytes: List[UInt8]) raises -> PackRoot:
        """The root of a pack with cell digests: its 32-byte `pack_root`.
        Any other length is refused."""
        _check_length("a digest root", DIGEST_ROOT_BYTES, len(bytes))
        return PackRoot(_kind=_DIGEST_KIND, _bytes=bytes^)

    @staticmethod
    def etag(var bytes: List[UInt8]) raises -> PackRoot:
        """The root of an object with no cell digests: its 16-byte
        generation. Any other length is refused."""
        _check_length("an ETag root", ETAG_ROOT_BYTES, len(bytes))
        return PackRoot(_kind=_ETAG_KIND, _bytes=bytes^)

    def is_etag(self) -> Bool:
        """Whether the root is an ETag's generation (else a digest)."""
        return self._kind == _ETAG_KIND

    def bytes(self) -> List[UInt8]:
        """The root's bytes: 32 of a digest, 16 of a generation."""
        return self._bytes.copy()

    def __eq__(self, other: PackRoot) -> Bool:
        if self._kind != other._kind or len(self._bytes) != len(other._bytes):
            return False
        for i in range(len(self._bytes)):
            if self._bytes[i] != other._bytes[i]:
                return False
        return True

    def __ne__(self, other: PackRoot) -> Bool:
        return not self == other


def _check_length(what: String, need: Int, got: Int) raises:
    if got != need:
        raise Error(String("EntryError: ", what, " is ", need, " bytes, ", got, " given"))


@fieldwise_init
struct PackId(Copyable, Equatable, Movable):
    """A pack's identity: one cache entry per id."""

    # The object key, UTF-8.
    var key: String
    # The root that pins its bytes.
    var root: PackRoot

    def __eq__(self, other: PackId) -> Bool:
        return self.key == other.key and self.root == other.root

    def __ne__(self, other: PackId) -> Bool:
        return not self == other


@fieldwise_init
struct HolderId(Copyable, ImplicitlyCopyable, Movable):
    """A holder of entries: a mount session or a Prepare."""

    var value: UInt64
