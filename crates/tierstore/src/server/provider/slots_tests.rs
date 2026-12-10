//! The account of the sources: a `Prepare` of a new source past `trees.max_sources` is refused
//! with the account's numbers, a `Prepare` of a source held with the same ref takes no second
//! slot, every source held is in use, and the bound the cache's gauge shows is the account's
//! budget.

use tierstore_limits::{Resource, Row};

use super::testing::{READ_ONLY, Rig, source, unavailable};
use crate::server::local_cache::ProviderLimits;
use crate::server::local_cache::trees::TreesConfig;

/// The numbers of the sources' account of the rig's store.
fn sources(rig: &Rig) -> Row {
    rig.bench.store.limits().row(Resource::Sources)
}

/// A rig whose provider holds at most `most` sources.
async fn bounded(name: &str, most: usize) -> Rig {
    let config = TreesConfig {
        max_sources: most,
        ..TreesConfig::default()
    };
    Rig::with(name, config, |_| {}).await
}

/// Asserts that a `Prepare` of a new source when every slot is held is refused `UNAVAILABLE` with
/// the sources' budget, what they hold and what it needed, by exact equality of the text, that
/// the account and the cache's counter count the refusal, and that the table is unchanged.
/// Catches a refusal that says a bare count of the sources.
#[tokio::test]
async fn source_refusal_names_sources_budget_held_needed() {
    let rig = bounded("prov-slots-refused", 2).await;
    let provider = &rig.provider;
    provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .unwrap();
    provider
        .prepare(source("js.2", 0), &rig.key, READ_ONLY)
        .unwrap();
    let refused = provider
        .prepare(source("js.3", 0), &rig.key, READ_ONLY)
        .unwrap_err();
    assert_eq!(
        unavailable(refused),
        "too many sources: sources: budget 2, held 2 (2 in use), needed 1: every item that holds \
         it is in use (trees.max_sources): release one, or retry"
    );
    let row = sources(&rig);
    assert_eq!((row.budget, row.held, row.refusals), (2, 2, 1));
    assert_eq!(rig.provider.shared.counts.counts(), (2, 0, 1));
}

/// Asserts that a `Prepare` of a source the table holds with the same ref takes no second slot, at
/// the bound too, and that the release gives the one slot back. Catches a `Prepare` again that
/// charges the source twice.
#[tokio::test]
async fn an_existing_source_with_the_same_ref_is_not_charged_twice() {
    let rig = bounded("prov-slots-again", 1).await;
    let provider = &rig.provider;
    provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .unwrap();
    provider
        .prepare(source("js.1", 0), &rig.key, READ_ONLY)
        .unwrap();
    assert_eq!((sources(&rig).held, sources(&rig).refusals), (1, 0));
    provider.release(source("js.1", 0)).unwrap();
    assert_eq!(sources(&rig).held, 0);
}

/// Asserts that every source the table holds is in use, as the sources are never let go, while
/// sources are prepared and released, and that the peak is the most held. Catches a source counted
/// held but not in use, which an export would show as one the node could let go.
#[tokio::test]
async fn in_use_equals_held_for_sources() {
    let rig = bounded("prov-slots-in-use", 8).await;
    let provider = &rig.provider;
    for run in ["js.1", "js.2", "js.3"] {
        provider
            .prepare(source(run, 0), &rig.key, READ_ONLY)
            .unwrap();
        let row = sources(&rig);
        assert_eq!(row.in_use, row.held);
    }
    provider.release(source("js.2", 0)).unwrap();
    let row = sources(&rig);
    assert_eq!((row.held, row.in_use, row.unused), (2, 2, 0));
    assert_eq!(row.in_use_peak, 3);
}

/// Asserts that the bound of the sources the cache's gauge shows
/// (`tierstore_provider_sources_limit`) and the budget of the sources' account are one number,
/// `trees.max_sources`, and that the account is exported from the provider's start. Catches the
/// two set from different places.
#[tokio::test]
async fn preparations_limit_and_manager_budget_are_one_number() {
    let rig = bounded("prov-slots-one-number", 7).await;
    let limits = rig.provider.shared.counts.limits();
    assert_eq!(
        limits,
        Some(ProviderLimits {
            sources: 7,
            preparing: TreesConfig::default().prepare_concurrency as u64,
        })
    );
    assert_eq!(sources(&rig).budget, 7);
    let exported = rig.bench.store.limits().snapshot();
    assert!(
        exported
            .rows
            .iter()
            .any(|row| row.resource == Resource::Sources)
    );
}
