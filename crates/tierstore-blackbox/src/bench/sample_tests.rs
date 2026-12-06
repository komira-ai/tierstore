//! The lines that report a pass from two samples.

use super::*;

fn probes() -> Probes {
    Probes {
        node_pid: None,
        fake_pid: None,
        metrics: "127.0.0.1:1".to_owned(),
        control: None,
        device: None,
        hz: 100,
    }
}

fn cpu(total: u64, threads: &[(u32, &str, u64)]) -> Cpu {
    Cpu {
        total,
        threads: threads
            .iter()
            .map(|(tid, name, ticks)| (*tid, ((*name).to_owned(), *ticks)))
            .collect(),
    }
}

/// Asserts the request counts read from a `stats` answer, whatever words come before them, and
/// none for an answer without any, or with a count that is no number only.
#[test]
fn the_request_counts_are_read_from_the_stats_answer() {
    let answer = "stalled=0 begun=9 requests_get=4 requests_head=2 requests_other=x requests_put";
    let counts = parse_requests(answer).unwrap();
    assert_eq!(counts.len(), 2);
    assert_eq!(counts["get"], 4);
    assert_eq!(counts["head"], 2);
    assert_eq!(parse_requests("stalled=0 begun=9"), None);
    assert_eq!(parse_requests("refused: unknown command"), None);
}

/// Asserts the CPU words: the seconds from ticks, the cores over the wall time, and `n/a` when
/// either sample could not be read.
#[test]
fn the_cpu_words_give_seconds_and_cores() {
    let (a, b) = (Some(cpu(100, &[])), Some(cpu(400, &[])));
    let words = cpu_words("node", &a, &b, &probes(), Duration::from_secs(2));
    assert_eq!(words, "node_cpu_s=3.00 node_cores=1.50");
    let words = cpu_words("node", &b, &a, &probes(), Duration::from_secs(2));
    assert_eq!(words, "node_cpu_s=0.00 node_cores=0.00");
    let words = cpu_words("fake", &None, &b, &probes(), Duration::from_secs(1));
    assert_eq!(words, "fake_cpu_s=n/a fake_cores=n/a");
    let words = cpu_words("fake", &a, &None, &probes(), Duration::from_secs(1));
    assert_eq!(words, "fake_cpu_s=n/a fake_cores=n/a");
}

/// Asserts the busiest threads: ordered by the CPU they used since the first sample, the thread
/// id breaking a tie, a thread new since the first sample counted from 0, threads that used none
/// left out, and no more than eight.
#[test]
fn the_busiest_threads_are_named_most_first_and_at_most_eight() {
    let before = cpu(0, &[(1, "main", 10), (2, "w", 5), (3, "idle", 7)]);
    let after = cpu(
        0,
        &[
            (1, "main", 10),
            (2, "w", 55),
            (3, "idle", 7),
            (4, "new", 55),
            (5, "x", 6),
            (6, "y", 6),
        ],
    );
    assert_eq!(
        top_threads(&before, &after, 100),
        ["new/4=0.55s", "w/2=0.50s", "x/5=0.06s", "y/6=0.06s"]
    );
    let many: Vec<(u32, &str, u64)> = (1..=12).map(|tid| (tid, "t", u64::from(tid))).collect();
    let top = top_threads(&Cpu::default(), &cpu(0, &many), 100);
    assert_eq!(top.len(), TOP_THREADS);
    assert_eq!(top[0], "t/12=0.12s");
}

/// Asserts the change words: the difference when both samples have the counter, `n/a` when
/// either lacks it, and the upstream's counts as `method=<change>`, a method that is new counting
/// from 0.
#[test]
fn the_change_words_give_differences_or_not_available() {
    assert_eq!(change("x", Some(3), Some(10)), "x=7");
    assert_eq!(change("x", None, Some(10)), "x=n/a");
    assert_eq!(change("x", Some(3), None), "x=n/a");
    let before: Requests = [("get".to_owned(), 5), ("head".to_owned(), 1)].into();
    let after: Requests = [
        ("get".to_owned(), 9),
        ("head".to_owned(), 1),
        ("put".to_owned(), 2),
    ]
    .into();
    assert_eq!(upstream_words(&before, &after), "get=4 head=0 put=2");
}

/// Asserts the lines of a report with every sample there: the counters' change, the upstream's,
/// the CPU of the three processes, the busiest threads, and the disk, each named with the pass.
#[test]
fn a_report_with_every_sample_has_its_five_lines() {
    let before = Sample {
        counters: Some(counters::parse("tierstore_cache_hits_total 1\n")),
        requests: parse_requests("requests_get=1 requests_head=0"),
        node: Some(cpu(100, &[(7, "tokio", 100)])),
        fake: Some(cpu(0, &[])),
        me: Some(cpu(0, &[])),
        io: Some((10, 20)),
        disk: Some(Disk {
            sectors_read: 1,
            sectors_written: 2,
            io_ms: 3,
        }),
    };
    let after = Sample {
        counters: Some(counters::parse("tierstore_cache_hits_total 17\n")),
        requests: parse_requests("requests_get=3 requests_head=2"),
        node: Some(cpu(300, &[(7, "tokio", 250), (8, "blk", 50)])),
        fake: Some(cpu(50, &[])),
        me: Some(cpu(100, &[])),
        io: Some((4106, 8212)),
        disk: Some(Disk {
            sectors_read: 11,
            sectors_written: 22,
            io_ms: 33,
        }),
    };
    let lines = report("c16", &before, &after, &probes(), Duration::from_secs(2));
    assert_eq!(
        lines,
        [
            "COUNTERS c16 tierstore_cache_hits_total=16",
            "UPSTREAM c16 get=2 head=2",
            "CPU c16 wall_s=2.000 node_cpu_s=2.00 node_cores=1.00 fake_cpu_s=0.50 fake_cores=0.25 bench_cpu_s=1.00 bench_cores=0.50",
            "THREADS c16 node tokio/7=1.50s blk/8=0.50s",
            "DISK c16 node_read_bytes=4096 node_write_bytes=8192 dev_sectors_read=10 dev_sectors_written=20 dev_io_ms=30",
        ]
    );
}

/// Asserts that a report with nothing sampled says so on every line, and that a node whose
/// threads used no CPU is idle.
#[test]
fn a_report_with_no_sample_says_unavailable() {
    let none = Sample::default();
    let lines = report("put-8m", &none, &none, &probes(), Duration::from_secs(1));
    assert_eq!(
        lines,
        [
            "COUNTERS put-8m unavailable",
            "UPSTREAM put-8m unavailable",
            "CPU put-8m wall_s=1.000 node_cpu_s=n/a node_cores=n/a fake_cpu_s=n/a fake_cores=n/a bench_cpu_s=n/a bench_cores=n/a",
            "THREADS put-8m node unavailable",
            "DISK put-8m node_read_bytes=n/a node_write_bytes=n/a dev_sectors_read=n/a dev_sectors_written=n/a dev_io_ms=n/a",
        ]
    );
    let idle = Sample {
        node: Some(cpu(5, &[(1, "t", 5)])),
        ..Sample::default()
    };
    let lines = report("x", &idle, &idle, &probes(), Duration::from_secs(1));
    assert_eq!(lines[3], "THREADS x node idle");
}

/// Asserts that the upstream's counts are named in the order of the known methods first and any
/// other method after them by name, each as its change.
#[test]
fn the_upstream_counts_name_other_methods_after_the_known_ones() {
    let before = Requests::new();
    let after: Requests = [
        ("zeta".to_owned(), 1),
        ("put".to_owned(), 2),
        ("alpha".to_owned(), 3),
        ("get".to_owned(), 4),
    ]
    .into();
    assert_eq!(
        upstream_words(&before, &after),
        "get=4 put=2 alpha=3 zeta=1"
    );
}

/// Asserts that a sample takes the node's counters from its `/metricz`, leaves the upstream's
/// request counts out when its control socket cannot be reached, and takes no CPU or disk of a
/// process or device no probe names; and that counters of an address nobody serves are none.
#[tokio::test]
async fn a_sample_takes_what_can_be_read_and_leaves_out_the_rest() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let body = "tierstore_cache_hits_total 6\n";
    let answer = format!(
        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let served = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut asked = Vec::new();
        let mut chunk = [0u8; 1024];
        while !asked.ends_with(b"\r\n\r\n") {
            let n = stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "the request ended before its head did");
            asked.extend_from_slice(&chunk[..n]);
        }
        stream.write_all(answer.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
    });
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "bench-sample");
    let probes = Probes {
        control: Some(dir.path().join("no-such.sock")),
        metrics: address,
        ..probes()
    };
    let sample = Sample::take(&probes).await;
    served.await.unwrap();
    assert_eq!(sample.counters.unwrap()["tierstore_cache_hits_total"], 6.0);
    assert_eq!(sample.requests, None);
    assert!(sample.node.is_none());
    assert!(sample.io.is_none());
    assert!(sample.fake.is_none());
    assert!(sample.disk.is_none());

    let bare = Sample::take(&Probes {
        metrics: "127.0.0.1:1".to_owned(),
        ..probes
    })
    .await;
    assert!(bare.counters.is_none());
}
