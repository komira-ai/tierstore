//! The bound of the provider's table at and past its limit: the table of sources refuses a new
//! source past `trees.max_sources`, `UNAVAILABLE` and counted, until a release makes room. The
//! preparations are admitted by the bytes of their lists (`prepare_lists_tests`).

use super::testing::{READ_ONLY, Rig, source, unavailable};
use crate::server::local_cache::trees::TreesConfig;

/// The sources held, the preparations admitted and the refusals, as `/metricz` shows them.
fn counts(rig: &Rig) -> (u64, u64, u64) {
    rig.provider.shared.counts.counts()
}

/// Asserts that the table holds no more sources than `trees.max_sources`: with a bound of two, a
/// third new source is refused `UNAVAILABLE` with the numbers of the sources' account, and counted,
/// while a `Prepare` of a source already held is still a success; once one is released, the third
/// is taken. The gauge and the counter on `/metricz` say so.
#[tokio::test]
async fn a_new_source_past_the_bound_of_the_table_is_unavailable_until_one_is_released() {
    let config = TreesConfig {
        max_sources: 2,
        ..TreesConfig::default()
    };
    let rig = Rig::with("prov-table-bound", config, |_| {}).await;
    let provider = &rig.provider;
    provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .expect("the first");
    provider
        .prepare(source("js.2", 0), &rig.key, READ_ONLY)
        .expect("the second");
    assert_eq!(counts(&rig).0, 2);

    let over = provider
        .prepare(source("js.3", 0), &rig.key, READ_ONLY)
        .unwrap_err();
    assert_eq!(
        unavailable(over),
        "too many sources: sources: budget 2, held 2 (2 in use), needed 1: every item that holds \
         it is in use (trees.max_sources): release one, or retry"
    );
    assert_eq!((counts(&rig).0, counts(&rig).2), (2, 1));
    assert!(provider.mount(source("js.3", 0)).await.is_err());
    provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .expect("a source held is prepared again");
    assert_eq!((counts(&rig).0, counts(&rig).2), (2, 1));

    provider.release(source("js.1", 0)).expect("released");
    assert_eq!(counts(&rig).0, 1);
    provider
        .prepare(source("js.3", 0), &rig.key, READ_ONLY)
        .expect("room again");
    assert_eq!(
        provider.mount(source("js.3", 0)).await,
        Ok(Rig::path_of("js.3", 0))
    );
    let text = rig.bench.rig.cache.metrics();
    assert!(text.contains("\ntierstore_provider_sources 2\n"), "{text}");
    assert!(
        text.contains("\ntierstore_provider_prepare_refused_total 1\n"),
        "{text}"
    );
}
