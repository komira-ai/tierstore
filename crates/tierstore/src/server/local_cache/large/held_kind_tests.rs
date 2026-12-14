//! The bytes held by kind of holder on the cache's `/metricz` (`served/holders.rs`): the read
//! path's families show them, one series for each kind, whatever the holders.
//!
//! Catches: a read path whose page leaves the family out, shows it twice, or grows a series with
//! each holder (a label naming a holder); bytes counted to a kind other than the holder's.

use tierstore_fetch_api::entry::{EntrySpec, EntryStore as _};
use tierstore_fetch_api::ids::HolderId;
use tierstore_testkit::dir::TestDir;

use super::stack;
use super::stack_tests::{Front, holding, parts};
use super::testing::{MIB, generation, pack_id};

/// The lines of the family on `page`.
fn family(page: &str) -> Vec<&str> {
    page.lines()
        .filter(|line| line.contains("tierstore_resource_held_bytes_by_kind"))
        .collect()
}

/// Asserts that the page of a cache with a read path shows the family once, both kinds at 0 with
/// no holder; that two holders no session registered, sharing a group, are shown as `other`, the
/// shared group once; and that the page has the same lines of the family with no holder and with
/// two. Catches a page without the family, a series for each holder, and a shared group counted
/// twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_page_shows_the_held_bytes_by_kind_with_no_series_for_a_holder() {
    let dir = TestDir::under(std::env::temp_dir(), "tsheld-kind");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let stack = stack::start(parts(&root, 64 * MIB, &legacy, &holding(&[]))).unwrap();
    stack.first_take().await;
    let front = Front::over("tsheld-kind-front", &stack);
    let none = front.page();
    assert_eq!(
        family(&none),
        [
            "# TYPE tierstore_resource_held_bytes_by_kind gauge",
            "tierstore_resource_held_bytes_by_kind{resource=\"cache_disk\",kind=\"session\"} 0",
            "tierstore_resource_held_bytes_by_kind{resource=\"cache_disk\",kind=\"other\"} 0",
        ]
    );
    let spec = |key: &str| EntrySpec {
        pack: pack_id(key, generation(1)),
        size: MIB,
    };
    let store = stack.store();
    store
        .hold_groups(HolderId(1), &spec("cas/a"), &[0])
        .unwrap();
    store
        .hold_groups(HolderId(2), &spec("cas/a"), &[0])
        .unwrap();
    store
        .hold_groups(HolderId(2), &spec("cas/b"), &[0])
        .unwrap();
    let held = front.page();
    assert_eq!(
        family(&held),
        [
            "# TYPE tierstore_resource_held_bytes_by_kind gauge",
            "tierstore_resource_held_bytes_by_kind{resource=\"cache_disk\",kind=\"session\"} 0",
            &format!(
                "tierstore_resource_held_bytes_by_kind{{resource=\"cache_disk\",kind=\"other\"}} {}",
                2 * MIB
            ),
        ]
    );
    assert_eq!(store.held_bytes(), 2 * MIB);
    store.drop_holder(HolderId(1));
    store.drop_holder(HolderId(2));
    assert_eq!(family(&front.page()), family(&none));
}
