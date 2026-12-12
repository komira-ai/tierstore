//! The start of the read path over the entries an earlier process left (komira-ai/tierstore#893):
//! the evictor's count of them, a walk of the whole of `packs-v2/` that locks every data file no
//! process holds, is made by the evictor's loop and not by the start, so a restart after a crash
//! serves while it counts. The count is held at a gate ([`StackParts::before_count`]) that waits
//! only on the loop's thread, and says on which thread it was called: a start that counts in place
//! is seen to, and does not wait at the gate.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use hyper::StatusCode;
use tierstore_testkit::dir::TestDir;

use super::stack::{self, BeforeCount};
use super::stack_tests::{Front, gone, holding, parts, settled};
use super::testing::{MIB, generation, object};

/// The name of the evictor's thread.
const LOOP: &str = "ts-evict";

/// A gate on the count of the first take: each call says the name of its thread on `called`, and
/// one on the loop's thread waits until `open` sends or is dropped.
fn gate(called: Sender<String>, open: Receiver<()>) -> BeforeCount {
    let open = Mutex::new(open);
    Arc::new(move || {
        let thread = std::thread::current().name().unwrap_or_default().to_owned();
        let on_loop = thread == LOOP;
        let _ = called.send(thread);
        if on_loop {
            let open = open
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = open.recv();
        }
    })
}

/// Asserts that a stack started over the entries an earlier process left does not count them in
/// its start: the count is made on the evictor's thread, and while it is held there the restarted
/// read path serves an object read before from the cells its journal kept, with its bytes and no
/// request to the upstream, and the gauge of the budget is set; once the count is let go, the
/// first take ends with the lock taken.
/// Catches a start that walks the whole of `packs-v2/` before it returns, which after a crash
/// keeps every call on the mount waiting for as long as the volume holds entries.
#[tokio::test]
async fn a_restart_serves_while_the_evictor_counts_the_entries_an_earlier_process_left() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-first-take");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let (bytes, g) = (object(3 * MIB + 7, 11), generation(11));
    let before = holding(&[("cas/left", &bytes, g)]);
    {
        let earlier = stack::start(parts(&root, 64 * MIB, &legacy, &before)).unwrap();
        let store = Arc::downgrade(earlier.store());
        let front = Front::over("tsstack-first-take-earlier", &earlier);
        front.holds(&[("cas/left", &bytes)]).await;
        assert_eq!(front.get("cas/left").await.0, StatusCode::OK);
        settled(&earlier).await;
        drop(front);
        drop(earlier);
        gone(store).await;
    }
    let (called, calls) = channel();
    let (open, held) = channel();
    let after = holding(&[("cas/left", &bytes, g)]);
    let mut stack_parts = parts(&root, 64 * MIB, &legacy, &after);
    stack_parts.before_count = Some(gate(called, held));
    let stack = stack::start(stack_parts).unwrap();
    // Dropped before the stack, whose drop joins the loop: a gate still shut is let go first.
    let open = open;
    let first = calls.recv().unwrap();
    assert_eq!(
        first, LOOP,
        "the count of the entries left ran on this thread"
    );
    let front = Front::over("tsstack-first-take-after", &stack);
    front.holds(&[("cas/left", &bytes)]).await;
    assert_eq!(
        front.get("cas/left").await,
        (StatusCode::OK, bytes.to_vec())
    );
    assert!(after.gets().is_empty(), "{:?}", after.gets());
    let gauge = format!("\ntierstore_cache_budget_bytes {}\n", 64 * MIB);
    let metrics = stack.large().metrics();
    assert!(metrics.contains(&gauge), "{gauge} in {metrics}");
    open.send(()).unwrap();
    stack.first_take().await;
    assert!(stack.is_evictor());
    assert_eq!(calls.try_recv().ok(), None, "the count was made once");
    drop(front);
    drop(stack);
}
