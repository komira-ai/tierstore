//! What `/metricz` shows of the provider's bounds: the bound of the sources, and no family of a
//! queue of reads, which a preparation no longer makes.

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

/// Asserts that `/metricz` shows the bound of the sources from the start, and, before and after a
/// source is prepared and mounted, none of the three families of the reads a preparation queued
/// (the bytes they held, the bound on those bytes, and the sources whose reads did not fit): a
/// preparation queues no read.
#[tokio::test]
async fn metricz_shows_the_bound_of_the_sources_and_no_family_of_queued_reads() {
    let rig = Rig::new("prov-bound-metricz").await;
    let config = rig.bench.store.config().clone();
    assert_eq!(
        sample(&rig, "tierstore_provider_sources_limit"),
        config.max_sources as u64
    );
    let gone = [
        "tierstore_provider_prefetch_queued_bytes",
        "tierstore_provider_prefetch_queued_bytes_limit",
        "tierstore_provider_prefetch_skipped_total",
    ];
    let absent = |rig: &Rig| {
        let text = rig.bench.rig.cache.metrics();
        gone.iter().filter(|name| text.contains(**name)).count()
    };
    assert_eq!(absent(&rig), 0);
    rig.mounted("js.1", 0).await;
    assert_eq!(sample(&rig, "tierstore_provider_sources"), 1);
    assert_eq!(absent(&rig), 0);
}
