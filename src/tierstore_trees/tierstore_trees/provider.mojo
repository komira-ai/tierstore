# =============================================================================
# provider.mojo: the mount provider, the calls a job agent makes of a node
# for the trees of its runs: Prepare, Mount, Release and Sweep (the Rust
# release's crates/tierstore/src/server/provider/sources.rs, mount.proto's
# contract).
#
#   - Prepare(source, ref, mode) answers at once: it checks the request and
#     holds the source, and the preparation (provider_prepare.mojo) runs
#     later, in `work` or in the source's first Mount. A Prepare of a source
#     held with the same ref is a success that changes nothing (but starts
#     again a preparation that failed); with another ref it is refused.
#   - Mount(source) answers the directory of the source's tree, under the
#     mount: it runs the source's preparation if it is still to run (or failed
#     and is tried again), and renews the placement's lease to the node's
#     longest. A source not held (after a restart) is found by its path in the
#     tree store, or, for an attempt, by the path of the same source with no
#     attempt (what a provider before attempts placed).
#   - Release(source) ends the source and its placement at once, and for an
#     attempt the source with no attempt too. A source the provider knows
#     nothing of is released already: a success.
#   - Sweep(agent, keep, keep_attempts) releases every source of the agent but
#     those of the runs it keeps (from an attempt on, with keep_attempts), and
#     answers how many it released.
#
# The provider runs on one thread: a call does its work and answers (komira's
# HttpServer calls a dispatcher in turn), so where the Rust provider waits up
# to 25 s for a preparation in a Mount, this one has run it. The table of the
# sources held is bounded by `max_sources` (`trees.max_sources`), fixed at
# start. Time is the `Ticks` given, in Unix milliseconds.
#
# Not ported (docs/design/mojo-tierstore.md, step T11): the handover of the
# cache's lock (a call waits for the writer role in Rust), the check that a
# file system serves the mount, the stamps of a run's start, the log lines
# and metrics, and the read path of a placed tree (the tree core, step T12).
# =============================================================================

from std.collections import Dict, Optional

from tierstore_cache import TreeStore as NodeTrees, TreeStoreError
from tierstore_cache.tree_location import PlacementId
from tierstore_cache.tree_store import ErrorKind
from tstr_codec import TreeDigest
from tstree_codec import MAX_TREE_LIST_BYTES

from .provider_error import ANOTHER_REF, NOT_PREPARED_HERE, READ_ONLY_TREES, TREE_GONE, ProviderError
from .provider_names import SourceId, check_name, source_of
from .provider_prepare import (
    STAGE_FAILED,
    STAGE_PLACED,
    STAGE_PREPARING,
    STAGE_REFUSED,
    STAGE_UNMADE,
    prepare_source,
)
from .provider_wire import MODE_READ_ONLY, MODE_UNSPECIFIED, KeptAttempt, Source
from .seams import Ticks
from .store import ObjectReader

comptime DEFAULT_MOUNTPOINT = "/run/tierstore/fs"
"""Where the node's file system is mounted, when the provider's settings
name no other place."""

comptime DEFAULT_MAX_SOURCES = 16384
"""The most sources held at once: `trees.max_sources`' default."""

comptime RELEASED = "the source was released"
"""What a Mount of a source released while it was asked is refused with (in
Rust, a Mount waiting on the source when a release comes)."""


@fieldwise_init
struct ProviderSettings(Copyable, Movable):
    """The settings of a provider, fixed at start."""

    var mountpoint: String
    """Where the node's file system is mounted: a Mount answers a directory
    under it."""
    var max_sources: Int
    """The most sources held at once (`trees.max_sources`)."""
    var max_list_bytes: UInt64
    """The longest list or L2 sidecar read, in bytes."""

    @staticmethod
    def defaults() -> ProviderSettings:
        return ProviderSettings(String(DEFAULT_MOUNTPOINT), DEFAULT_MAX_SOURCES, UInt64(MAX_TREE_LIST_BYTES))


@fieldwise_init
struct _Held(Copyable, Movable):
    """A source the provider holds: its ref, its tree, and its stage with the
    reason of a stage that is not PLACED."""

    var id: SourceId
    var key: String
    var digest: TreeDigest
    var stage: UInt8
    var why: String


struct MountProvider[R: ObjectReader, T: Ticks](Movable):
    """The sources held on a node, the store their lists are read from and
    the tree store their trees are placed in."""

    var _reader: Self.R
    var _trees: NodeTrees
    var _ticks: Self.T
    var _settings: ProviderSettings
    # The key prefix of a tree list, `<folder>l/`, and of the folder.
    var _lists: String
    var _folder: String
    var _held: List[_Held]

    def __init__(out self, var reader: Self.R, var trees: NodeTrees, var ticks: Self.T, var settings: ProviderSettings) raises:
        """A provider over `reader` and `trees`. Raises when the tree store's
        objects prefix (`<folder>l/`, where a tree list is) does not end in
        `l/`, or when `max_sources` is not at least 1."""
        var lists = trees.config().objects_prefix
        if not lists.endswith("l/"):
            raise Error(String("the objects prefix ", lists, " does not end in l/: it is not where a tree list is"))
        if settings.max_sources < 1:
            raise Error(String("max_sources is ", settings.max_sources, ": it is at least 1"))
        self._folder = String(lists[byte = 0 : lists.byte_length() - 2])
        self._lists = lists^
        self._held = List[_Held](capacity=settings.max_sources)
        self._reader = reader^
        self._trees = trees^
        self._ticks = ticks^
        self._settings = settings^

    # ---- what a test looks at --------------------------------------------------

    def reader(mut self) -> ref [self._reader] Self.R:
        """The store the lists are read from."""
        return self._reader

    def trees(mut self) -> ref [self._trees] NodeTrees:
        """The tree store the trees are placed in."""
        return self._trees

    def ticks(mut self) -> ref [self._ticks] Self.T:
        """The clock."""
        return self._ticks

    def held(self) -> Int:
        """How many sources the provider holds."""
        return len(self._held)

    def waiting(self) -> Int:
        """How many held sources have a preparation to run."""
        var count = 0
        for i in range(len(self._held)):
            if self._held[i].stage == STAGE_PREPARING:
                count += 1
        return count

    # ---- the calls ---------------------------------------------------------------

    def prepare(mut self, source: Optional[Source], tree_ref: String, mode: Int32) raises ProviderError:
        """Prepare: holds `source` with its tree `tree_ref` (the `ref` of the
        request), to prepare."""
        var id = SourceId.of(source)
        var digest = self._digest_of(tree_ref)
        if mode != MODE_UNSPECIFIED and mode != MODE_READ_ONLY:
            raise ProviderError.refused(READ_ONLY_TREES)
        var at = self._find(id)
        if at >= 0:
            if self._held[at].key != tree_ref:
                raise ProviderError.refused(String(ANOTHER_REF, self._held[at].key))
            self._again_if_failed(at)
            return
        var budget = self._settings.max_sources
        if len(self._held) >= budget:
            raise ProviderError.unavailable(
                String(
                    "too many sources: sources: budget ",
                    budget,
                    ", held ",
                    len(self._held),
                    " (",
                    len(self._held),
                    " in use), needed 1: every item that holds it is in use (trees.max_sources): release one, or",
                    " retry",
                )
            )
        self._held.append(_Held(id^, tree_ref.copy(), digest, STAGE_PREPARING, String()))

    def work(mut self) -> Int:
        """Runs the preparation of every held source that has one to run, in
        the order they were held. Answers how many ran."""
        var ran = 0
        for i in range(len(self._held)):
            if self._held[i].stage == STAGE_PREPARING:
                self._run(i)
                ran += 1
        return ran

    def mount(mut self, source: Optional[Source]) raises ProviderError -> String:
        """Mount: the directory of the tree of `source`."""
        var id = SourceId.of(source)
        var at = self._find(id)
        if at < 0:
            return self._mount_inherited(id)
        self._again_if_failed(at)
        if self._held[at].stage == STAGE_PREPARING:
            self._run(at)
        var stage = self._held[at].stage
        if stage == STAGE_PLACED:
            var placement = self._placement_at(id)
            if not placement:
                self._held[at].stage = STAGE_PREPARING
                raise ProviderError.unavailable(TREE_GONE)
            self._renew(placement.value())
            return self._answer(id)
        if stage == STAGE_REFUSED:
            raise ProviderError.refused(self._held[at].why.copy())
        # FAILED or UNMADE: the next Mount tries again.
        raise ProviderError.unavailable(self._held[at].why.copy())

    def release(mut self, source: Optional[Source]) raises ProviderError:
        """Release: ends `source` and its placement, and for an attempt the
        source with no attempt too."""
        var id = SourceId.of(source)
        _ = self._release_id(id)
        if id.attempt != 0:
            _ = self._release_id(id.unnumbered())

    def sweep(mut self, agent: String, keep: List[String], keep_attempts: List[KeptAttempt]) raises ProviderError -> UInt32:
        """Sweep: releases every source of `agent` but those of the runs it
        keeps; answers how many had something to release."""
        check_name("agent", agent)
        var floors = Dict[String, UInt64]()
        for i in range(len(keep_attempts)):
            var run = keep_attempts[i].run
            var floor = keep_attempts[i].attempt
            var had = floors.get(run)
            if not had or floor < had.value():
                floors[run] = floor
        # A run kept whole keeps every attempt, unless keep_attempts names it.
        for i in range(len(keep)):
            if keep[i] not in floors:
                floors[keep[i]] = 0
        var swept = List[SourceId]()
        for i in range(len(self._held)):
            if _swept(self._held[i].id, agent, floors):
                _add_once(swept, self._held[i].id)
        var paths = self._trees.fs_paths(self._ticks.now_ms())
        for i in range(len(paths)):
            var found = source_of(paths[i], agent)
            if found and _swept(found.value(), agent, floors):
                _add_once(swept, found.value())
        var count = UInt32(0)
        for i in range(len(swept)):
            if self._release_id(swept[i]):
                count += 1
        return count

    # ---- inside --------------------------------------------------------------------

    def _digest_of(self, tree_ref: String) raises ProviderError -> TreeDigest:
        """The tree a ref names: `<folder>l/` and 64 lowercase hex digits."""
        if tree_ref.startswith(self._lists):
            var hex = String(tree_ref[byte = self._lists.byte_length() :])
            try:
                return TreeDigest.from_hex(hex)
            except:
                pass
        raise ProviderError.invalid(
            String("the ref is not the key of a tree list: ", self._lists, " and 64 lowercase hex digits")
        )

    def _find(self, id: SourceId) -> Int:
        for i in range(len(self._held)):
            if self._held[i].id == id:
                return i
        return -1

    def _again_if_failed(mut self, at: Int):
        """Starts again the preparation of the source at `at` if it failed."""
        var stage = self._held[at].stage
        if stage == STAGE_FAILED or stage == STAGE_UNMADE:
            self._held[at].stage = STAGE_PREPARING
            self._held[at].why = String()

    def _run(mut self, at: Int):
        """Runs the preparation of the source at `at`."""
        var now = self._ticks.now_ms()
        var outcome = prepare_source(
            self._reader,
            self._trees,
            self._held[at].id,
            self._held[at].key,
            self._held[at].digest,
            self._folder,
            self._settings.max_list_bytes,
            now,
        )
        self._held[at].stage = outcome.stage
        self._held[at].why = outcome.why^

    def _placement_at(mut self, id: SourceId) -> Optional[PlacementId]:
        """The placement at exactly the path of `id`, if one is alive."""
        var found = self._trees.locate_fs(id.path(), self._ticks.now_ms())
        if not found or found.value().path.byte_length() != 0:
            return None
        return found.value().placement.copy()

    def _renew(mut self, placement: PlacementId):
        """Renews the lease of `placement` to the node's longest. A renewal
        refused leaves the lease it had: the Rust release logs it and answers
        the directory all the same."""
        try:
            _ = self._trees.renew(placement, self._trees.config().ttl_max_ms, self._ticks.now_ms())
        except:
            pass

    def _answer(self, id: SourceId) -> String:
        """The directory of the source `id` under the mount."""
        var mountpoint = self._settings.mountpoint
        if mountpoint.endswith("/"):
            return String(mountpoint, id.path())
        return String(mountpoint, "/", id.path())

    def _mount_inherited(mut self, id: SourceId) raises ProviderError -> String:
        """The Mount of a source not held: its placement from before."""
        var placement = self._placement_at(id)
        var placed = id.copy()
        if not placement and id.attempt != 0:
            placed = id.unnumbered()
            placement = self._placement_at(placed)
        if not placement:
            raise ProviderError.unavailable(NOT_PREPARED_HERE)
        self._renew(placement.value())
        return self._answer(placed)

    def _release_id(mut self, id: SourceId) raises ProviderError -> Bool:
        """Ends the source `id`: forgets it and releases its placement.
        Answers whether there was anything to end."""
        var existed = False
        var at = self._find(id)
        if at >= 0:
            _ = self._held.pop(at)
            existed = True
        var placement = self._placement_at(id)
        if placement:
            existed = True
            try:
                self._trees.release(placement.value(), self._ticks.now_ms())
            except e:
                if not (e.kind == ErrorKind.UNKNOWN_PLACEMENT):
                    raise ProviderError.unavailable(String("the placement was not released: ", e.message))
        return existed


def _swept(id: SourceId, agent: String, floors: Dict[String, UInt64]) -> Bool:
    """Whether a sweep of `agent` that keeps `floors` (a run and the first
    attempt of it kept, 0 for every attempt) releases `id`."""
    if id.agent != agent:
        return False
    var floor = floors.get(id.run)
    if not floor:
        return True
    return id.attempt != 0 and id.attempt < floor.value()


def _add_once(mut ids: List[SourceId], id: SourceId):
    for i in range(len(ids)):
        if ids[i] == id:
            return
    ids.append(id.copy())
