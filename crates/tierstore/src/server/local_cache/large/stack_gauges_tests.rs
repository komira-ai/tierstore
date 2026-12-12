//! The budget and the free floor of the read path's evictor ([`stack::start`]) on `/metricz` and
//! in the start's line on stderr.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use tierstore_limits::{Manager, Resource};
use tierstore_testkit::dir::TestDir;
use tracing::Level;
use tracing::subscriber::with_default;

use super::stack;
use super::stack_tests::{Front, holding, parts};
use super::testing::MIB;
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

/// Asserts that the budget of `packs-v2/` and the free floor its evictor keeps are on `/metricz`
/// as gauges (`tierstore_cache_budget_bytes`, the budget the evictor keeps it within, halved while the
/// layout of the release before is on disk; `tierstore_cache_free_floor_ratio`, the configured
/// percent as a share), and that the start says them on stderr, word for word, with the floor in
/// bytes of the volume, its size and its free bytes (the file system of the tests: 1 TiB, half
/// free).
/// Catches a node whose budget and floor are only in its configuration file, which only root
/// reads, so nobody can tell whether a full cache volume with no eviction is within them.
#[tokio::test]
async fn the_budget_and_the_free_floor_are_on_the_metrics_page_and_said_at_the_start() {
    for (legacy_file, shown) in [(false, 64 * MIB), (true, 32 * MIB)] {
        let name = format!("tsstack-gauges-shown-{legacy_file}");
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
        // The line is said by the evictor's thread, to the subscriber the start ran under.
        stack.first_take().await;
        let said: Vec<String> = (lines.all().into_iter())
            .filter(|line| line.contains("budget"))
            .collect();
        let packs = root.join("packs-v2");
        assert_eq!(
            said,
            [format!(
                "tierstore: new cache at {}: budget {shown} bytes, free floor 10 percent of the \
                 file system (109951162777 bytes of a volume of 1099511627776 bytes, \
                 549755813888 free), evictor: true",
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

/// Asserts the budget's gauges on `/metricz` of a node whose process has 64 connections to the
/// store: `tierstore_budget_ceiling_parts 64`, `tierstore_parts_in_flight 0`, and the reason
/// `steady` at 1 with every other reason at 0, on each read of the page. Catches a page that still
/// shows the reason or ceiling of a drive ladder over S3, which has none.
#[tokio::test]
async fn the_budget_gauges_show_the_connections_and_the_reason_steady() {
    let dir = TestDir::under(std::env::temp_dir(), "tsstack-gauges-steady");
    let (root, legacy) = (dir.path().join("new"), dir.path().join("cache"));
    let mut stack_parts = parts(&root, 64 * MIB, &legacy, &holding(&[]));
    stack_parts.limits = Manager::builder()
        .budget(Resource::S3Connections, 64, "test")
        .build();
    let stack = stack::start(stack_parts).unwrap();
    stack.first_take().await;
    let front = Front::over("tsstack-gauges-steady-front", &stack);
    for _ in 0..2 {
        let page = front.page();
        for line in [
            "\ntierstore_budget_ceiling_parts 64\n",
            "\ntierstore_parts_in_flight 0\n",
            "\ntierstore_budget_reason{reason=\"steady\"} 1\n",
        ] {
            assert!(page.contains(line), "{line} in {page}");
        }
        let reasons: Vec<&str> = page
            .lines()
            .filter(|line| line.starts_with("tierstore_budget_reason{"))
            .collect();
        let others: Vec<&&str> = reasons
            .iter()
            .filter(|line| !line.contains("reason=\"steady\""))
            .collect();
        assert!(!others.is_empty(), "{page}");
        assert!(others.iter().all(|line| line.ends_with(" 0")), "{others:?}");
    }
}
