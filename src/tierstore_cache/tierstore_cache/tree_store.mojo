# =============================================================================
# tree_store.mojo: the tree store of the cache directory: opening it, making a
# tree and its placement, and finding the placement a key falls under (the
# Rust release's crates/tierstore/src/server/local_cache/trees/
# {create,mod,read}.rs; docs/stored-formats.md, "Tree store files").
#
# A tree is its directory `trees/<T>` (records and sources, or an image, and a
# `ready` marker); a placement is the tree at a set of locations, its file
# `placements/<id>`. `open` reads both back (tree_start.mojo); `create` and
# `create_image` write a tree under `trees/.new-<n>` and rename it whole, then
# write the placement file beside its name and rename it, so a crash leaves a
# directory that the next start reads or drops.
#
# What this step ports, and what it leaves to later steps:
#
#   - Ported: the settings that make a tree (`TreesConfig`), the read of the
#     directory, `create` and `create_image` with every refusal and its text,
#     the refresh of a placement that is there, the purge of the placements
#     whose lease ended, the lookup of a key or a path, and, for the mount
#     provider (step T11), the release of a placement (`release`, the Rust
#     `release_now`), the renewal of its lease (`renew`) and the paths under
#     the mount that placements hold (`fs_paths`, the Rust `mount_paths`);
#     for the tree core of the mount (step T12), where a path under the mount
#     is (`mount_place`) and the tree of a placement, an image or flattened
#     (`mount_tree`, tree_mount.mojo).
#   - Later: pins, the budget of the records held in memory, the images staged
#     ahead of a create, attachments and read holds (so a release ends a
#     placement at once: nothing holds one yet), sweep, the account of the
#     placements in a resource manager, resolve, stat, list and fetch (the
#     reads of the S3 front), and the cache's lock (the caller says whether it
#     holds it: `owned`).
#
# The store holds no clock: `now_ms` is an argument of `open`, of each create
# and of each lookup. A placement is alive while its lease has not ended
# (`expires_ms > now_ms`); a create purges the ones that ended before it
# counts the placements held.
#
# A create raises `TreeStoreError`, whose `kind` says which refusal and whose
# text is the Rust release's. Nothing is made when one is raised, but for a
# file that could not be written (`IO`): a tree this create made goes again.
# =============================================================================

from std.collections import Set

from libc.at_calls import at_cwd, renameat
from tstr_codec import BuiltTree, ChildKind, TreeDigest, TreeLimits
from tstree_codec import ListImage, NoSpans

from .tree_files import (
    IMAGE,
    READY,
    RECORDS,
    SOURCES,
    STAGING,
    encode_placement,
    encode_records,
    placement_file,
    placements_dir,
    sources_of,
    tree_dir,
    trees_dir,
    write_new,
)
from .tree_location import Located, Location, LocationTable, PlacementId, meets, under
from .tree_mount import MountError, MountPlace, MountTree, flatten
from .tree_start import drop_unreached, read_directory
from .tree_state import (
    Dropped,
    Placement,
    SpanCheck,
    State,
    TreeInfo,
    TreesConfig,
    digest_of_hex,
    make_directory,
    remove_path,
    sort_strings,
    write_file,
)


@fieldwise_init
struct ErrorKind(Equatable, ImplicitlyCopyable, Movable, Writable):
    """Which refusal a create made: one of the values below. It writes its
    name (`DISABLED`, `READ_ONLY`, ...)."""

    var _value: Int

    comptime DISABLED = ErrorKind(0)
    """`trees.enabled` is false."""
    comptime READ_ONLY = ErrorKind(1)
    """The store does not hold the lock of its cache directory."""
    comptime NO_LOCATION = ErrorKind(2)
    """The request has no location."""
    comptime TAKEN = ErrorKind(3)
    """A location is the same as another of the request or of a placement."""
    comptime OVERLAPS = ErrorKind(4)
    """A location is inside, or around, another of the request or of a
    placement."""
    comptime UNKNOWN_CHILD = ErrorKind(5)
    """The tree holds a tree by digest that the node does not have, or has
    only as an image."""
    comptime TOO_LARGE = ErrorKind(6)
    """The files of the tree are more bytes than `max_bytes`."""
    comptime TOO_MANY = ErrorKind(7)
    """Every slot of `max_placements` is held, or the table of locations is
    full."""
    comptime IO = ErrorKind(8)
    """A file could not be written."""
    comptime BAD_IMAGE = ErrorKind(9)
    """The bytes of an image are not a version 2 tree list."""
    comptime UNKNOWN_PLACEMENT = ErrorKind(10)
    """A release or a renewal named a placement the store does not hold, or
    one whose lease ended."""

    def __eq__(self, other: ErrorKind) -> Bool:
        return self._value == other._value

    def __ne__(self, other: ErrorKind) -> Bool:
        return self._value != other._value

    def write_to[W: Writer](self, mut writer: W):
        if self._value == 0:
            writer.write("DISABLED")
        elif self._value == 1:
            writer.write("READ_ONLY")
        elif self._value == 2:
            writer.write("NO_LOCATION")
        elif self._value == 3:
            writer.write("TAKEN")
        elif self._value == 4:
            writer.write("OVERLAPS")
        elif self._value == 5:
            writer.write("UNKNOWN_CHILD")
        elif self._value == 6:
            writer.write("TOO_LARGE")
        elif self._value == 7:
            writer.write("TOO_MANY")
        elif self._value == 8:
            writer.write("IO")
        elif self._value == 9:
            writer.write("BAD_IMAGE")
        else:
            writer.write("UNKNOWN_PLACEMENT")


struct TreeStoreError(Copyable, Movable, Writable):
    """Why a tree was not created, or a placement not released or renewed:
    the `kind` of the refusal and its text, the Rust release's
    (`CreateError`'s or `LifeError`'s Display). It writes the text."""

    var kind: ErrorKind
    var message: String

    def __init__(out self, kind: ErrorKind, var message: String):
        self.kind = kind
        self.message = message^

    def write_to[W: Writer](self, mut writer: W):
        writer.write(self.message)


@fieldwise_init
struct Created(Copyable, Movable):
    """What a create made."""

    # The digest of the tree.
    var tree: TreeDigest
    # The placement: the tree at these locations.
    var placement: PlacementId
    # Whether the placement is new. False: the same tree at the same
    # locations was placed already, and the call refreshed its lease.
    var created: Bool
    # Whether the node had no copy of the tree before.
    var new_tree: Bool
    # When the lease ends, in milliseconds since the Unix epoch.
    var expires_ms: UInt64
    # The files of the entries of the request (not of the trees it holds by
    # digest), of any size.
    var files: UInt64
    # Their bytes.
    var bytes: UInt64
    # The packs they are fetched from.
    var packs: Int


@fieldwise_init
struct PlacementInfo(Copyable, Movable):
    """What the store knows of a placement that is alive."""

    var tree: TreeDigest
    var locations: List[Location]
    var created_ms: UInt64
    var expires_ms: UInt64
    # Whether the tree was said to have every range in the cache.
    var ready: Bool


@fieldwise_init
struct _NamedBytes(Copyable, Movable):
    """A file of a new tree's directory."""

    var name: String
    var bytes: List[UInt8]


@fieldwise_init
struct _Shape(Copyable, Movable):
    """What a create of an image reports of it."""

    var files: UInt64
    var file_bytes: UInt64
    var packs: Int


def _saturating_add(a: UInt64, b: UInt64) -> UInt64:
    if a > UInt64.MAX - b:
        return UInt64.MAX
    return a + b


def _io(why: String) -> TreeStoreError:
    return TreeStoreError(ErrorKind.IO, String("writing the tree: ", why))


def _children_of(built: BuiltTree) -> List[TreeDigest]:
    """The trees `built` holds by digest: the directories of its records that
    none of its records is, ascending bytewise."""
    var own = Set[String]()
    for i in range(len(built.records)):
        own.add(built.records[i].digest.hex())
    var seen = Set[String]()
    var held = List[String]()
    for i in range(len(built.records)):
        var children = built.records[i].record.children()
        for j in range(len(children)):
            if children[j].kind != ChildKind.DIR:
                continue
            var hex = children[j].digest.hex()
            if hex not in own and hex not in seen:
                seen.add(hex)
                held.append(hex^)
    sort_strings(held)
    var out = List[TreeDigest]()
    for i in range(len(held)):
        var digest = digest_of_hex(held[i])
        if digest:
            out.append(digest.value())
    return out^


def _closure(state: State, root: TreeDigest, children: List[TreeDigest]) -> List[TreeDigest]:
    """`root` and every tree below it by digest, `root` first, each once."""
    var out = List[TreeDigest]()
    out.append(root)
    var seen = Set[String]()
    seen.add(root.hex())
    for i in range(len(children)):
        var at = state.tree_at(children[i].hex())
        if at < 0:
            continue
        for j in range(len(state.trees[at].closure)):
            var below = state.trees[at].closure[j]
            if below.hex() not in seen:
                seen.add(below.hex())
                out.append(below)
    return out^


def _clash(mut table: LocationTable, at: List[Location]) raises -> Optional[TreeStoreError]:
    """The refusal of the first of the locations whose key meets another of
    the request, or a placement's in `table`."""
    var own = LocationTable(len(at))
    var id = PlacementId(text=String())
    for i in range(len(at)):
        var key = at[i].key()
        var met = meets(own, key)
        if not met:
            met = meets(table, key)
        if met:
            if met.value().is_equal():
                return TreeStoreError(ErrorKind.TAKEN, String("location taken: ", at[i]))
            return TreeStoreError(ErrorKind.OVERLAPS, String("location overlaps: ", at[i]))
        _ = own.insert(key^, id.copy())
    return None


def _image_shape(bytes: List[UInt8]) raises TreeStoreError -> _Shape:
    """The files, bytes and packs of the version 2 tree list `bytes`, which
    is opened and walked under the default limits."""
    try:
        var sink = NoSpans()
        var image = ListImage.open(Span(bytes), TreeLimits(), sink)
        return _Shape(image.files(), image.file_bytes(), len(image.keys()))
    except e:
        raise TreeStoreError(ErrorKind.BAD_IMAGE, String("the image is not a version 2 tree list: ", e.message))


struct TreeStore(Movable):
    """The trees and placements of one cache directory."""

    var _root: String
    var _config: TreesConfig
    var _state: State
    # The number of the next staging directory.
    var _staged: UInt64

    def __init__(out self, var root: String, var config: TreesConfig, var state: State):
        self._root = root^
        self._config = config^
        self._state = state^
        self._staged = 0

    @staticmethod
    def open[
        S: SpanCheck
    ](root: String, config: TreesConfig, owned: Bool, now_ms: UInt64, spans: S) raises -> TreeStore:
        """Opens the store over the cache directory `root`, as a start reads
        it (tree_start.mojo). `owned` says the cache holds the lock of its
        directory: the store then makes `trees/` and `placements/`, and
        removes what it drops; otherwise it reads only, removes nothing, and
        every create raises `READ_ONLY`. A store whose `enabled` is false
        reads nothing and makes nothing. `spans` is asked of each tree that
        was marked ready whether the cache still holds its files' ranges.
        Raises `TreeStoreError: ...` for a directory that cannot be made."""
        if not config.enabled:
            return TreeStore(root, config.copy(), State(False, config.max_locations))
        if owned:
            try:
                make_directory(trees_dir(root))
                make_directory(placements_dir(root))
            except e:
                raise Error(String("TreeStoreError: ", String(e)))
        var state = read_directory(root, config, owned, now_ms, spans)
        return TreeStore(root, config.copy(), state^)

    def config(self) -> TreesConfig:
        """The settings the store was opened with."""
        return self._config.copy()

    def dropped(self) -> List[Dropped]:
        """What the read of the directory dropped, with the reason of each:
        the warnings the Rust release logs."""
        return self._state.dropped.copy()

    def placement_count(self) -> Int:
        """The placements the store holds."""
        return len(self._state.placements)

    def tree_count(self) -> Int:
        """The trees the store holds."""
        return len(self._state.trees)

    def trees(self) -> List[TreeDigest]:
        """The trees the store holds, ascending bytewise."""
        var names = List[String]()
        for i in range(len(self._state.trees)):
            names.append(self._state.trees[i].root.hex())
        sort_strings(names)
        var out = List[TreeDigest]()
        for i in range(len(names)):
            var digest = digest_of_hex(names[i])
            if digest:
                out.append(digest.value())
        return out^

    def is_ready(self, tree: TreeDigest) -> Bool:
        """Whether the store holds `tree` and every range of it was said to be
        in the cache."""
        var at = self._state.tree_at(tree.hex())
        return at >= 0 and self._state.trees[at].ready

    def placement(self, id: PlacementId, now_ms: UInt64) -> Optional[PlacementInfo]:
        """What the store knows of the placement `id`, if its lease has not
        ended at `now_ms`."""
        var at = self._state.placement_at(id)
        if at < 0 or self._state.placements[at].expires_ms <= now_ms:
            return None
        var tree = self._state.placements[at].tree
        return PlacementInfo(
            tree,
            self._state.placements[at].locations.copy(),
            self._state.placements[at].created_ms,
            self._state.placements[at].expires_ms,
            self.is_ready(tree),
        )

    # ---- finding a placement ------------------------------------------------

    def locate_s3(self, bucket: String, key: String, now_ms: UInt64) -> Optional[Located]:
        """The placement the key `key` of the bucket `bucket` falls under, if
        its lease has not ended at `now_ms`, and the path of the key below its
        root (empty for the prefix itself)."""
        return self._locate(String("s3", chr(0), bucket, chr(0)), key, now_ms)

    def locate_fs(self, path: String, now_ms: UInt64) -> Optional[Located]:
        """The placement the path `path` under the mount falls under, if its
        lease has not ended at `now_ms`, and the path below its root. `path`
        has no `/` at either end."""
        var found = self._locate(String("fs", chr(0), chr(0)), String(path, "/"), now_ms)
        if not found:
            return None
        var located = found.take()
        if located.path.endswith("/"):
            var trimmed = String(located.path[byte = 0 : located.path.byte_length() - 1])
            located.path = trimmed^
        return located^

    def _locate(self, scope: String, key: String, now_ms: UInt64) -> Optional[Located]:
        var found = under(self._state.table, scope, key)
        if not found:
            return None
        var hit = found.take()
        var at = self._state.placement_at(hit.placement)
        if at < 0 or self._state.placements[at].expires_ms <= now_ms:
            return None
        return Located(hit.placement.copy(), self._state.placements[at].tree, hit.rest.copy())

    # ---- making a tree ------------------------------------------------------

    def create(
        mut self,
        built: BuiltTree,
        at: List[Location],
        ttl_ms: Optional[UInt64],
        ready: Bool,
        now_ms: UInt64,
    ) raises TreeStoreError -> Created:
        """Makes the tree `built` (as `build_tree` made it) and places it at
        the locations `at`, or refreshes the placement that is there: the same
        tree at the same locations is one placement, and a create of it again
        only moves its lease. `ttl_ms` is how long the placement lasts after
        this create (none is `config.ttl_ms`; a longer one is taken as
        `ttl_max_ms`); `ready` says every range of the tree's files is in the
        cache already. A call blocks on the files it writes. The refusals, in
        the order they are made: `DISABLED`, `NO_LOCATION`, `TOO_LARGE`,
        `READ_ONLY`, then (after the placements whose lease ended are purged)
        `UNKNOWN_CHILD`, `TAKEN` and `OVERLAPS`, `TOO_MANY`, and `IO`."""
        self._precheck(at)
        var sources = sources_of(self._config.objects_prefix, built.files)
        var total = UInt64(0)
        for i in range(len(built.files)):
            total = _saturating_add(total, built.files[i].size)
        var encoded = encode_records(built.records)
        var contents = List[_NamedBytes]()
        contents.append(_NamedBytes(String(RECORDS), encoded.bytes.copy()))
        contents.append(_NamedBytes(String(SOURCES), sources.encode()))
        return self._place(
            built.root,
            UInt64(len(built.files)),
            total,
            len(sources.packs),
            _children_of(built),
            False,
            contents^,
            at,
            ttl_ms,
            ready,
            now_ms,
        )

    def create_image(
        mut self,
        var bytes: List[UInt8],
        digest: TreeDigest,
        at: List[Location],
        ttl_ms: Optional[UInt64],
        ready: Bool,
        now_ms: UInt64,
    ) raises TreeStoreError -> Created:
        """Makes the tree of the version 2 tree list `bytes` and places it at
        the locations `at`, as `create` does: the tree is named by `digest`,
        which the caller has checked is the SHA-256 of `bytes` (the store does
        not hash them again), and is the list itself, written to the tree's
        directory as it is (`image`); it has no directory records and holds no
        tree by digest. The list is opened and walked, within the default
        `TreeLimits` (a start keeps an image under any limits): bytes that are
        not one are refused `BAD_IMAGE`, after `DISABLED` and `NO_LOCATION`
        and before the others, since `TOO_LARGE` counts the files the walk
        finds. The other refusals are `create`'s, in its order."""
        self._precheck(at)
        var shape = _image_shape(bytes)
        var contents = List[_NamedBytes]()
        contents.append(_NamedBytes(String(IMAGE), bytes^))
        return self._place(
            digest,
            shape.files,
            shape.file_bytes,
            shape.packs,
            List[TreeDigest](),
            True,
            contents^,
            at,
            ttl_ms,
            ready,
            now_ms,
        )

    def _precheck(self, at: List[Location]) raises TreeStoreError:
        if not self._config.enabled:
            raise TreeStoreError(ErrorKind.DISABLED, "trees are off on this node")
        if len(at) == 0:
            raise TreeStoreError(ErrorKind.NO_LOCATION, "a tree needs at least one location")

    def _place(
        mut self,
        root: TreeDigest,
        files: UInt64,
        bytes: UInt64,
        packs: Int,
        children: List[TreeDigest],
        is_image: Bool,
        var contents: List[_NamedBytes],
        at: List[Location],
        ttl_ms: Optional[UInt64],
        ready: Bool,
        now_ms: UInt64,
    ) raises TreeStoreError -> Created:
        """Makes the tree `root`, if the node does not have it, and places it
        at `at`."""
        if bytes > self._config.max_bytes:
            raise TreeStoreError(
                ErrorKind.TOO_LARGE,
                String("tree too large: ", bytes, " bytes of files, at most ", self._config.max_bytes),
            )
        if not self._state.owned:
            raise TreeStoreError(ErrorKind.READ_ONLY, "this node does not hold the lock of its cache directory")
        self._purge(now_ms)
        for i in range(len(children)):
            var held = self._state.tree_at(children[i].hex())
            # A tree is held by its records: an image has none to hold.
            if held < 0 or self._state.trees[held].is_image:
                raise TreeStoreError(ErrorKind.UNKNOWN_CHILD, String("unknown child tree ", children[i]))
        var ttl = self._config.ttl_ms
        if ttl_ms:
            ttl = ttl_ms.value()
        if ttl > self._config.ttl_max_ms:
            ttl = self._config.ttl_max_ms
        var expires_ms = _saturating_add(now_ms, ttl)
        var id = PlacementId.of(root, at)
        var made = Created(root, id.copy(), True, False, expires_ms, files, bytes, packs)

        var existing = self._state.placement_at(id)
        if existing >= 0:
            # The same tree at the same places: a refresh.
            self._state.placements[existing].expires_ms = expires_ms
            self._write_placement(
                id,
                root,
                self._state.placements[existing].locations,
                self._state.placements[existing].created_ms,
                expires_ms,
            )
            self._set_ready(root, ready)
            made.created = False
            return made^

        var clash = Optional[TreeStoreError]()
        try:
            clash = _clash(self._state.table, at)
        except e:
            raise _io(String(e))
        if clash:
            raise clash.take()
        if len(self._state.placements) >= self._config.max_placements:
            var held = len(self._state.placements)
            raise TreeStoreError(
                ErrorKind.TOO_MANY,
                String(
                    "too many placements: placements: budget ",
                    self._config.max_placements,
                    ", held ",
                    held,
                    " (",
                    held,
                    " in use), needed 1: every item that holds it is in use",
                ),
            )
        if len(self._state.table) + len(at) > self._state.table.capacity():
            raise TreeStoreError(
                ErrorKind.TOO_MANY,
                String(
                    "too many locations: the table holds at most ",
                    self._state.table.capacity(),
                    " locations",
                ),
            )

        var new_tree = self._state.tree_at(root.hex()) < 0
        if new_tree:
            self._write_new_tree(root, contents, ready)
            var closure = _closure(self._state, root, children)
            self._state.trees.append(TreeInfo(root, closure^, is_image, ready))
        else:
            self._set_ready(root, ready)
        try:
            self._write_placement(id, root, at, now_ms, expires_ms)
        except e:
            # The tree this made, if any, has no placement: it goes.
            drop_unreached(self._state, self._root)
            raise e^
        for i in range(len(at)):
            try:
                _ = self._state.table.insert(at[i].key(), id.copy())
            except e:
                drop_unreached(self._state, self._root)
                raise _io(String(e))
        self._state.placements.append(Placement(id^, root, at.copy(), now_ms, expires_ms))
        made.new_tree = new_tree
        return made^

    def _write_placement(
        self,
        id: PlacementId,
        tree: TreeDigest,
        at: List[Location],
        created_ms: UInt64,
        expires_ms: UInt64,
    ) raises TreeStoreError:
        """Writes the file of a placement."""
        var text = encode_placement(tree, at, created_ms, expires_ms)
        try:
            write_new(placement_file(self._root, id), text.as_bytes())
        except e:
            raise _io(String(e))

    def _write_new_tree(mut self, root: TreeDigest, contents: List[_NamedBytes], ready: Bool) raises TreeStoreError:
        """Writes the directory of a new tree, its files and its `ready`
        marker if `ready`, under a staging name, and renames it to its own; the
        staging directory is removed if any step fails."""
        var number = self._staged
        self._staged += 1
        var staging = String(trees_dir(self._root), "/", STAGING, number)
        var empty = List[UInt8]()
        try:
            make_directory(staging)
            for i in range(len(contents)):
                write_file(String(staging, "/", contents[i].name), Span(contents[i].bytes))
            if ready:
                write_file(String(staging, "/", READY), Span(empty))
        except e:
            _ = remove_path(staging)
            raise _io(String(e))
        try:
            renameat(at_cwd(), staging, at_cwd(), tree_dir(self._root, root))
        except e:
            _ = remove_path(staging)
            raise _io(String(e))

    def _set_ready(mut self, root: TreeDigest, ready: Bool):
        """Says every range of the tree was in the cache, if the caller says
        so: the marker is written. A file that cannot be written leaves the
        marker out (the flag is a hint for the next start, which reads a tree
        with no marker as one it holds no ranges of)."""
        if not ready:
            return
        var at = self._state.tree_at(root.hex())
        if at < 0 or self._state.trees[at].ready:
            return
        self._state.trees[at].ready = True
        var empty = List[UInt8]()
        try:
            write_file(String(tree_dir(self._root, root), "/", READY), Span(empty))
        except:
            pass

    # ---- ending and keeping a placement ---------------------------------------

    def release(mut self, id: PlacementId, now_ms: UInt64) raises TreeStoreError:
        """Releases the placement `id` at once (the Rust `release_now`): its
        locations leave the table, its file is removed, and the trees no
        placement reaches then go; another placement of the same tree keeps
        the tree. Refused `READ_ONLY` by a store that does not hold the lock
        of its directory, and `UNKNOWN_PLACEMENT` for a placement the store
        does not hold or whose lease ended at `now_ms` (the purge of a later
        create takes that one away)."""
        if not self._state.owned:
            raise TreeStoreError(ErrorKind.READ_ONLY, "this node does not hold the lock of its cache directory")
        var at = self._alive(id, now_ms)
        if at < 0:
            raise TreeStoreError(ErrorKind.UNKNOWN_PLACEMENT, "no such placement")
        self._forget(at)
        drop_unreached(self._state, self._root)

    def renew(mut self, id: PlacementId, ttl_ms: UInt64, now_ms: UInt64) raises TreeStoreError -> UInt64:
        """Renews the lease of the placement `id`: it ends `ttl_ms` after
        `now_ms` (at most `ttl_max_ms`), or later if it ended later already.
        The placement's file says so, so that a start keeps it; a file that
        cannot be written leaves the renewal in memory, as the Rust release
        does (which logs it). Answers when the lease ends. Refused as
        `release` is."""
        if not self._state.owned:
            raise TreeStoreError(ErrorKind.READ_ONLY, "this node does not hold the lock of its cache directory")
        var at = self._alive(id, now_ms)
        if at < 0:
            raise TreeStoreError(ErrorKind.UNKNOWN_PLACEMENT, "no such placement")
        var ttl = ttl_ms if ttl_ms < self._config.ttl_max_ms else self._config.ttl_max_ms
        var end = _saturating_add(now_ms, ttl)
        if end > self._state.placements[at].expires_ms:
            self._state.placements[at].expires_ms = end
        var expires_ms = self._state.placements[at].expires_ms
        try:
            self._write_placement(
                id,
                self._state.placements[at].tree,
                self._state.placements[at].locations,
                self._state.placements[at].created_ms,
                expires_ms,
            )
        except:
            pass
        return expires_ms

    def fs_paths(self, now_ms: UInt64) -> List[String]:
        """The paths under the mount that the placements alive at `now_ms`
        are at, in the order of the table's keys, each path with a `/` after
        it ascending bytewise (the Rust `mount_paths`: `a-b` before `a`)."""
        var keyed = List[String]()
        for i in range(len(self._state.placements)):
            if self._state.placements[i].expires_ms <= now_ms:
                continue
            for j in range(len(self._state.placements[i].locations)):
                if not self._state.placements[i].locations[j].is_s3():
                    keyed.append(String(self._state.placements[i].locations[j].path(), "/"))
        sort_strings(keyed)
        var out = List[String](capacity=len(keyed))
        for i in range(len(keyed)):
            out.append(String(keyed[i][byte = 0 : keyed[i].byte_length() - 1]))
        return out^

    # ---- what the mount asks (tree_mount.mojo) --------------------------------

    def root(self) -> String:
        """The cache directory the store is in: an image tree's file is
        `image_path(root, tree)`."""
        return self._root.copy()

    def mount_place(self, path: String, now_ms: UInt64) -> MountPlace:
        """Where the path `path` under the mount (names joined by `/`, none at
        either end) is at `now_ms` (the Rust `mount_place`): the fs location
        of an alive placement; a directory above the fs location of one (a
        bucket location makes none, and a path that only begins with the
        letters of a location is not above it); else nothing, a path inside a
        location included."""
        var found = self.locate_fs(path, now_ms)
        if found:
            if found.value().path.byte_length() == 0:
                return MountPlace.placement(found.value().placement.copy())
            return MountPlace.nothing()
        var below = String(path, "/")
        for i in range(len(self._state.placements)):
            if self._state.placements[i].expires_ms <= now_ms:
                continue
            for j in range(len(self._state.placements[i].locations)):
                var location = self._state.placements[i].locations[j].copy()
                if not location.is_s3() and String(location.path(), "/").startswith(below):
                    return MountPlace.dir()
        return MountPlace.nothing()

    def mount_tree(self, id: PlacementId, now_ms: UInt64) raises MountError -> MountTree:
        """The tree of the placement `id` for the mount, at the paths of its fs
        locations in the order of the placement (the Rust `mount_tree`): an
        image by its digest, with nothing read; a tree of records flattened
        (tree_mount.mojo). Raises `NO_PLACEMENT` for a placement that is not
        alive at `now_ms` or has no fs location, and what `flatten` raises."""
        var at = self._alive(id, now_ms)
        if at < 0:
            raise MountError.no_placement()
        var paths = List[String]()
        for j in range(len(self._state.placements[at].locations)):
            if not self._state.placements[at].locations[j].is_s3():
                paths.append(self._state.placements[at].locations[j].path())
        if len(paths) == 0:
            raise MountError.no_placement()
        var tree = self._state.placements[at].tree
        var held = self._state.tree_at(tree.hex())
        if held < 0:
            raise MountError.no_placement()
        if self._state.trees[held].is_image:
            return MountTree(paths^, Optional(tree), None)
        var flat = flatten(self._root, tree, self._state.trees[held].closure, paths.copy())
        return MountTree(paths^, None, Optional(flat^))

    def _alive(self, id: PlacementId, now_ms: UInt64) -> Int:
        """The position of the placement `id` if its lease has not ended at
        `now_ms`, or -1."""
        var at = self._state.placement_at(id)
        if at < 0 or self._state.placements[at].expires_ms <= now_ms:
            return -1
        return at

    def _forget(mut self, at: Int):
        """Takes the placement at position `at` away: its locations leave the
        table and its file is removed."""
        var id = self._state.placements[at].id.copy()
        var locations = self._state.placements[at].locations.copy()
        for j in range(len(locations)):
            try:
                _ = self._state.table.remove(locations[j].key())
            except:
                pass
        _ = remove_path(placement_file(self._root, id))
        _ = self._state.placements.pop(at)

    def _purge(mut self, now_ms: UInt64):
        """Takes away the placements whose lease ended (`expires_ms <=
        now_ms`): their locations leave the table and their files are
        removed; then the trees no placement reaches go."""
        var ended = List[PlacementId]()
        for i in range(len(self._state.placements)):
            if self._state.placements[i].expires_ms <= now_ms:
                ended.append(self._state.placements[i].id.copy())
        for i in range(len(ended)):
            self._forget(self._state.placement_at(ended[i]))
        drop_unreached(self._state, self._root)
