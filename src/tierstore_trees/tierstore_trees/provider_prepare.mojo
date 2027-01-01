# =============================================================================
# provider_prepare.mojo: the preparation of a source of the mount provider:
# read its tree's list from the store and make the tree, placed at the
# source's path under the mount (the Rust release's
# crates/tierstore/src/server/provider/prepare.rs, `place` and `make`).
#
# What is read, in order:
#
#   1. the L2 sidecar of the tree, `<folder>l2/<id>`, the version 2 list the
#      tree's put wrote beside the list with the hashes of its cells: a
#      sidecar that names another tree, or whose list does not hash to the
#      tree's id, is refused; one of a version this release does not know is
#      refused as unsupported;
#   2. when there is no sidecar, the list itself, the ref (`<folder>l/<id>`):
#      a version 2 list is checked against the tree's id and placed as an
#      image, a version 1 list is parsed (which checks its SHA-256) and made
#      into the records of a tree.
#
# Each read takes the whole object, at most `max_list_bytes` bytes (an
# object over it is refused, its bytes not read). The tree is placed at the
# source's path with the longest lease of the node (`trees.ttl_max`), not
# ready: its files are read when first opened.
#
# What an outcome is: PLACED; REFUSED (the list cannot be used: sticky until
# a release); FAILED (a read of the store failed: tried again by the next
# Mount or Prepare); UNMADE (the tree store cannot make the tree now: tried
# again, too). The reasons are the Rust release's.
#
# Not ported (docs/design/mojo-tierstore.md, step T11): the memory of trees
# with no sidecar, the admission of a list read by its size, the roots of a
# timed tree, the read path of the cache (the tree core, step T12), and the
# timings of the steps.
# =============================================================================

from std.collections import Optional

from tierstore_cache import Location, SharedTrees as NodeTrees, TreeStoreError
from tierstore_cache.tree_store import ErrorKind
from tstr_codec import BuiltTree, NewEntry, TreeDigest, TreeLimits, build_tree
from tstree_codec import ListImage, NoSpans, is_tree_list_v2, open_sidecar, parse_tree_list

from .provider_error import NO_TREE_LIST
from .provider_names import SourceId
from .store import Fetched, ObjectReader

comptime STAGE_PREPARING: UInt8 = 0
"""The source's preparation is to run."""
comptime STAGE_PLACED: UInt8 = 1
"""The source's tree is placed at its path."""
comptime STAGE_REFUSED: UInt8 = 2
"""The source's list cannot be used; a Mount is answered FAILED_PRECONDITION
until a release."""
comptime STAGE_FAILED: UInt8 = 3
"""A read of the store failed; the next Mount or Prepare tries again."""
comptime STAGE_UNMADE: UInt8 = 4
"""The tree store could not make the tree; the next Mount or Prepare tries
again."""


@fieldwise_init
struct Outcome(Copyable, Movable):
    """How a preparation ended: a stage (never PREPARING) and its reason
    (empty for PLACED)."""

    var stage: UInt8
    var why: String

    @staticmethod
    def refused(var why: String) -> Outcome:
        return Outcome(STAGE_REFUSED, why^)

    @staticmethod
    def failed(var why: String) -> Outcome:
        return Outcome(STAGE_FAILED, why^)


def sidecar_key(folder: String, digest: TreeDigest) -> String:
    """The key of the L2 sidecar of the tree `digest` in the content-addressed
    folder `folder`: `<folder>l2/<id>`."""
    return String(folder, "l2/", digest.hex())


def prepare_source[
    R: ObjectReader
](
    mut reader: R,
    mut trees: NodeTrees,
    id: SourceId,
    key: String,
    digest: TreeDigest,
    folder: String,
    max_list_bytes: UInt64,
    now_ms: UInt64,
) -> Outcome:
    """Reads the tree `digest` of the source `id`, whose list is at `key`,
    and places it at the source's path. Answers how it ended."""
    var sidecar = sidecar_key(folder, digest)
    var what = String("the L2 sidecar ", sidecar)
    var read: Fetched
    try:
        read = reader.read(sidecar, max_list_bytes)
    except e:
        return Outcome.failed(String(what, " was not read: ", e))
    if read.over:
        return Outcome.refused(String(what, " is over ", max_list_bytes, " bytes"))
    var at = List[Location]()
    try:
        at.append(Location.fs(id.path()))
    except:
        # A source's path is always a location of the mount (provider_names).
        return Outcome.refused(String("the path ", id.path(), " is not a location of the mount"))
    var ttl = trees.config().ttl_max_ms
    if read.found:
        return _from_sidecar(trees, read.take_bytes(), digest, sidecar, at, ttl, now_ms)
    var listed: Fetched
    try:
        listed = reader.read(key, max_list_bytes)
    except e:
        return Outcome.failed(String("the tree list was not read: ", e))
    if not listed.found:
        return Outcome.refused(String(NO_TREE_LIST, key))
    if listed.over:
        return Outcome.refused(String("the tree list is over ", max_list_bytes, " bytes"))
    if is_tree_list_v2(Span(listed.bytes)):
        var actual = TreeDigest.of(Span(listed.bytes))
        if not (actual == digest):
            return Outcome.refused(
                String("tree list digest mismatch: expected ", digest.hex(), ", the bytes hash to ", actual.hex())
            )
        return _image(trees, listed.take_bytes(), digest, at, ttl, now_ms)
    return _from_v1(trees, listed.bytes, digest, at, ttl, now_ms)


def _from_sidecar(
    mut trees: NodeTrees,
    var bytes: List[UInt8],
    digest: TreeDigest,
    sidecar: String,
    at: List[Location],
    ttl: UInt64,
    now_ms: UInt64,
) -> Outcome:
    """The tree of the version 2 list an L2 sidecar holds."""
    var projection: List[UInt8]
    try:
        var list = open_sidecar(Optional(Span(bytes).as_imm()), digest)
        projection = list.projection()
    except e:
        if e.unsupported():
            # komira's text is the Rust one: `tree list not supported: <reason>`.
            return Outcome.refused(e.message.copy())
        return Outcome.refused(String("the L2 sidecar ", sidecar, " is refused: ", e.message))
    return _image(trees, projection^, digest, at, ttl, now_ms)


def _image(
    mut trees: NodeTrees, var bytes: List[UInt8], digest: TreeDigest, at: List[Location], ttl: UInt64, now_ms: UInt64
) -> Outcome:
    """Places the version 2 list `bytes`, whose SHA-256 is `digest`, as an
    image: a list the walk refuses is refused with the walk's reason."""
    try:
        var sink = NoSpans()
        _ = ListImage.open(Span(bytes), TreeLimits(), sink)
    except e:
        return Outcome.refused(e.message.copy())
    try:
        _ = trees.create_image(bytes^, digest, at, ttl, False, now_ms)
    except e:
        return _made_not(e)
    return Outcome(STAGE_PLACED, String())


def _from_v1(
    mut trees: NodeTrees, bytes: List[UInt8], digest: TreeDigest, at: List[Location], ttl: UInt64, now_ms: UInt64
) -> Outcome:
    """Makes the records of the tree of a version 1 list and places it."""
    var entries: List[NewEntry]
    try:
        var list = parse_tree_list(Span(bytes), digest)
        entries = list.into_entries()
    except e:
        return Outcome.refused(e.message.copy())
    var built: BuiltTree
    try:
        built = build_tree(None, entries, TreeLimits())
    except e:
        return Outcome.refused(String("the tree is refused: ", e))
    try:
        _ = trees.create(built, at, ttl, False, now_ms)
    except e:
        return _made_not(e)
    return Outcome(STAGE_PLACED, String())


def _made_not(error: TreeStoreError) -> Outcome:
    """What a create's refusal makes of the source: the store cannot make
    a tree now (off, without the lock, full, or failing on its disk): UNMADE,
    tried again; any other: the tree is refused."""
    var kind = error.kind
    if kind == ErrorKind.DISABLED or kind == ErrorKind.READ_ONLY or kind == ErrorKind.TOO_MANY or kind == ErrorKind.IO:
        return Outcome(STAGE_UNMADE, String("the tree was not made: ", error.message))
    return Outcome.refused(String("the tree is refused: ", error.message))
