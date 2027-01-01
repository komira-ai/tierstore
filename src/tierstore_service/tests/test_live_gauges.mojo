# =============================================================================
# test_live_gauges.mojo: the handle of the five live series of `/metricz`
# (live_gauges.mojo).
# =============================================================================

from std.testing import assert_equal, assert_false, assert_true

from tierstore_service import BuildInfo, LiveGauges, Metricz, MetriczBlocks, config_sha256, live_blocks


def _page(blocks: MetriczBlocks) raises -> Metricz:
    return Metricz(blocks, BuildInfo(String("1.2.3"), String("0123456789ab")), None, config_sha256("[server]\n"))


def test_live_blocks_are_the_provider_resources_and_blocking_blocks_alone() raises:
    """`live_blocks` turns on `provider`, `resources` and `blocking` and no
    other block."""
    var blocks = live_blocks()
    assert_true(blocks.provider and blocks.resources and blocks.blocking)
    assert_false(
        blocks.cache or blocks.upstream or blocks.fs or blocks.outbox or blocks.late_requests
        or blocks.front_bounds or blocks.handoff or blocks.heap
    )


def test_a_fresh_handle_sets_every_series_to_zero() raises:
    """Applied before any set, the handle writes the five series at 0, the
    two of the resource `sources` with that label."""
    var page = _page(live_blocks())
    LiveGauges().apply(page)
    var text = page.render()
    assert_true("\ntierstore_provider_preparing 0\n" in text, text)
    assert_true('\ntierstore_resource_held{resource="sources"} 0\n' in text, text)
    assert_true('\ntierstore_resource_budget{resource="sources"} 0\n' in text, text)
    assert_true("\ntierstore_blocking_threads 0\n" in text, text)
    assert_true("\ntierstore_blocking_threads_limit 0\n" in text, text)


def test_a_set_through_one_copy_shows_through_every_copy_and_each_apply() raises:
    """A set through a copy of the handle is what every copy applies, and a
    later set replaces the earlier on the same page (a gauge, not a count)."""
    var handle = LiveGauges()
    var copy = handle.copy()
    copy.set_preparing(2)
    copy.set_sources(4, 8)
    copy.set_blocking(6, 16)
    var page = _page(live_blocks())
    handle.apply(page)
    var text = page.render()
    assert_true("\ntierstore_provider_preparing 2\n" in text, text)
    assert_true('\ntierstore_resource_held{resource="sources"} 4\n' in text, text)
    assert_true('\ntierstore_resource_budget{resource="sources"} 8\n' in text, text)
    assert_true("\ntierstore_blocking_threads 6\n" in text, text)
    assert_true("\ntierstore_blocking_threads_limit 16\n" in text, text)
    handle.set_preparing(1)
    handle.apply(page)
    assert_true("\ntierstore_provider_preparing 1\n" in page.render())


def test_apply_is_refused_on_a_page_without_the_blocks() raises:
    """A page with none of the blocks has no family to set: `apply` is
    refused by the name of the first family it lacks."""
    var page = _page(MetriczBlocks.none())
    var said = String("applied")
    try:
        LiveGauges().apply(page)
    except e:
        said = String(e)
    assert_equal(said, "tierstore: /metricz has no family tierstore_provider_preparing")


def main() raises:
    test_live_blocks_are_the_provider_resources_and_blocking_blocks_alone()
    test_a_fresh_handle_sets_every_series_to_zero()
    test_a_set_through_one_copy_shows_through_every_copy_and_each_apply()
    test_apply_is_refused_on_a_page_without_the_blocks()
