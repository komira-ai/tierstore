//! The budget and the marks of the read path's evictor ([`stack::start`]): the budget and the free
//! floor on `/metricz` and in the start's line on stderr, and a pass that finds `packs-v2/` past
//! 90 percent of its budget letting go of the entries nothing uses, open or closed, down to 80
//! percent, while it punches no cell of a held entry within the budget. The passes are run by
//! hand; the loop's first is an hour away.

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tierstore_fetch_api::entry::{Entry as _, EntryStore as _};
use tierstore_fetch_api::ids::HolderId;
use tierstore_testkit::dir::TestDir;
use tracing::Level;
use tracing::subscriber::with_default;

use super::stack::{self, Stack};
use super::stack_tests::{Front, holding, parts, written};
use super::testing::{MIB, generation, pack_id};
use crate::server::build_info::stderr_log::LineLog;

/// The lines the start says on stderr, as the binary's subscriber writes them.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Lines {
    /// Every line said, in order.
    fn all(&self) -> Vec<String> {
        let bytes = self.0.lock().unwrap().clone();
        let text = String::from_utf8(bytes).unwrap();
        text.lines().map(str::to_owned).collect()
    }
}

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A stack of `budget` bytes in a directory of its own called `name`, over an upstream that holds
/// nothing, with the layout of the release before absent (the budget is not halved). The
/// directory goes with the stack: drop the stack first.
fn started(name: &str, budget: u64) -> (TestDir, Stack) {
    let dir = TestDir::under(std::env::temp_dir(), name);
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let stack = stack::start(parts(&root, budget, &legacy, &holding(&[]))).unwrap();
    (dir, stack)
}

/// Asserts that the budget of `packs-v2/` and the free floor its evictor keeps are on `/metricz`
/// as gauges (`tierstore_cache_budget_bytes`, the budget the evictor runs to, halved while the
/// layout of the release before is on disk; `tierstore_cache_free_floor_ratio`, the configured
/// percent as a share), and that the start says them and the marks on stderr, word for word.
/// Catches a node whose budget and floor are only in its configuration file, which only root
/// reads, so nobody can tell whether a full cache volume with no eviction is within them.
#[tokio::test]
async fn the_budget_and_the_free_floor_are_on_the_metrics_page_and_said_at_the_start() {
    for (legacy_file, shown) in [(false, 64 * MIB), (true, 32 * MIB)] {
        let name = format!("tsstack-marks-shown-{legacy_file}");
        let dir = TestDir::under(std::env::temp_dir(), &name);
        let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
        if legacy_file {
            std::fs::create_dir_all(legacy.join("obj/aa/bb")).unwrap();
            std::fs::write(legacy.join("obj/aa/bb/old"), b"old").unwrap();
        }
        let lines = Lines::default();
        let stack = with_default(LineLog::new(lines.clone(), Level::INFO), || {
            stack::start(parts(&root, 64 * MIB, &legacy, &holding(&[]))).unwrap()
        });
        let said: Vec<String> = (lines.all().into_iter())
            .filter(|line| line.contains("budget"))
            .collect();
        let packs = root.join("packs-v2");
        assert_eq!(
            said,
            [format!(
                "tierstore: new cache at {}: budget {shown} bytes, free floor 10 percent of the \
                 file system; past 90 percent of the budget a pass lets go of the entries nothing \
                 uses down to 80 percent; evictor: true",
                packs.display()
            )]
        );
        let front = Front::over(&format!("{name}-front"), &stack);
        let page = front.page();
        for line in [
            "# TYPE tierstore_cache_budget_bytes gauge\n".to_owned(),
            format!("\ntierstore_cache_budget_bytes {shown}\n"),
            "# TYPE tierstore_cache_free_floor_ratio gauge\n".to_owned(),
            "\ntierstore_cache_free_floor_ratio 0.1\n".to_owned(),
        ] {
            assert!(page.contains(&line), "{line} in {page}");
        }
    }
}

/// Asserts that a pass that finds the open entries nothing uses past 90 percent of the budget
/// (ten entries of one cell, 10 MiB of 11: 91 percent) removes the least recently used of them
/// until at most 80 percent is left (8 MiB of the 8.8 allowed: two removed, no cell punched), and
/// that the next pass, at 73 percent, removes nothing. Catches an evictor that runs to the budget
/// alone, which removes nothing until the volume is full, and one that, once started, does not
/// stop at the low mark.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_past_ninety_percent_lets_go_of_unused_open_entries_down_to_eighty() {
    let (_dir, stack) = started("tsstack-marks-open", 11 * MIB);
    for n in 0..10 {
        written(&stack, &format!("cas/open{n}"), 1);
    }
    let report = stack.pass().unwrap();
    assert_eq!(report.used_before, 10 * MIB);
    assert_eq!((report.entries_removed, report.used_after), (2, 8 * MIB));
    assert_eq!(report.cells_punched, 0);
    assert_eq!(stack.store().entries().len(), 8);
    let report = stack.pass().unwrap();
    assert_eq!((report.entries_removed, report.used_after), (0, 8 * MIB));
}

/// Asserts the same of closed entries (let go of, their files left on the volume): ten of one
/// cell, past 90 percent of a budget of 11 MiB by the blocks of their files, of which a pass
/// removes the oldest until at most 80 percent of the budget is left, two of them, and keeps the
/// other eight. Catches closed entries that are removed only once they take the whole budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pass_past_ninety_percent_removes_closed_entries_down_to_eighty() {
    let budget = 11 * MIB;
    let (_dir, stack) = started("tsstack-marks-closed", budget);
    let mut data: Vec<PathBuf> = Vec::new();
    for n in 0..10 {
        data.push(written(&stack, &format!("cas/closed{n}"), 1));
        assert_eq!(stack.store().let_go_unused().unwrap(), 1);
    }
    let before = stack.store().closed_bytes();
    assert!(before > budget / 10 * 9, "{before} bytes closed");
    let report = stack.pass().unwrap();
    assert_eq!((report.used_before, report.entries_removed), (0, 0));
    let after = stack.store().closed_bytes();
    assert!(after <= budget / 10 * 8, "{after} bytes closed");
    let kept = data.iter().filter(|path| path.exists()).count();
    assert_eq!(kept, 8, "{data:?}");
}

/// Asserts the start mark's edge: with a budget of 10 MiB, nine open entries of one cell (90
/// percent, at the mark and not past it) are all kept by a pass; a tenth takes the store past the
/// mark (to the budget itself), and the next pass leaves 8 MiB. Catches a start mark one cell late
/// (at the budget, where nothing is past it) or early (at 90 percent itself).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_ninety_percent_a_pass_keeps_every_entry_and_one_cell_past_it_lets_go() {
    let (_dir, stack) = started("tsstack-marks-edge", 10 * MIB);
    for n in 0..9 {
        written(&stack, &format!("cas/edge{n}"), 1);
    }
    let report = stack.pass().unwrap();
    assert_eq!((report.entries_removed, report.used_after), (0, 9 * MIB));
    written(&stack, "cas/edge9", 1);
    let report = stack.pass().unwrap();
    assert_eq!(report.used_before, 10 * MIB);
    assert_eq!((report.entries_removed, report.used_after), (2, 8 * MIB));
}

/// Asserts that the marks let go of what nothing uses and never of what is in use: with a budget
/// of 10 MiB, a held entry of 8 cells and two unheld entries of one cell (the whole budget), a
/// pass removes the two unheld entries and punches no cell of the held one; a second held entry
/// of 2 cells takes the store to the whole budget again, all of it held, and a pass punches
/// nothing (the cells of held entries go only past the budget). Catches a low mark applied to the
/// cells of entries a mount or a read holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_marks_punch_no_cell_of_a_held_entry_within_the_budget() {
    let (_dir, stack) = started("tsstack-marks-held", 10 * MIB);
    let hold = |key: &str| {
        let entry = stack.store().entry(&pack_id(key, generation(1))).unwrap();
        entry.hold(HolderId(9));
    };
    written(&stack, "cas/held", 8);
    hold("cas/held");
    written(&stack, "cas/free0", 1);
    written(&stack, "cas/free1", 1);
    let report = stack.pass().unwrap();
    assert_eq!(report.used_before, 10 * MIB);
    assert_eq!((report.entries_removed, report.cells_punched), (2, 0));
    assert_eq!(report.used_after, 8 * MIB);
    written(&stack, "cas/held2", 2);
    hold("cas/held2");
    let report = stack.pass().unwrap();
    assert_eq!(report.used_before, 10 * MIB);
    assert_eq!((report.entries_removed, report.cells_punched), (0, 0));
    assert_eq!(report.used_after, 10 * MIB);
}
