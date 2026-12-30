# =============================================================================
# metricz.mojo: the page of `/metricz`.
#
# A `Metricz` is the families of one process, in the Prometheus text format
# komira's `metrics` renders (`# HELP`, `# TYPE`, then the sample lines): the
# names, kinds, labels and bounds of crates/tierstore/docs/metrics.md, which
# a test holds it to (tests/test_metricz.mojo), as the Rust release's
# server/metrics_page_tests.rs holds its own.
#
# BLOCKS. As the Rust release renders the block of a source only when the
# process has that source ("A process without one component has none of that
# component's series"), the families come in blocks, each for one part of the
# service, and a page holds only the blocks it is made with
# (`MetriczBlocks`). The step that ports a part turns its block on, and counts
# into its families; until then the part's series are absent, not zero. In
# the order a page renders them:
#
#   cache          the cache of a cache node (families_cache.mojo)
#   upstream       the cache's connections to its upstream
#   provider       the mount provider, the trees of records, the put ingest
#   fs             the mount and its file system core (families_fs.mojo)
#   outbox         write-behind: the outbox, its claims, its peers' reads
#   late_requests  the requests that came too late in a drain
#   front_bounds   the bodies of the S3 front
#   resources      the budgets of the process's resources
#   handoff        the conversations of the hand-off
#   blocking       the blocking calls of the process
#   heap           the memory the allocator has committed
#
# (the server-side blocks are in families_server.mojo). After them, on every
# page, come `tierstore_build_info` and `tierstore_config_info`, each one
# series of value 1, whose labels are those the Rust release writes and its
# update hook reads back: the version and the commit of the build, then the
# port of `server.slot` only when it is given; and the SHA-256 of the bytes
# of the node file the process read at its start. A page without the cache
# block begins with the line the Rust release writes when it has no source
# of counters.
#
# The families of the parts this release does not serve (section 1.1 of
# docs/design/mojo-tierstore.md: the hot and cold tiers of a storage node and
# the requests of their stores, and the OCI front) are in no block.
#
# ONE OWNER. A page is a value: its holder counts into it and renders it from
# one thread (komira's `Family` takes `mut self`). Each thread of the S3 front
# holds its own (tierstore_front).
# =============================================================================

from std.collections import Optional

from containers.slab import Slab
from crypto import hex_lower_array_32, sha256
from metrics.family import Family
from metrics.text_format import MetricsTextError

from .families_cache import add_cache_families
from .families_fs import add_fs_families, add_outbox_families
from .families_server import (
    add_blocking_families,
    add_front_bounds_families,
    add_handoff_families,
    add_heap_families,
    add_late_requests_families,
    add_provider_families,
    add_resources_families,
    add_upstream_families,
)
from .family_table import FamilyTable

comptime NO_SOURCE_LINE = "# this server has no proxy, no OCI read front and no local cache\n"
"""The first line of a page without the cache block, as the Rust release
writes it for a server with no source of counters."""


@fieldwise_init
struct BuildInfo(Copyable, Movable):
    """The build a page says answered: its version and the commit it was
    built from (twelve hex digits, or `unknown`), which the program that
    starts the service is given at its build."""

    var version: String
    var commit: String


@fieldwise_init
struct MetriczBlocks(Copyable, ImplicitlyCopyable, Movable):
    """The blocks of families a page holds (module header), one flag each."""

    var cache: Bool
    var upstream: Bool
    var provider: Bool
    var fs: Bool
    var outbox: Bool
    var late_requests: Bool
    var front_bounds: Bool
    var resources: Bool
    var handoff: Bool
    var blocking: Bool
    var heap: Bool

    @staticmethod
    def none() -> MetriczBlocks:
        """No block: the page of a process with none of the parts."""
        return MetriczBlocks(False, False, False, False, False, False, False, False, False, False, False)

    @staticmethod
    def every() -> MetriczBlocks:
        """Every block: the page of a process with every part."""
        return MetriczBlocks(True, True, True, True, True, True, True, True, True, True, True)


def config_sha256(text: String) -> String:
    """The SHA-256 of the bytes of `text`, as 64 lower-case hex digits: what
    `tierstore_config_info` carries of the node file."""
    return hex_lower_array_32(sha256(text.as_bytes()))


struct Metricz(Movable):
    """The page of `/metricz` of one process (module header)."""

    var _table: FamilyTable
    var _no_source: Bool

    def __init__(
        out self, blocks: MetriczBlocks, build: BuildInfo, slot: Optional[UInt64], config_digest: String
    ) raises:
        """The page of the blocks `blocks`, with the build gauge of `build`
        (and `slot` when there is one) and the config gauge of
        `config_digest`, the `config_sha256` of the node file."""
        self._table = FamilyTable()
        self._no_source = not blocks.cache
        _add_blocks(self._table, blocks)
        _add_build(self._table, build, slot, config_digest)

    def render(self) -> String:
        """The text of the page: every family, in order."""
        var out = String()
        if self._no_source:
            out += NO_SOURCE_LINE
        for i in range(len(self._table.families)):
            self._table.families[i].render(out)
        return out^

    def inc(mut self, name: String, labels: List[String], by: UInt64 = 1) raises:
        """Adds `by` to the series `labels` of the counter `name`. Refused
        when the page has no such family, and as komira's `Family.inc`
        refuses (another kind, a wrong number of label values, a series past
        the family's bound); a refused call counts nothing."""
        var i = self._index(name)
        var id = self._table.families[i].series(labels)
        self._table.families[i].inc(id, by)

    def set(mut self, name: String, labels: List[String], value: Float64) raises:
        """Sets the series `labels` of the gauge `name` to `value`. Refused
        as `inc` is."""
        var i = self._index(name)
        var id = self._table.families[i].series(labels)
        self._table.families[i].set(id, value)

    def observe(mut self, name: String, labels: List[String], value: Float64) raises:
        """Counts `value` into the series `labels` of the histogram `name`.
        Refused as `inc` is."""
        var i = self._index(name)
        var id = self._table.families[i].series(labels)
        self._table.families[i].observe(id, value)

    def _index(self, name: String) raises -> Int:
        for i in range(len(self._table.names)):
            if self._table.names[i] == name:
                return i
        raise Error(String("tierstore: /metricz has no family ", name))


def _add_blocks(mut t: FamilyTable, blocks: MetriczBlocks) raises MetricsTextError:
    """The families of each block that is on, in the order of the module
    header."""
    if blocks.cache:
        add_cache_families(t)
    if blocks.upstream:
        add_upstream_families(t)
    if blocks.provider:
        add_provider_families(t)
    if blocks.fs:
        add_fs_families(t)
    if blocks.outbox:
        add_outbox_families(t)
    if blocks.late_requests:
        add_late_requests_families(t)
    if blocks.front_bounds:
        add_front_bounds_families(t)
    if blocks.resources:
        add_resources_families(t)
    if blocks.handoff:
        add_handoff_families(t)
    if blocks.blocking:
        add_blocking_families(t)
    if blocks.heap:
        add_heap_families(t)


def _add_build(
    mut t: FamilyTable, build: BuildInfo, slot: Optional[UInt64], config_digest: String
) raises MetricsTextError:
    """`tierstore_build_info` and `tierstore_config_info` (module header)."""
    var names: List[String] = ["version", "commit"]
    var values = List[String]()
    values.append(build.version.copy())
    values.append(build.commit.copy())
    if slot:
        names.append("slot")
        values.append(String(slot.value()))
    var info = Family.gauge(
        "tierstore_build_info", "Always 1: the version and the commit of the build that answered", names^, 1
    )
    var build_series = info.series(values)
    info.set(build_series, 1.0)
    t.families.append(info^)
    t.names.append("tierstore_build_info")
    var config = Family.gauge(
        "tierstore_config_info",
        "Always 1: the SHA-256 of the configuration file the process read at its start",
        ["sha256"],
        1,
    )
    var digest = List[String]()
    digest.append(config_digest.copy())
    var config_series = config.series(digest)
    config.set(config_series, 1.0)
    t.families.append(config^)
    t.names.append("tierstore_config_info")
