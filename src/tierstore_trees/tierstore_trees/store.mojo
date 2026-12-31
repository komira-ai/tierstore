# =============================================================================
# store.mojo: what a put asks of the store (`TreeStore`), the body it sends
# (`Body`), and how it reads the store's refusals
# (crates/tierstore/src/server/verbs/tree_put.rs, `TreeStore`, `again`); and
# what the mount provider reads of it (`ObjectReader`): a tree list or its
# sidecar whole, within a bound.
#
# A store raises a refusal as komira's object stores do: one line that holds
# `StoreError[<KIND>]` and, when the store answered, ` status=<HTTP status>`.
# What a put makes of it:
#
#   - tried again (`tried_again`): an answer of 409 or of 500 and above, and a
#     request that got no answer, the three kinds komira names one by how far
#     it got (NOT_SENT, STALLED, TRANSPORT) with no status: the Rust release's
#     `again`, which tries again an answer of 409 or of 500 and above and
#     every transport error, and nothing else;
#   - written by another (`already_there`): an ALREADY_EXISTS refusal of a
#     create, S3's 412 to `If-None-Match: *`;
#   - said (`answer_text`): `store answered <status>` when the store answered,
#     else the text after the kind.
#
# A body's own fault, a file that changed or cannot be read, is kept in the
# body (`Body.fault`), so the put names the file and not the store's words for
# a body that ended early.
# =============================================================================

from std.collections import Optional
from std.builtin.swap import swap
from std.io import RawFileDescriptor

from crypto import Sha256
from objectstore.refined_store import ChunkSource
from objectstore.types import STORE_ERR_NOT_SENT, STORE_ERR_STALLED, STORE_ERR_TRANSPORT, StoreError
from tstr_codec import TreeDigest

from .folder_tree import PlannedFile, PlannedObject, _digest_of, join_path


@fieldwise_init
struct KeyPage(Movable):
    """A page of a listing: full keys in order, and the key to list after for
    the next page, none on the last page."""

    var keys: List[String]
    var next: Optional[String]


trait TreeStore(Deinitable, Movable):
    """The requests of a put: HEAD, a create-only PUT of a body of a named
    SHA-256, DELETE, and a listing in pages."""

    def length(mut self, key: String) raises -> Optional[UInt64]:
        """The size of the object at `key`, none when there is none."""
        ...

    def create(mut self, key: String, size: UInt64, mut body: Body, sha256: TreeDigest) raises:
        """Stores `body`, `size` bytes of SHA-256 `sha256`, at `key` if no
        object is there; raises ALREADY_EXISTS if one is. Nothing is stored
        when the body ends with an error."""
        ...

    def remove(mut self, key: String) raises:
        """Deletes the object at `key`; no object there is no error."""
        ...

    def page(mut self, prefix: String, after: Optional[String]) raises -> KeyPage:
        """Keys under `prefix`, in order, from after `after`."""
        ...


@fieldwise_init
struct Fetched(Movable):
    """What a bounded read of an object found: nothing (`found` false), an
    object over the bound (`over`, and no bytes), or its bytes."""

    var found: Bool
    var over: Bool
    var bytes: List[UInt8]

    @staticmethod
    def missing() -> Fetched:
        return Fetched(False, False, List[UInt8]())

    @staticmethod
    def too_large() -> Fetched:
        return Fetched(True, True, List[UInt8]())

    def take_bytes(mut self) -> List[UInt8]:
        """The bytes read, which the value then no longer holds."""
        var out = List[UInt8]()
        swap(out, self.bytes)
        return out^


trait ObjectReader(Deinitable, Movable):
    """The read of the mount provider (provider_prepare.mojo): an object
    whole, if it is at most `most` bytes."""

    def read(mut self, key: String, most: UInt64) raises -> Fetched:
        """The object at `key`: missing when there is none, too large when it
        is over `most` bytes (its bytes are not read), else its bytes. Raises
        the store's refusal of the request."""
        ...


def store_status(said: String) -> Int:
    """The HTTP status a refusal names (` status=<n>`), 0 when it names
    none."""
    var at = said.find(" status=").or_else(-1)
    if at < 0:
        return 0
    var status = 0
    var bytes = said.as_bytes()
    var i = at + 8
    while i < len(bytes) and bytes[i] >= 48 and bytes[i] <= 57:
        status = status * 10 + Int(bytes[i] - 48)
        i += 1
    return status


def _kind(said: String) -> String:
    """The kind inside the first `StoreError[...]`, empty for none."""
    var at = said.find("StoreError[").or_else(-1)
    if at < 0:
        return String()
    var end = said.find("]", at).or_else(-1)
    if end < 0:
        return String()
    return String(said[byte = at + 11 : end])


def tried_again(said: String) -> Bool:
    """Whether a put tries a request again after the refusal `said`: an
    answer of 409 or of 500 and above, or no answer at all (NOT_SENT,
    STALLED or TRANSPORT, with no status)."""
    var status = store_status(said)
    if status == 0:
        var kind = StoreError.kind_of(said)
        return kind == STORE_ERR_NOT_SENT or kind == STORE_ERR_STALLED or kind == STORE_ERR_TRANSPORT
    return status == 409 or status >= 500


def already_there(said: String) -> Bool:
    """Whether `said` refuses a create because the key holds an object."""
    return _kind(said) == "ALREADY_EXISTS"


def answer_text(said: String) -> String:
    """What a put says of the refusal `said`."""
    var status = store_status(said)
    if status != 0:
        return String("store answered ", status)
    var kind = _kind(said)
    if kind.byte_length() == 0:
        return said
    var rest = String(said[byte = said.find("]").or_else(-1) + 1 :])
    return String(rest.lstrip())


# ---- the body of a create ---------------------------------------------------


struct Body(ChunkSource, Movable):
    """The bytes of a create: held in memory (a list, a manifest, an empty
    object), or the files of an object read from the folder again, each
    checked against the SHA-256 it had when the tree was made, and the whole
    object against its own. A file that changed or cannot be read ends the
    body with an error, kept in `fault`."""

    var _held: List[UInt8]
    var _at: Int
    var _root: String
    var _files: List[PlannedFile]
    var _sha256: TreeDigest
    var _from_files: Bool
    var _next: Int
    var _left: UInt64
    var _open: Optional[FileHandle]
    var _file: Sha256
    var _whole: Sha256
    var fault: Optional[String]

    def __init__(out self, var held: List[UInt8]):
        """A body of the bytes `held`."""
        self._held = held^
        self._at = 0
        self._root = String()
        self._files = List[PlannedFile]()
        self._sha256 = TreeDigest()
        self._from_files = False
        self._next = 0
        self._left = 0
        self._open = None
        self._file = Sha256()
        self._whole = Sha256()
        self.fault = None

    def __init__(out self, root: String, planned: PlannedObject):
        """A body of the files of `planned`, under the folder `root`."""
        self._held = List[UInt8]()
        self._at = 0
        self._root = root.copy()
        self._files = planned.files.copy()
        self._sha256 = planned.sha256
        self._from_files = True
        self._next = 0
        self._left = 0
        self._open = None
        self._file = Sha256()
        self._whole = Sha256()
        self.fault = None

    def _fail(mut self, var message: String) raises -> Int:
        """Keeps `message` as the fault and ends the body with it."""
        self._open = None
        self.fault = message.copy()
        raise Error(message^)

    def _changed(mut self, disk: String) raises -> Int:
        return self._fail(String(disk, ": changed while it was being put; put the folder again"))

    def _disk(self, n: Int) -> String:
        """Where file `n` of the object is on disk."""
        return join_path(self._root, self._files[n].path)

    def read_chunk[o: Origin[mut=True]](mut self, dst: Span[UInt8, o]) raises -> Int:
        if self.fault:
            raise Error(self.fault.value())
        if not self._from_files:
            var n = min(len(dst), len(self._held) - self._at)
            for i in range(n):
                dst[i] = self._held[self._at + i]
            self._at += n
            return n
        while True:
            if not self._open:
                if self._next == len(self._files):
                    if not (_digest_of(self._whole) == self._sha256):
                        return self._changed(self._disk(len(self._files) - 1))
                    return 0
                var path = self._disk(self._next)
                try:
                    self._open = open(path, "r")
                except e:
                    return self._fail(String(path, ": cannot read: ", e))
                self._file = Sha256()
                self._left = self._files[self._next].size
            var disk = self._disk(self._next)
            var reader = RawFileDescriptor(self._open.value())
            # Once the file's bytes are read, one more byte is asked for: a
            # file that has more has grown since the walk.
            var want = Int(min(UInt64(len(dst)), self._left)) if self._left > 0 else 1
            var got: Int
            try:
                got = Int(reader.read_bytes(dst[0:want]))
            except e:
                return self._fail(String(disk, ": cannot read: ", e))
            if self._left == 0:
                if got > 0 or not (_digest_of(self._file) == self._files[self._next].sha256):
                    return self._changed(disk)
                self._open = None
                self._next += 1
                continue
            if got == 0:
                return self._changed(disk)
            self._file.update(dst[0:got])
            self._whole.update(dst[0:got])
            self._left -= UInt64(got)
            return got
