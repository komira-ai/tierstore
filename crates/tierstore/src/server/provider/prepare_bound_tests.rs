//! What the provider shows of its bounds: the bound of the sources in the resource manager's row,
//! and no family of a queue of reads, which a preparation no longer makes.

use tierstore_limits::Resource;

use super::testing::Rig;

/// Asserts that the resource manager's row of the sources has `trees.max_sources` as its budget
/// from the start and holds one source once one is prepared and mounted, and that `/metricz` shows,
/// before and after, none of the three families of the reads a preparation queued (the bytes they
/// held, the bound on those bytes, and the sources whose reads did not fit) and none of the
/// families the row replaced: a preparation queues no read.
#[tokio::test]
async fn the_sources_row_shows_the_bound_and_no_family_of_queued_reads() {
    let rig = Rig::new("prov-bound-metricz").await;
    let config = rig.bench.store.config().clone();
    let row = |rig: &Rig| rig.bench.store.limits().row(Resource::Sources);
    assert_eq!(row(&rig).budget, config.max_sources as u64);
    assert_eq!(row(&rig).held, 0);
    let gone = [
        "tierstore_provider_prefetch_queued_bytes",
        "tierstore_provider_prefetch_queued_bytes_limit",
        "tierstore_provider_prefetch_skipped_total",
        "tierstore_provider_sources",
        "tierstore_provider_sources_limit",
        "tierstore_provider_prepare_refused_total",
    ];
    let absent = |rig: &Rig| {
        let text = rig.bench.rig.cache.metrics();
        gone.iter().filter(|name| text.contains(**name)).count()
    };
    assert_eq!(absent(&rig), 0);
    rig.mounted("js.1", 0).await;
    assert_eq!(row(&rig).held, 1);
    assert_eq!(absent(&rig), 0);
}
