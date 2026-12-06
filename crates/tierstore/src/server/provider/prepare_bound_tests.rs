//! The bounds of the provider on `/metricz`: the table of sources and the turns of the
//! preparations, shown from the start of the provider; and no queue of reads, which the provider no
//! longer makes.

use super::testing::Rig;

/// The sample `name` of the cache's block of `/metricz` on the rig's node.
fn sample(rig: &Rig, name: &str) -> u64 {
    let text = rig.bench.rig.cache.metrics();
    let prefix = format!("\n{name} ");
    let at = text
        .find(&prefix)
        .unwrap_or_else(|| panic!("no {name} in:\n{text}"));
    let rest = &text[at + prefix.len()..];
    rest[..rest.find('\n').expect("a line")]
        .parse()
        .expect("a number")
}

/// Asserts that `/metricz` shows the bounds of the sources and the preparations from the start,
/// with the bounds of the trees' table, and shows no series of a queue of reads: the provider
/// reads no file of a tree, so it queues none.
#[tokio::test]
async fn metricz_shows_the_bounds_of_the_sources_and_the_preparations_and_no_queue_of_reads() {
    let rig = Rig::new("prov-bound-metricz").await;
    let config = rig.bench.store.config().clone();
    let limits = [
        (
            "tierstore_provider_sources_limit",
            config.max_sources as u64,
        ),
        (
            "tierstore_provider_preparing_limit",
            config.prepare_concurrency as u64,
        ),
    ];
    for (name, limit) in limits {
        assert_eq!(sample(&rig, name), limit, "{name}");
    }
    let text = rig.bench.rig.cache.metrics();
    assert!(!text.contains("tierstore_provider_prefetch"), "{text}");
}
