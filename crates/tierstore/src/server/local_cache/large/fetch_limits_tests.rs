//! The fetch engine's buffers as an account of the resource manager: the budget in whole cells,
//! the buffers in use read at each export, and the engine's own peak as the account's.

use std::sync::{Arc, Mutex};

use tierstore_fetch::Stats;
use tierstore_fetch::plan::CELL_BYTES;
use tierstore_limits::{Manager, Resource};

use super::{Read, report};

/// Counts of an engine that a test sets: `None` once the engine is gone.
fn engine() -> (Arc<Mutex<Option<Stats>>>, Read) {
    let now = Arc::new(Mutex::new(Some(Stats::default())));
    let read = Arc::clone(&now);
    (now, Arc::new(move || read.lock().unwrap().clone()))
}

/// Sets the buffers the engine uses now and the most it has used at once.
fn set(now: &Mutex<Option<Stats>>, buffers: u64, buffers_peak: u64) {
    *now.lock().unwrap() = Some(Stats {
        buffers,
        buffers_peak,
        ..Stats::default()
    });
}

/// Asserts that the fetch buffers' account is the pool in whole cells (rounded down, one at the
/// least), the buffers in use now, all in use, read at each export, the engine's own peak between
/// two exports as `in_use_peak` (kept when the engine's falls), and nothing once the engine is
/// gone; and that `/metricz` renders those numbers, the peak as `in_use_peak`, under the label
/// `fetch_buffer_bytes`. Catches a budget in bytes the pool never admits, a held read once, a peak
/// seen only at a scrape, a peak left off the page, and a manager that keeps a dropped engine's
/// numbers.
#[test]
fn fetch_buffer_bytes_rows_report_budget_held_in_use() {
    let limits = Manager::unlimited();
    let (now, read) = engine();
    report(&limits, 5 * CELL_BYTES + CELL_BYTES / 2, read);
    let numbers = || {
        let row = limits.row(Resource::FetchBufferBytes);
        (row.budget, row.held, row.in_use, row.in_use_peak)
    };
    assert_eq!(numbers(), (5 * CELL_BYTES, 0, 0, 0));
    set(&now, 1, 4);
    assert_eq!(
        numbers(),
        (5 * CELL_BYTES, CELL_BYTES, CELL_BYTES, 4 * CELL_BYTES)
    );
    let page = crate::server::runtime::limits::render(&limits);
    for line in [
        format!(
            "tierstore_resource_budget{{resource=\"fetch_buffer_bytes\"}} {}",
            5 * CELL_BYTES
        ),
        format!("tierstore_resource_held{{resource=\"fetch_buffer_bytes\"}} {CELL_BYTES}"),
        format!("tierstore_resource_in_use{{resource=\"fetch_buffer_bytes\"}} {CELL_BYTES}"),
        format!(
            "tierstore_resource_in_use_peak{{resource=\"fetch_buffer_bytes\"}} {}",
            4 * CELL_BYTES
        ),
    ] {
        assert!(page.lines().any(|l| l == line), "{line}\n{page}");
    }
    set(&now, 0, 0);
    assert_eq!(numbers(), (5 * CELL_BYTES, 0, 0, 4 * CELL_BYTES));
    *now.lock().unwrap() = None;
    assert_eq!(numbers(), (5 * CELL_BYTES, 0, 0, 4 * CELL_BYTES));
    let small = Manager::unlimited();
    report(&small, CELL_BYTES / 2, engine().1);
    assert_eq!(small.row(Resource::FetchBufferBytes).budget, CELL_BYTES);
}
