# =============================================================================
# live_gauges.mojo: the gauges of `/metricz` that a part of the process sets
# and the front reads at each scrape.
#
# A page of `/metricz` is a value one thread owns (metricz.mojo), while the
# figures of three families are known to other threads: the preparations
# under way, the sources the provider holds, and the blocking threads of the
# process. `LiveGauges` is the handle they are set through: a copy of it
# shares its words (atomics) with every other copy, so the part that knows a
# figure sets it from its own thread, and each thread of the S3 front, just
# before it renders its page, copies the words onto that page (`apply`). As
# the Rust release reads those figures from their holders at the scrape
# ("or read from its holders at this scrape", crates/tierstore/docs/
# metrics.md), a figure is as fresh as its last set.
#
# The series, as the black-box case t3-stall reads them
# (crates/tierstore-blackbox/src/metrics.rs):
#
#   tierstore_provider_preparing
#   tierstore_resource_held{resource="sources"}
#   tierstore_resource_budget{resource="sources"}
#   tierstore_blocking_threads
#   tierstore_blocking_threads_limit
#
# Each is set on a page that has the block of its family (`MetriczBlocks`:
# `provider`, `resources`, `blocking`); `LIVE_BLOCKS` is those three alone.
# =============================================================================

from std.memory import ArcPointer

from atomic_alias import AtomicI64

from .metricz import Metricz, MetriczBlocks

comptime SOURCES_RESOURCE = "sources"
"""The value of the `resource` label of the sources the provider holds."""


def live_blocks() -> MetriczBlocks:
    """The blocks that hold the families of `LiveGauges`: `provider`,
    `resources` and `blocking`, and no other."""
    var blocks = MetriczBlocks.none()
    blocks.provider = True
    blocks.resources = True
    blocks.blocking = True
    return blocks


struct _Words(Movable):
    var preparing: AtomicI64
    var sources_held: AtomicI64
    var sources_budget: AtomicI64
    var blocking_threads: AtomicI64
    var blocking_limit: AtomicI64

    def __init__(out self):
        self.preparing = AtomicI64(Int64(0))
        self.sources_held = AtomicI64(Int64(0))
        self.sources_budget = AtomicI64(Int64(0))
        self.blocking_threads = AtomicI64(Int64(0))
        self.blocking_limit = AtomicI64(Int64(0))


struct LiveGauges(Copyable, ImplicitlyCopyable, Movable):
    """The figures of the live gauges (module header), shared by every copy
    of the handle and settable from any thread. Each starts at 0."""

    var _words: ArcPointer[_Words]

    def __init__(out self):
        self._words = ArcPointer[_Words](_Words())

    def set_preparing(self, count: Int):
        """The preparations that read their list or make their tree now
        (`tierstore_provider_preparing`)."""
        self._words[].preparing.store(Int64(count))

    def set_sources(self, held: Int, budget: Int):
        """The sources the provider holds and the most it may hold
        (`tierstore_resource_held` and `tierstore_resource_budget` of the
        resource `sources`)."""
        self._words[].sources_held.store(Int64(held))
        self._words[].sources_budget.store(Int64(budget))

    def set_blocking(self, threads: Int, limit: Int):
        """The blocking threads that run now and the most that may run
        (`tierstore_blocking_threads` and `tierstore_blocking_threads_limit`)."""
        self._words[].blocking_threads.store(Int64(threads))
        self._words[].blocking_limit.store(Int64(limit))

    def apply(self, mut page: Metricz) raises:
        """Sets the five series on `page` to the figures now held. Refused,
        as `Metricz.set` is, when `page` lacks a block of `live_blocks`."""
        var none = List[String]()
        page.set(String("tierstore_provider_preparing"), none, Float64(self._words[].preparing.load()))
        var sources = List[String]()
        sources.append(String(SOURCES_RESOURCE))
        page.set(String("tierstore_resource_held"), sources, Float64(self._words[].sources_held.load()))
        page.set(String("tierstore_resource_budget"), sources, Float64(self._words[].sources_budget.load()))
        page.set(String("tierstore_blocking_threads"), none, Float64(self._words[].blocking_threads.load()))
        page.set(String("tierstore_blocking_threads_limit"), none, Float64(self._words[].blocking_limit.load()))
