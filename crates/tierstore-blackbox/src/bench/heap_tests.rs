//! The heap pass against loopback S3 services of `objstore-s3` standing for the node and the
//! upstream, a `/metricz` that answers what a test scripts, and a clock of the test's that moves
//! only when the pass rests.

use std::sync::Mutex;

use objstore_s3::Capabilities;
use objstore_s3::s3::fake::FakeS3;

use super::*;

fn store_of(fake: &FakeS3) -> Arc<S3Store> {
    Arc::new(fake.store(Capabilities {
        conditional_put: false,
        object_lock: false,
    }))
}

/// Four objects of 300,000 bytes: the plan of a test.
fn plan() -> Plan {
    Plan {
        put_count: 0,
        miss_count: 0,
        objects: 4,
        readers: 1,
        hit_rounds: 0,
        object_bytes: 300_000,
    }
}

fn targets(fake: &FakeS3) -> Targets {
    Targets {
        node: store_of(fake),
        direct: store_of(fake),
        plan: plan(),
        cache: std::path::PathBuf::new(),
    }
}

fn probes(metrics: String, node_pid: Option<u32>) -> Probes {
    Probes {
        node_pid,
        fake_pid: None,
        metrics,
        control: None,
        device: None,
        hz: 100,
    }
}

/// A clock whose time moves only when the pass rests (`pause`): a wave takes none of it, and a
/// pause is returned at once. It keeps the pauses asked for. Its `tick` is returned after the
/// task yielded once, or never (`silent`: a wave is then sampled by no tick).
struct Manual {
    now: Mutex<Duration>,
    pauses: Mutex<Vec<Duration>>,
    ticks: bool,
}

impl Manual {
    fn new() -> Self {
        Self {
            now: Mutex::new(Duration::ZERO),
            pauses: Mutex::new(Vec::new()),
            ticks: true,
        }
    }

    fn silent() -> Self {
        Self {
            ticks: false,
            ..Self::new()
        }
    }

    fn pauses(&self) -> Vec<Duration> {
        self.pauses.lock().unwrap().clone()
    }
}

impl Clock for Manual {
    fn elapsed(&self) -> Duration {
        *self.now.lock().unwrap()
    }

    async fn tick(&self, _span: Duration) {
        if self.ticks {
            tokio::task::yield_now().await;
        } else {
            std::future::pending::<()>().await;
        }
    }

    async fn pause(&self, span: Duration) {
        *self.now.lock().unwrap() += span;
        self.pauses.lock().unwrap().push(span);
        tokio::task::yield_now().await;
    }
}

/// Serves `/metricz` on a loopback port of the system's choosing: the `n`th request is answered
/// with the `n`th of `bodies` (200), the last one again after them. The address.
async fn serve_metrics(bodies: Vec<&'static str>) -> String {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let mut asked = 0;
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut chunk = [0u8; 1024];
            while !head.ends_with(b"\r\n\r\n") {
                let n = stream.read(&mut chunk).await.unwrap();
                assert!(n > 0, "the request ended before its head did");
                head.extend_from_slice(&chunk[..n]);
            }
            let body = bodies[asked.min(bodies.len() - 1)];
            asked += 1;
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        }
    });
    address
}

/// Serves `/metricz` once, with `body` (200), and then no more: the listener is gone before the
/// answer is sent, so a second request is refused. The address, and the lent port it is on, which
/// the caller keeps until it has made its second request so that no other test can take the
/// number meanwhile.
async fn serve_metrics_once(body: &'static str) -> (String, tierstore_testkit::port::Lent) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let lent = tierstore_testkit::port::Lent::new();
    let listener = tokio::net::TcpListener::bind(lent.addr()).await.unwrap();
    let address = lent.addr().to_string();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        drop(listener);
        let mut head = Vec::new();
        let mut chunk = [0u8; 1024];
        while !head.ends_with(b"\r\n\r\n") {
            let n = stream.read(&mut chunk).await.unwrap();
            assert!(n > 0, "the request ended before its head did");
            head.extend_from_slice(&chunk[..n]);
        }
        let answer = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(answer.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
    });
    (address, lent)
}

/// A report whose flush fails when the line just written has `word` in it (the report writes and
/// flushes each line in turn), and which keeps what it was given.
struct FailsAt {
    word: &'static str,
    written: Vec<u8>,
}

impl std::io::Write for FailsAt {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.written.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let written = String::from_utf8_lossy(&self.written);
        let last = written.lines().last().unwrap_or_default();
        if last.contains(self.word) {
            Err(std::io::Error::other("full"))
        } else {
            Ok(())
        }
    }
}

fn lines_of(out: Vec<u8>) -> Vec<String> {
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The word `name=<value>` of a line, its value.
fn word<'a>(line: &'a str, name: &str) -> &'a str {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix(name)?.strip_prefix('='))
        .unwrap()
}

fn rss_of(line: &str) -> u64 {
    word(line, "rss_anon_kib").parse().unwrap()
}

const HITS_0: &str = "tierstore_cache_hits_total 0\ntierstore_cache_misses_total 0\n";

fn reading(wave: u32, phase: Phase, rss_anon_kib: Option<u64>) -> Reading {
    Reading {
        wave,
        phase,
        status: rss_anon_kib.map(|kib| Status {
            rss_anon_kib: kib,
            vm_rss_kib: kib + 1,
            vm_hwm_kib: kib + 2,
            threads: 3,
        }),
    }
}

/// Asserts a whole run over a cache that is warm on the second read of every object (the first
/// had four misses): the one pause of the wait and the pauses of the rest, the baseline sample first at 0.0 s, one wave of
/// the first count of the cycle with the reads it made, samples while it ran and one when it
/// ended (all at 0.0 s: a wave takes none of the test's time), a sample at each 30 s of the 100 s
/// rest and at its end, a summary that is what those samples say, and `DONE`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_waits_for_a_warm_cache_replays_one_wave_and_summarizes_its_samples() {
    let fake = FakeS3::start().await;
    let metrics = serve_metrics(vec![
        HITS_0,
        "tierstore_cache_hits_total 0\ntierstore_cache_misses_total 4\n",
        "tierstore_cache_hits_total{tier=\"local\"} 4\ntierstore_cache_misses_total 4\n",
    ])
    .await;
    let heap = Heap {
        minutes: 1,
        idle: Duration::from_secs(100),
        sample: Duration::from_secs(30),
        readers: vec![3, 2],
    };
    let clock = Manual::new();
    let mut out = Vec::new();
    run_heap(
        &targets(&fake),
        &probes(metrics, Some(std::process::id())),
        &heap,
        &clock,
        &mut out,
    )
    .await
    .unwrap();
    let thirty = Duration::from_secs(30);
    assert_eq!(
        clock.pauses(),
        [WARM_PAUSE, thirty, thirty, thirty, Duration::from_secs(10)]
    );
    let lines = lines_of(out);
    assert!(
        lines[0].starts_with("HEAP t_s=0.0 wave=0 phase=warm rss_anon_kib="),
        "{}",
        lines[0]
    );
    let ended = lines
        .iter()
        .position(|line| line.starts_with("WAVE "))
        .unwrap();
    assert_eq!(lines[ended], "WAVE n=1 lanes=3 reads=6");
    let during = &lines[1..ended];
    assert!(!during.is_empty());
    for line in during {
        assert!(
            line.starts_with("HEAP t_s=0.0 wave=1 phase=wave "),
            "{line}"
        );
    }
    let rest = &lines[ended + 1..lines.len() - 2];
    let at: Vec<&str> = rest.iter().map(|line| word(line, "t_s")).collect();
    assert_eq!(at, ["30.0", "60.0", "90.0", "100.0"]);
    for line in rest {
        assert!(line.contains(" wave=1 phase=idle "), "{line}");
        assert!(line.contains(" threads="), "{line}");
    }
    let (first_end, idle): (u64, Vec<u64>) = (
        rss_of(&lines[ended - 1]),
        rest.iter().map(|line| rss_of(line)).collect(),
    );
    let max = lines[..lines.len() - 2]
        .iter()
        .filter(|line| line.starts_with("HEAP "))
        .map(|line| rss_of(line))
        .max()
        .unwrap();
    assert_eq!(
        lines[lines.len() - 2],
        format!(
            "HEAPSUM first_wave_end_kib={first_end} last_idle_kib={} max_kib={max} min_idle_kib_after_first={} waves=1",
            idle[3],
            idle.iter().min().unwrap()
        )
    );
    assert_eq!(
        lines[lines.len() - 1],
        "DONE every request was answered right"
    );
}

/// Asserts that the waves take their reader counts from the cycle in turn, each followed by the
/// rest, and that a wave starts only while the minutes are not over: with 40 s of rest and one
/// minute, waves 1 and 2 start (at 0 and 40 s) and no third.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_waves_follow_the_cycle_until_the_minutes_are_over() {
    let fake = FakeS3::start().await;
    let metrics = serve_metrics(vec![
        HITS_0,
        "tierstore_cache_hits_total 4\ntierstore_cache_misses_total 0\n",
    ])
    .await;
    let heap = Heap {
        minutes: 1,
        idle: Duration::from_secs(40),
        sample: Duration::from_secs(20),
        readers: vec![2, 3],
    };
    let clock = Manual::new();
    let mut out = Vec::new();
    run_heap(
        &targets(&fake),
        &probes(metrics, Some(std::process::id())),
        &heap,
        &clock,
        &mut out,
    )
    .await
    .unwrap();
    assert!(clock.pauses().iter().all(|span| *span == heap.sample));
    let lines = lines_of(out);
    let waves: Vec<&String> = lines.iter().filter(|l| l.starts_with("WAVE ")).collect();
    assert_eq!(
        waves,
        ["WAVE n=1 lanes=2 reads=4", "WAVE n=2 lanes=3 reads=6"]
    );
    let rest: Vec<(&str, &str)> = lines
        .iter()
        .filter(|line| line.contains(" phase=idle "))
        .map(|line| (word(line, "wave"), word(line, "t_s")))
        .collect();
    assert_eq!(
        rest,
        [("1", "20.0"), ("1", "40.0"), ("2", "60.0"), ("2", "80.0")]
    );
    assert!(lines[lines.len() - 2].ends_with(" waves=2"));
}

/// Asserts the reader counts of the cycle: the `n`th wave takes the `(n - 1) mod len`th, from the
/// first again after the last, and a cycle with none (which the flags do not make) is one reader.
#[test]
fn the_cycle_of_readers_starts_again_after_its_last() {
    let heap = Heap {
        minutes: 1,
        idle: Duration::from_secs(1),
        sample: Duration::from_secs(1),
        readers: vec![64, 256, 512, 128],
    };
    let counts: Vec<usize> = (1..=6).map(|wave| heap.lanes(wave)).collect();
    assert_eq!(counts, [64, 256, 512, 128, 64, 256]);
    assert_eq!(heap.lanes(0), 64);
    let none = Heap {
        readers: Vec::new(),
        ..heap
    };
    assert_eq!(none.lanes(3), 1);
}

/// Asserts the plan line: the objects and their size from the plan and the pass's tunables, the
/// readers comma-separated.
#[test]
fn the_plan_line_names_the_objects_and_the_tunables() {
    let heap = Heap {
        minutes: 24,
        idle: Duration::from_secs(15),
        sample: Duration::from_secs(5),
        readers: vec![64, 256],
    };
    let plan = Plan {
        objects: 9,
        object_bytes: 2 << 20,
        ..plan()
    };
    assert_eq!(
        heap.plan_line(&plan),
        "PLAN pass=heap objects=9 object_mib=2 heap_minutes=24 heap_idle_secs=15 sample_secs=5 heap_readers=64,256"
    );
}

/// Asserts that with no minutes there is no wave and no rest: the baseline, a summary with no
/// reading of a wave or a rest (`n/a`) and the baseline's own as the most, and `DONE`; and that a
/// node that is not there (no process) or whose status cannot be read has `n/a` in every word of
/// its samples and the summary.
#[tokio::test]
async fn with_no_minutes_there_is_the_baseline_alone() {
    let fake = FakeS3::start().await;
    let heap = Heap {
        minutes: 0,
        idle: Duration::from_secs(15),
        sample: Duration::from_secs(5),
        readers: vec![1],
    };
    let objects = Arc::new(Vec::new());
    let mut out = Vec::new();
    replay(
        &targets(&fake),
        &objects,
        Some(std::process::id()),
        &heap,
        &Manual::new(),
        &mut out,
    )
    .await
    .unwrap();
    let lines = lines_of(out);
    assert_eq!(lines.len(), 3, "{lines:?}");
    let max = rss_of(&lines[0]);
    assert_eq!(
        lines[1],
        format!(
            "HEAPSUM first_wave_end_kib=n/a last_idle_kib=n/a max_kib={max} min_idle_kib_after_first=n/a waves=0"
        )
    );
    assert_eq!(lines[2], "DONE every request was answered right");

    for pid in [None, Some(u32::MAX)] {
        let mut out = Vec::new();
        replay(
            &targets(&fake),
            &objects,
            pid,
            &heap,
            &Manual::new(),
            &mut out,
        )
        .await
        .unwrap();
        assert_eq!(
            lines_of(out),
            [
                "HEAP t_s=0.0 wave=0 phase=warm rss_anon_kib=n/a vm_rss_kib=n/a vm_hwm_kib=n/a threads=n/a",
                "HEAPSUM first_wave_end_kib=n/a last_idle_kib=n/a max_kib=n/a min_idle_kib_after_first=n/a waves=0",
                "DONE every request was answered right",
            ]
        );
    }
}

/// Asserts the summary's arithmetic: the first wave's end is the last reading of wave 1 (not of
/// another wave), the last rest is the last reading of a rest, the most is over every reading,
/// the least rest is over every reading of a rest; and `n/a` for the words that have no reading
/// (no rest, no wave, a reading that could not be taken).
#[test]
fn the_summary_is_the_first_wave_end_the_last_rest_the_most_and_the_least_rest() {
    let readings = [
        reading(0, Phase::Warm, Some(100)),
        reading(1, Phase::Wave, Some(150)),
        reading(1, Phase::Wave, Some(300)),
        reading(1, Phase::Idle, Some(280)),
        reading(1, Phase::Idle, Some(270)),
        reading(2, Phase::Wave, Some(400)),
        reading(2, Phase::Idle, Some(260)),
        reading(2, Phase::Idle, Some(355)),
    ];
    assert_eq!(
        summary_line(&readings, 2),
        "HEAPSUM first_wave_end_kib=300 last_idle_kib=355 max_kib=400 min_idle_kib_after_first=260 waves=2"
    );
    assert_eq!(
        summary_line(&readings[..3], 1),
        "HEAPSUM first_wave_end_kib=300 last_idle_kib=n/a max_kib=300 min_idle_kib_after_first=n/a waves=1"
    );
    let unread = [
        reading(1, Phase::Wave, None),
        reading(1, Phase::Idle, Some(50)),
        reading(1, Phase::Idle, None),
    ];
    assert_eq!(
        summary_line(&unread, 1),
        "HEAPSUM first_wave_end_kib=n/a last_idle_kib=n/a max_kib=50 min_idle_kib_after_first=50 waves=1"
    );
    assert_eq!(
        summary_line(&[], 0),
        "HEAPSUM first_wave_end_kib=n/a last_idle_kib=n/a max_kib=n/a min_idle_kib_after_first=n/a waves=0"
    );
}

/// Asserts the line of a sample: the seconds since the baseline to a tenth, the wave, the phase by
/// name and the four numbers of the status, or `n/a` for each when there is none.
#[test]
fn a_sample_line_names_its_time_wave_phase_and_numbers() {
    assert_eq!(
        heap_line(
            Duration::from_millis(12_340),
            &reading(2, Phase::Idle, Some(10))
        ),
        "HEAP t_s=12.3 wave=2 phase=idle rss_anon_kib=10 vm_rss_kib=11 vm_hwm_kib=12 threads=3"
    );
    assert_eq!(
        heap_line(Duration::ZERO, &reading(0, Phase::Warm, None)),
        "HEAP t_s=0.0 wave=0 phase=warm rss_anon_kib=n/a vm_rss_kib=n/a vm_hwm_kib=n/a threads=n/a"
    );
    assert!(
        heap_line(Duration::ZERO, &reading(1, Phase::Wave, None)).contains(" wave=1 phase=wave ")
    );
}

/// Asserts that a cache that never stops missing, or never shows a hit, is waited for ten reads
/// of every object with a pause between them and then reported by what was waited for and what
/// the last read had, in full; and that a node whose `/metricz` cannot be read is reported with the
/// request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cache_that_does_not_warm_fails_the_run_naming_what_it_waited_for() {
    let fake = FakeS3::start().await;
    let metrics = serve_metrics(vec![HITS_0]).await;
    let clock = Manual::new();
    let heap = Heap {
        minutes: 1,
        idle: Duration::from_secs(1),
        sample: Duration::from_secs(1),
        readers: vec![1],
    };
    let mut out = Vec::new();
    let refused = run_heap(
        &targets(&fake),
        &probes(metrics, None),
        &heap,
        &clock,
        &mut out,
    )
    .await
    .unwrap_err();
    assert_eq!(
        refused,
        "heap: warm-up: the cache did not hold the 4 objects after 10 reads of each: the last read of them all had 0 hits and 0 misses"
    );
    assert_eq!(clock.pauses(), vec![WARM_PAUSE; WARM_TRIES as usize]);
    assert!(out.is_empty());

    let closed = tierstore_testkit::port::dead_addr().to_string();
    let refused = run_heap(
        &targets(&fake),
        &probes(closed.clone(), None),
        &heap,
        &clock,
        &mut out,
    )
    .await
    .unwrap_err();
    assert!(
        refused.starts_with(&format!("heap: warm-up: GET http://{closed}/metricz: ")),
        "{refused}"
    );
}

/// Asserts that a counter that moved after the first read is read by family whatever its labels,
/// that a series of another family whose name starts the same is not counted, and that the total
/// of no series is 0.
#[test]
fn a_family_is_totalled_across_its_labels() {
    let series = counters::parse(
        "tierstore_cache_hits_total{tier=\"a\"} 3\ntierstore_cache_hits_total{tier=\"b\"} 4\ntierstore_cache_hits_total_other 100\ntierstore_cache_misses_total 1\n",
    );
    assert_eq!(family_total(&series, HITS), 7.0);
    assert_eq!(family_total(&series, MISSES), 1.0);
    assert_eq!(family_total(&series, "tierstore_cache_fills_total"), 0.0);
}

/// Asserts that a node that cannot take the objects (an upstream that refuses the writes) fails the
/// run at the seeding, naming the key.
#[tokio::test]
async fn an_upstream_that_refuses_the_objects_fails_the_run_naming_the_key() {
    let fake = FakeS3::start().await;
    let t = targets(&fake);
    fake.require_credentials("someone-else", "with-another-secret");
    let heap = Heap {
        minutes: 0,
        idle: Duration::from_secs(1),
        sample: Duration::from_secs(1),
        readers: vec![1],
    };
    let refused = run_heap(
        &t,
        &probes(String::new(), None),
        &heap,
        &Manual::new(),
        &mut Vec::new(),
    )
    .await
    .unwrap_err();
    assert!(
        refused.starts_with("heap: PUT cas/bench/heap/0: "),
        "{refused}"
    );
}

/// Asserts that a wave in which a reader gets the wrong bytes fails the run with the wave's number
/// and the request, after the baseline and with no `WAVE` line, summary or `DONE`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wave_with_a_wrong_answer_fails_the_run_naming_the_wave_and_the_request() {
    let fake = FakeS3::start().await;
    let t = targets(&fake);
    let mut seeded = t.seed("heap", 4).await.unwrap();
    seeded[0].1 ^= 1;
    let heap = Heap {
        minutes: 1,
        idle: Duration::from_secs(1),
        sample: Duration::from_secs(1),
        readers: vec![1, 2],
    };
    let mut out = Vec::new();
    let refused = replay(&t, &Arc::new(seeded), None, &heap, &Manual::new(), &mut out)
        .await
        .unwrap_err();
    assert!(
        refused.starts_with("heap wave 1: GET cas/bench/heap/0: the byte at "),
        "{refused}"
    );
    let lines = lines_of(out);
    assert!(lines[0].starts_with("HEAP t_s=0.0 wave=0 phase=warm "));
    assert!(lines.iter().all(|line| line.starts_with("HEAP ")));
}

/// Asserts what a wave reads: each reader takes the next window of `ceil(objects / readers)`
/// objects after the one before it, from the first again after the last, so that three readers of
/// four objects read six times, one reader reads four times, two readers read four times (two
/// each, the second the last two, which a window starting at the reader's index would miss), and
/// more readers than objects (six of four) read once each; and that every object is read in each
/// case.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wave_reads_every_object_and_gives_each_reader_at_least_one() {
    for (lanes, reads) in [(3, 6), (1, 4), (6, 6), (2, 4)] {
        let fake = FakeS3::start().await;
        let t = targets(&fake);
        let objects = Arc::new(t.seed("heap", 4).await.unwrap());
        assert_eq!(
            wave(&t.node, &objects, lanes, 300_000).await.unwrap(),
            reads,
            "{lanes} readers"
        );
        let mut read: Vec<String> = fake.reads().into_iter().map(|read| read.key).collect();
        read.sort();
        read.dedup();
        let every: Vec<String> = (0..4).map(|i| format!("cas/bench/heap/{i}")).collect();
        assert_eq!(read, every, "{lanes} readers");
    }
}

/// Asserts that a node that cannot answer the first read of the wait for a warm cache (it has no
/// object) fails the run naming the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_that_cannot_answer_a_read_of_the_warm_up_fails_the_run_naming_the_request() {
    let upstream = FakeS3::start().await;
    let empty = FakeS3::start().await;
    let t = Targets {
        node: store_of(&empty),
        ..targets(&upstream)
    };
    let metrics = serve_metrics(vec![HITS_0]).await;
    let heap = Heap {
        minutes: 0,
        idle: Duration::from_secs(1),
        sample: Duration::from_secs(1),
        readers: vec![1],
    };
    let mut out = Vec::new();
    let refused = run_heap(&t, &probes(metrics, None), &heap, &Manual::new(), &mut out)
        .await
        .unwrap_err();
    assert!(
        refused.starts_with("heap: warm-up: GET cas/bench/heap/0: "),
        "{refused}"
    );
    assert!(out.is_empty());
}

/// Asserts that a node whose `/metricz` answers once and then is gone (the counters before the
/// first read were read, those after it cannot be) fails the run naming the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_metricz_that_goes_away_during_the_warm_up_fails_the_run_naming_the_request() {
    let fake = FakeS3::start().await;
    let (metrics, _lent) = serve_metrics_once(HITS_0).await;
    let heap = Heap {
        minutes: 0,
        idle: Duration::from_secs(1),
        sample: Duration::from_secs(1),
        readers: vec![1],
    };
    let refused = run_heap(
        &targets(&fake),
        &probes(metrics.clone(), None),
        &heap,
        &Manual::new(),
        &mut Vec::new(),
    )
    .await
    .unwrap_err();
    assert!(
        refused.starts_with(&format!("heap: warm-up: GET http://{metrics}/metricz: ")),
        "{refused}"
    );
}

/// Asserts that a report that cannot be written fails the run with the report's error whichever
/// line it fails at: the baseline, a sample taken while a wave runs (named with the wave), the
/// sample when a wave ends, the `WAVE` line, a sample of the rest, the summary and `DONE`; and that
/// the lines before it were written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_that_cannot_be_written_fails_the_run_at_whichever_line_it_fails_at() {
    let fake = FakeS3::start().await;
    let t = targets(&fake);
    let objects = Arc::new(t.seed("heap", 4).await.unwrap());
    let heap = Heap {
        minutes: 1,
        idle: Duration::from_secs(60),
        sample: Duration::from_secs(30),
        readers: vec![2],
    };
    // (the word the failing line has, whether the clock ticks while a wave runs, the error, the
    // lines written when it fails)
    let cases = [
        ("phase=warm", false, "the report: full", 1),
        ("phase=wave", true, "heap wave 1: the report: full", 2),
        ("phase=wave", false, "the report: full", 2),
        ("WAVE n=1", false, "the report: full", 3),
        ("phase=idle", false, "the report: full", 4),
        ("HEAPSUM", false, "the report: full", 6),
        ("DONE", false, "the report: full", 7),
    ];
    for (word, ticks, error, written) in cases {
        let clock = if ticks {
            Manual::new()
        } else {
            Manual::silent()
        };
        let mut out = FailsAt {
            word,
            written: Vec::new(),
        };
        let refused = replay(&t, &objects, None, &heap, &clock, &mut out)
            .await
            .unwrap_err();
        assert_eq!(refused, error, "{word}");
        let lines = lines_of(out.written);
        assert_eq!(lines.len(), written, "{word}: {lines:?}");
        assert!(lines.last().unwrap().contains(word), "{word}: {lines:?}");
    }
}

/// Asserts that the machine's clock can be read, waited on with and without work, and does not
/// run backwards.
#[tokio::test]
async fn the_machines_clock_waits_and_does_not_run_backwards() {
    let clock = Machine::start();
    let first = clock.elapsed();
    clock.tick(Duration::from_millis(1)).await;
    clock.pause(Duration::ZERO).await;
    assert!(first <= clock.elapsed());
}
