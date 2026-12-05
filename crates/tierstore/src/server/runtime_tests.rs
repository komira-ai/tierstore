//! The runtime a start serves on: its blocking threads are at most the cap and are counted, and
//! the cap is the `server.max_blocking_threads` of a file of each of the four shapes.

use std::sync::{Arc, Condvar, Mutex, PoisonError};

use tokio::sync::watch;

use super::serving;
use crate::blocking::{BlockingThreads, Slots};
use crate::server::config::settings_from_text;
use crate::server::config_testing::DEFAULTS;

/// Asserts that 30 blocking calls made at once, past the lanes, on the runtime of lanes of 16
/// threads run 16 at a time on 16 counted blocking threads, its workers not among them, and that
/// the 14 others run once the first end.
#[test]
fn the_serving_runtime_runs_at_most_its_cap_of_blocking_threads_and_counts_them() {
    let slots = Slots::new(BlockingThreads::new(16).unwrap());
    let runtime = serving(&slots).unwrap();
    let workers = runtime.metrics().num_workers();
    assert!(workers > 0);
    let (seen, mut watching) = watch::channel((0usize, 0usize, 0usize));
    let seen = Arc::new(seen);
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let counted = Arc::clone(&slots);
    let ended = runtime.block_on(async move {
        let calls: Vec<_> = (0..30)
            .map(|_| {
                let (seen, gate) = (Arc::clone(&seen), Arc::clone(&gate));
                tokio::task::spawn_blocking(move || {
                    seen.send_modify(|(running, peak, _)| {
                        *running += 1;
                        *peak = (*peak).max(*running);
                    });
                    let (open, opened) = &*gate;
                    let open = open.lock().unwrap_or_else(PoisonError::into_inner);
                    drop(opened.wait_while(open, |open| !*open).unwrap());
                    seen.send_modify(|(running, _, ended)| {
                        *running -= 1;
                        *ended += 1;
                    });
                })
            })
            .collect();
        watching
            .wait_for(|(running, ..)| *running == 16)
            .await
            .unwrap();
        // The 16 run on threads whose start hooks have run; a worker's hook may not have yet, which
        // the count less the workers would show as fewer threads until it does.
        while counted.blocking_threads() != 16 {
            tokio::task::yield_now().await;
        }
        let (open, opened) = &*gate;
        *open.lock().unwrap() = true;
        opened.notify_all();
        for call in calls {
            call.await.unwrap();
        }
        *watching.borrow()
    });
    assert_eq!(ended, (0, 16, 30));
    assert_eq!(slots.threads().get(), 16);
    drop(runtime);
    assert_eq!(slots.blocking_threads(), 0);
}

/// The `[server]` table of each file below, with `max_blocking_threads = {threads}`.
fn server(threads: u32) -> String {
    format!(
        "[[interface]]\ntype = \"s3\"\nparams = {{ addresses = [\"127.0.0.1:0\"] }}\n\n\
         [server]\nproxy_id = \"n1\"\nbucket = \"tier-bucket\"\naccess_key_file = \"key\"\n\
         max_blocking_threads = {threads}\n"
    )
}

const HOT: &str = "\n[hot_store]\nkind = \"memory\"\nbudget = 1000\n";
const COLD: &str = "\n[cold_store]\nkind = \"memory\"\n";
/// The cold store of a file with a local cache: a build node reads it with ranged GETs, so it is
/// an S3 store.
const COLD_S3: &str = "\n[cold_store]\nkind = \"s3\"\nbucket = \"cold\"\nendpoint = \"http://127.0.0.1:1\"\ncredentials_file = \"/etc/cold.key\"\n";
const CACHE: &str = "\n[local_cache]\npath = \"/c\"\nbudget = 1000\n\n[[policy]]\nprefix = \"cas/\"\ncache = true\n";

/// Asserts that `server.max_blocking_threads` reaches the cap of a start from a file of each of
/// the four shapes, and that a file without it has 64.
#[test]
fn the_cap_of_each_shape_of_file_is_its_max_blocking_threads() {
    let shapes = [
        (format!("{}{HOT}{COLD}", server(20)), 20),
        (format!("{}{CACHE}{COLD_S3}", server(24)), 24),
        (format!("{}{HOT}{COLD_S3}{CACHE}", server(28)), 28),
        (format!("{}{COLD}", server(32)), 32),
    ];
    let mut kinds = Vec::new();
    for (text, threads) in shapes {
        let settings = settings_from_text(&text, DEFAULTS).unwrap();
        assert_eq!(settings.blocking_threads().get(), threads, "{text}");
        kinds.push(std::mem::discriminant(&settings));
    }
    kinds.dedup();
    assert_eq!(kinds.len(), 4, "one file of each shape");
    let without = server(16).replace("max_blocking_threads = 16\n", "");
    let settings = settings_from_text(&format!("{without}{COLD}"), DEFAULTS).unwrap();
    assert_eq!(settings.blocking_threads(), BlockingThreads::DEFAULT);
}
