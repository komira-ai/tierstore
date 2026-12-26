# =============================================================================
# tree_start.mojo: reading the directory back: what a start makes of `trees/`
# and `placements/` (the Rust release's crates/tierstore/src/server/
# local_cache/trees/start.rs).
#
# A tree is kept only if its records file reads and every record hashes to the
# digest it is named by, its root among them, its sources file reads, every
# tree it holds by digest is kept and, if it was ready, the cache still holds
# every range of its files. A tree that is an image is kept only if its image
# hashes to the digest it is named by and is a version 2 tree list whose every
# entry checks, and, if it was ready, the cache still holds every file's span.
# A placement is kept only if its file reads, it is named by the id of what it
# holds, its tree is kept, its lease has not ended and no location of it meets
# one kept before (in the order of the ids). A tree no kept placement reaches
# is dropped. The holder of the lock (`owned`) removes what it drops; a store
# that holds no lock only leaves it out of memory.
#
# Every drop is also put in `State.dropped` with the reason the Rust release
# logs: the caller says it. The reasons are the Rust release's words, with
# these that are the Mojo release's own (the system's text and the codecs'
# messages differ between the two):
#
#   - `records: <why>`, `sources: <why>` and `image: <why>` for a file that
#     cannot be read, and the `Corrupt` reason or the codec's message for one
#     that does not read;
#   - `the table of locations is full` for a placement whose locations do not
#     fit the table of fixed capacity.
#
# A `trees/` or `placements/` that is there but cannot be listed whole (one
# name in it that is not UTF-8 is enough for komira's `list_dir`) makes the
# start raise `TreeStoreError: ...` and drops nothing; the Rust release passes
# over such a name and reads the rest.
# =============================================================================

from std.collections import Dict, Set

from tstr_codec import ChildKind, FolderRecord, TreeDigest, TreeLimits
from tstree_codec import ImageKind, ListImage, NoSpans

from .tree_files import (
    IMAGE,
    READY,
    RECORDS,
    SOURCES,
    STAGING,
    At,
    Placed,
    Sources,
    decode_placement,
    parse_records,
    placement_file,
    placements_dir,
    tree_dir,
    trees_dir,
)
from .tree_location import Location, PlacementId, meets
from .tree_state import (
    Dropped,
    Placement,
    SpanCheck,
    State,
    TreeInfo,
    TreesConfig,
    digest_of_hex,
    names_in,
    path_exists,
    read_file,
    remove_path,
    sort_strings,
)


def discard(owned: Bool, path: String):
    """Removes a directory or a file the store has no use for, if the store
    may (it holds the lock of its cache directory). A removal that fails is
    left: the next start reads it again."""
    if not owned:
        return
    _ = remove_path(path)


# ---- one tree ---------------------------------------------------------------


@fieldwise_init
struct _HeldSpan(Copyable, Movable):
    """A range of an object a ready tree needs the cache to hold."""

    var key: String
    var offset: UInt64
    var size: UInt64


@fieldwise_init
struct _Read(Copyable, Movable):
    """A tree as its directory holds it, before it is checked against the
    others."""

    var root: TreeDigest
    var children: List[TreeDigest]
    var is_image: Bool
    var ready: Bool
    var spans: List[_HeldSpan]
    var gone: Bool


def _shape() -> TreeLimits:
    """The limits a tree is checked against when only its shape matters."""
    return TreeLimits(UInt64.MAX, Int.MAX, Int.MAX)


def _read_image(bytes: List[UInt8], root: TreeDigest, ready: Bool) raises -> _Read:
    """The tree `root` whose directory holds the image `bytes`: hashed and
    walked."""
    if TreeDigest.of(Span(bytes)) != root:
        raise Error("the image does not hash to its name")
    var spans = List[_HeldSpan]()
    try:
        var sink = NoSpans()
        var image = ListImage.open(Span(bytes), _shape(), sink)
        for i in range(image.len()):
            var found = image.entry(UInt32(i))
            if not found:
                continue
            var entry = found.take()
            if entry.kind == ImageKind.FILE and entry.source:
                spans.append(_HeldSpan(entry.source.value().key, entry.source.value().offset, entry.size))
    except e:
        raise Error(String("image: ", e.message))
    return _Read(root, List[TreeDigest](), True, ready, spans^, False)


def _dir_children(body: Span[UInt8, _]) raises -> List[String]:
    """The digests (hex) of the directories the record `body` holds."""
    var out = List[String]()
    try:
        var record = FolderRecord.decode(body)
        var children = record.children()
        for i in range(len(children)):
            if children[i].kind == ChildKind.DIR:
                out.append(children[i].digest.hex())
    except e:
        raise Error(String("a record: ", e.message))
    return out^


def _read_tree(dir: String, root: TreeDigest) raises -> _Read:
    """Reads the directory of the tree `root`, or raises why it is not a
    tree."""
    var ready = path_exists(String(dir, "/", READY))
    var image = String(dir, "/", IMAGE)
    if path_exists(image):
        var raw = List[UInt8]()
        try:
            raw = read_file(image)
        except e:
            raise Error(String("image: ", String(e)))
        return _read_image(raw, root, ready)

    var bytes = List[UInt8]()
    var index = List[Placed]()
    try:
        bytes = read_file(String(dir, "/", RECORDS))
    except e:
        raise Error(String("records: ", String(e)))
    try:
        index = parse_records(Span(bytes))
    except e:
        raise Error(String("records: ", String(e)))
    var whole = Span(bytes)
    var own = Set[String]()
    var holds = List[String]()
    var holds_seen = Set[String]()
    for i in range(len(index)):
        var start = Int(index[i].place.offset)
        var body = whole[start : start + Int(index[i].place.len)]
        if TreeDigest.of(body) != index[i].digest:
            raise Error("a record does not hash to its name")
        var dirs = _dir_children(body)
        for j in range(len(dirs)):
            if dirs[j] not in holds_seen:
                holds_seen.add(dirs[j])
                holds.append(dirs[j].copy())
        var name = index[i].digest.hex()
        if name in own:
            raise Error("a record is listed twice")
        own.add(name)
    if root.hex() not in own:
        raise Error("the root's record is not there")
    var held = List[String]()
    for i in range(len(holds)):
        if holds[i] not in own:
            held.append(holds[i].copy())
    sort_strings(held)
    var children = List[TreeDigest]()
    for i in range(len(held)):
        var digest = digest_of_hex(held[i])
        if digest:
            children.append(digest.value())

    var text = List[UInt8]()
    var sources = Sources()
    try:
        text = read_file(String(dir, "/", SOURCES))
    except e:
        raise Error(String("sources: ", String(e)))
    try:
        sources = Sources.parse(Span(text))
    except e:
        raise Error(String("sources: ", String(e)))
    var spans = List[_HeldSpan]()
    for i in range(len(sources.files)):
        var source = sources.files[i].source
        spans.append(_HeldSpan(sources.packs[Int(source.pack)].copy(), source.offset, source.size))
    return _Read(root, children^, False, ready, spans^, False)


struct _Reads(Movable):
    """The trees read, in the order of their names, by name."""

    var items: List[_Read]
    var index: Dict[String, Int]

    def __init__(out self):
        self.items = List[_Read]()
        self.index = Dict[String, Int]()

    def add(mut self, var read: _Read):
        self.index[read.root.hex()] = len(self.items)
        self.items.append(read^)

    def has(self, hex: String) -> Bool:
        var at = self.index.get(hex)
        if not at:
            return False
        return not self.items[at.value()].gone

    def remove(mut self, hex: String):
        var at = self.index.get(hex)
        if at:
            self.items[at.value()].gone = True


def _holds_all[S: SpanCheck](tree: _Read, spans: S) -> Bool:
    """Whether the cache holds every range of the files of `tree`."""
    for i in range(len(tree.spans)):
        if not spans.holds_span(tree.spans[i].key, tree.spans[i].offset, tree.spans[i].size):
            return False
    return True


def _below(reads: _Reads, root: TreeDigest) -> List[TreeDigest]:
    """`root` and every tree below it by digest, `root` first, each once."""
    var out = List[TreeDigest]()
    out.append(root)
    var seen = Set[String]()
    seen.add(root.hex())
    var next = 0
    while next < len(out):
        var at = reads.index.get(out[next].hex())
        if at:
            var children = reads.items[at.value()].children.copy()
            for i in range(len(children)):
                var hex = children[i].hex()
                if hex not in seen:
                    seen.add(hex)
                    out.append(children[i])
        next += 1
    return out^


# ---- the placements ---------------------------------------------------------


@fieldwise_init
struct _Kept(Copyable, Movable):
    """A placement file that was read and passed its checks."""

    var id: PlacementId
    var tree: TreeDigest
    var at: List[Location]
    var created_ms: UInt64
    var expires_ms: UInt64


def _location_of(at: At) raises -> Location:
    try:
        return at.location()
    except e:
        raise Error(String(e))


def _read_placement(state: State, now_ms: UInt64, id: PlacementId, path: String) raises -> Optional[_Kept]:
    """The placement file at `path` named `id`: none if it is of a version
    this release does not know, or raises why it is not kept."""
    var text = read_file(path)
    var decoded = decode_placement(Span(text))
    if not decoded:
        return None
    var file = decoded.take()
    var tree = digest_of_hex(file.tree)
    if not tree:
        raise Error("the tree is not a digest")
    if state.tree_at(tree.value().hex()) < 0:
        raise Error("its tree is gone")
    var at = List[Location]()
    for i in range(len(file.at)):
        at.append(_location_of(file.at[i]))
    if len(at) == 0 or PlacementId.of(tree.value(), at) != id:
        raise Error("it is not named by what it holds")
    if file.expires_ms <= now_ms:
        raise Error("its lease ended")
    return _Kept(id.copy(), tree.value(), at^, file.created_ms, file.expires_ms)


def _read_placements(mut state: State, root: String, now_ms: UInt64) raises:
    """Reads `placements/` into `state`, keeping what the module header
    says."""
    var kept = List[_Kept]()
    var names = names_in(placements_dir(root))
    for n in range(len(names)):
        var name = names[n].copy()
        var path = String(placements_dir(root), "/", name)
        var id = PlacementId.parse(name)
        if not id:
            discard(state.owned, path)
            continue
        var why = String()
        var failed = False
        try:
            var found = _read_placement(state, now_ms, id.value(), path)
            if found:
                kept.append(found.take())
        except e:
            failed = True
            why = String(e)
        if failed:
            state.dropped.append(Dropped(name^, why^, True))
            discard(state.owned, path)
    for k in range(len(kept)):
        var keys = List[String]()
        for i in range(len(kept[k].at)):
            keys.append(kept[k].at[i].key())
        var conflict = False
        for i in range(len(keys)):
            for j in range(i):
                if keys[j] == keys[i]:
                    conflict = True
            if not conflict and Bool(meets(state.table, keys[i])):
                conflict = True
        var id = kept[k].id.copy()
        if conflict:
            state.dropped.append(Dropped(id.as_str(), "a location is taken", True))
            discard(state.owned, placement_file(root, id))
            continue
        if len(state.table) + len(keys) > state.table.capacity():
            state.dropped.append(Dropped(id.as_str(), "the table of locations is full", True))
            discard(state.owned, placement_file(root, id))
            continue
        for i in range(len(keys)):
            _ = state.table.insert(keys[i].copy(), id.copy())
        state.placements.append(
            Placement(id^, kept[k].tree, kept[k].at.copy(), kept[k].created_ms, kept[k].expires_ms)
        )


def drop_unreached(mut state: State, root: String):
    """Takes the trees no placement reaches out of `state`, and their
    directories off the disk (if the store owns them)."""
    var reached = Set[String]()
    for i in range(len(state.placements)):
        var at = state.tree_at(state.placements[i].tree.hex())
        if at < 0:
            continue
        for j in range(len(state.trees[at].closure)):
            reached.add(state.trees[at].closure[j].hex())
    var kept = List[TreeInfo]()
    for i in range(len(state.trees)):
        if state.trees[i].root.hex() in reached:
            kept.append(state.trees[i].copy())
        else:
            discard(state.owned, tree_dir(root, state.trees[i].root))
    state.trees = kept^


# ---- the directory ----------------------------------------------------------


def read_directory[
    S: SpanCheck
](root: String, config: TreesConfig, owned: Bool, now_ms: UInt64, spans: S) raises -> State:
    """Reads the directory `root` and checks it (see the module header). The
    result is the state of a store: `owned` says whether the files it dropped
    were removed, and `State.dropped` says what was dropped and why."""
    var state = State(owned, config.max_locations)
    var reads = _Reads()
    var trees = trees_dir(root)
    var names = names_in(trees)
    for n in range(len(names)):
        var name = names[n].copy()
        var path = String(trees, "/", name)
        if name.startswith(String(STAGING)):
            discard(owned, path)
            continue
        var found = digest_of_hex(name)
        var why = String()
        var failed = False
        if found:
            try:
                reads.add(_read_tree(path, found.value()))
            except e:
                failed = True
                why = String(e)
        else:
            failed = True
            why = "not a digest"
        if failed:
            state.dropped.append(Dropped(name^, why^, False))
            discard(owned, path)

    # A ready tree whose bytes the cache lost is not ready: dropped.
    var lost = List[String]()
    for i in range(len(reads.items)):
        if reads.items[i].gone:
            continue
        if reads.items[i].ready and not _holds_all(reads.items[i], spans):
            lost.append(reads.items[i].root.hex())
    for i in range(len(lost)):
        state.dropped.append(Dropped(lost[i].copy(), "the cache lost some of its bytes", False))
        reads.remove(lost[i])
        discard(owned, String(trees, "/", lost[i]))

    # A tree whose child is gone is gone too, and so are the trees of that, in turn.
    while True:
        var orphans = List[String]()
        for i in range(len(reads.items)):
            if reads.items[i].gone:
                continue
            for j in range(len(reads.items[i].children)):
                if not reads.has(reads.items[i].children[j].hex()):
                    orphans.append(reads.items[i].root.hex())
                    break
        if len(orphans) == 0:
            break
        for i in range(len(orphans)):
            state.dropped.append(Dropped(orphans[i].copy(), "a tree it holds is gone", False))
            reads.remove(orphans[i])
            discard(owned, String(trees, "/", orphans[i]))

    for i in range(len(reads.items)):
        if reads.items[i].gone:
            continue
        state.trees.append(
            TreeInfo(
                reads.items[i].root,
                _below(reads, reads.items[i].root),
                reads.items[i].is_image,
                reads.items[i].ready,
            )
        )
    _read_placements(state, root, now_ms)
    drop_unreached(state, root)
    return state^
