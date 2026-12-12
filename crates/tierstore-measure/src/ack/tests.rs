use super::*;
use crate::clock::StepClock;
use clap::Parser as _;
use objstore_s3::ObjectStore as _;
use objstore_s3::s3::fake::FakeS3;
use tierstore_testkit::dir::TestDir;

#[derive(clap::Parser)]
struct Wrap {
    #[command(flatten)]
    ack: Args,
}

/// The flags of the verb with `extra` after the two required ones.
fn args(extra: &[&str]) -> Args {
    let mut argv = vec!["ack", "--out", "o", "--scratch", "s"];
    argv.extend_from_slice(extra);
    Wrap::parse_from(argv).ack
}

fn clock() -> StepClock {
    StepClock::new(Duration::from_millis(1), 1_000_000)
}

fn dir(name: &str) -> TestDir {
    TestDir::under(std::env::temp_dir(), name)
}

fn cell(
    name: &'static str,
    level: AckLevel,
    create_only: bool,
    warmup: usize,
    count: usize,
) -> Cell {
    Cell {
        name,
        level,
        bytes: SMALL,
        create_only,
        warmup,
        count,
    }
}

fn row(cell: &str, create_only: bool, upstream: &str, fs: &str) -> Row {
    Row {
        cell: cell.to_string(),
        asked: "hot".to_string(),
        bytes: 4096,
        create_only,
        upstream: upstream.to_string(),
        fs: fs.to_string(),
        answered: BTreeMap::new(),
        lat: None,
        flush_ms: 0.0,
    }
}

#[test]
fn flags_default_to_the_counts_of_the_design_and_a_directory_upstream() {
    let a = args(&[]);
    assert_eq!(
        (a.count, a.warmup, a.large_count, a.large_warmup),
        (300, 30, 30, 3)
    );
    assert_eq!(a.s3_region, "us-east-1");
    assert!(matches!(a.upstream().unwrap(), Upstream::Dir));
}

#[test]
fn cells_are_the_five_rows_of_the_design_with_the_counts_of_the_flags() {
    let a = args(&[
        "--count",
        "7",
        "--warmup",
        "2",
        "--large-count",
        "5",
        "--large-warmup",
        "1",
    ]);
    let got: Vec<_> = cells(&a)
        .into_iter()
        .map(|c| {
            (
                c.name,
                c.level.as_str(),
                c.bytes,
                c.create_only,
                c.warmup,
                c.count,
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("page-4k", "page", 4096, false, 2, 7),
            ("disk-4k", "disk", 4096, false, 2, 7),
            ("hot-4k", "hot", 4096, false, 2, 7),
            ("disk-8m-create", "disk", 8 << 20, true, 1, 5),
            ("hot-8m-create", "hot", 8 << 20, true, 1, 5),
        ]
    );
}

#[test]
fn table_has_a_row_per_cell_with_the_answered_levels_and_blanks_for_no_samples() {
    let mut measured = row("hot-4k", false, "dir", "ext4");
    measured.answered = BTreeMap::from([("page".to_string(), 298), ("hot".to_string(), 2)]);
    measured.lat = Some(Summary {
        n: 300,
        mean: 1.5,
        p50: 1.25,
        p99: 3.0,
        max: 4.0,
    });
    measured.flush_ms = 12.5;
    let mut empty = row("hot-8m-create", true, "s3", "xfs");
    empty.bytes = 8 << 20;
    let tables = tables(&[measured, empty]);
    assert_eq!(tables.len(), 1);
    let want = format!(
        "### Put latency by level, one put in flight (ms)\n\n\
         | cell | asked | bytes | mode | upstream | fs | answered | n | p50 | p99 | mean | max | flush ms |\n\
         |{}\n\
         | hot-4k | hot | 4096 | plain | dir | ext4 | hot 2, page 298 | 300 | 1.250 | 3.000 | 1.500 | 4.000 | 12.500 |\n\
         | hot-8m-create | hot | 8388608 | create-only | s3 | xfs |  | 0 |  |  |  |  | 0.000 |\n",
        "---|".repeat(13)
    );
    assert_eq!(tables[0].markdown(), want);
}

#[test]
fn file_systems_are_named_by_their_statfs_type_and_others_in_hex() {
    for (f_type, name) in [
        (0xEF53_i64, "ext4"),
        (0x5846_5342, "xfs"),
        (0x9123_683E, "btrfs"),
        (0x0102_1994, "tmpfs"),
        (0x794C_7630, "overlay"),
        (0x1234, "0x1234"),
    ] {
        assert_eq!(fs_name(f_type), name);
    }
    assert_eq!(fs_name(0xEF53_i32), "ext4");
}

#[test]
fn the_file_system_of_a_directory_is_named_and_of_a_missing_path_is_unknown() {
    let d = dir("ack-fs");
    assert!(!fs_of(d.path()).starts_with("unknown"));
    let gone = fs_of(&d.path().join("gone"));
    assert!(gone.starts_with("unknown ("), "{gone}");
}

#[test]
fn a_duration_is_milliseconds() {
    assert!((millis(Duration::from_micros(1500)) - 1.5).abs() < 1e-12);
}

#[test]
fn credentials_are_read_with_spaces_quotes_and_a_section_header() {
    let d = dir("ack-creds");
    let f = d.path().join("credentials");
    std::fs::write(
        &f,
        "[default]\n  aws_access_key_id=AKID\naws_secret_access_key =  \"s3cr3t\"  \naws_session_token = t\n",
    )
    .unwrap();
    assert_eq!(
        format!("{:?}", credentials(&f).unwrap()),
        "Credentials { access_key_id: \"AKID\", secret_access_key: \"<redacted>\" }"
    );
    std::fs::write(
        &f,
        "aws_access_key_id = 'QUOTED'\naws_secret_access_key = x\n",
    )
    .unwrap();
    assert_eq!(
        format!("{:?}", credentials(&f).unwrap()),
        "Credentials { access_key_id: \"QUOTED\", secret_access_key: \"<redacted>\" }"
    );
}

#[test]
fn credentials_without_either_line_or_a_file_are_refused() {
    let d = dir("ack-creds");
    let f = d.path().join("credentials");
    let want = format!(
        "{} has no aws_access_key_id and aws_secret_access_key",
        f.display()
    );
    for text in [
        "aws_access_key_id = a\n",
        "aws_secret_access_key = b\n",
        "aws_access_key_id_x = a\naws_secret_access_key_x = b\n",
    ] {
        std::fs::write(&f, text).unwrap();
        assert_eq!(credentials(&f).unwrap_err().to_string(), want, "{text}");
    }
    let gone = d.path().join("gone");
    assert_eq!(
        credentials(&gone).unwrap_err().to_string(),
        format!(
            "read {}: No such file or directory (os error 2)",
            gone.display()
        )
    );
}

#[test]
fn s3_flags_given_in_part_name_what_is_missing() {
    let want =
        "an S3 upstream takes --s3-endpoint, --s3-bucket and --credentials together; missing ";
    assert_eq!(
        args(&["--s3-endpoint", "http://x"])
            .upstream()
            .unwrap_err()
            .to_string(),
        format!("{want}--s3-bucket, --credentials")
    );
    assert_eq!(
        args(&["--s3-bucket", "bkt", "--credentials", "c"])
            .upstream()
            .unwrap_err()
            .to_string(),
        format!("{want}--s3-endpoint")
    );
}

#[test]
fn s3_flags_with_an_unreadable_credentials_file_are_refused_by_name() {
    let d = dir("ack-creds");
    let gone = d.path().join("gone");
    let a = args(&[
        "--s3-endpoint",
        "http://x",
        "--s3-bucket",
        "bkt",
        "--credentials",
        gone.to_str().unwrap(),
    ]);
    assert_eq!(
        a.upstream().unwrap_err().to_string(),
        format!(
            "read {}: No such file or directory (os error 2)",
            gone.display()
        )
    );
}

#[test]
fn upstreams_are_named_dir_and_s3() {
    let c = s3_config(
        &format!("http://{}", tierstore_testkit::port::dead_addr()),
        "bkt",
        "eu-west-1",
        Credentials::new("a", "b"),
    );
    assert_eq!(c.region, "eu-west-1");
    assert_eq!(c.bucket, "bkt");
    assert_eq!(Upstream::Dir.name(), "dir");
    assert_eq!(Upstream::S3(c).name(), "s3");
}

#[test]
fn a_directory_run_counts_every_answer_times_each_put_by_the_clock_and_removes_its_files() {
    let d = dir("ack-run");
    let cells = [
        cell("page-4k", AckLevel::Page, false, 1, 2),
        cell("disk-create", AckLevel::Disk, true, 1, 0),
    ];
    let rows = run(&cells, Upstream::Dir, d.path(), &clock()).unwrap();
    let fs = rows[0].fs.clone();
    assert!(!fs.is_empty());
    let mut page = row("page-4k", false, "dir", &fs);
    page.asked = "page".to_string();
    page.answered = BTreeMap::from([("page".to_string(), 3)]);
    page.lat = Some(Summary {
        n: 2,
        mean: 1.0,
        p50: 1.0,
        p99: 1.0,
        max: 1.0,
    });
    page.flush_ms = 1.0;
    let mut disk = row("disk-create", true, "dir", &fs);
    disk.asked = "disk".to_string();
    disk.answered = BTreeMap::from([("disk".to_string(), 1)]);
    disk.flush_ms = 1.0;
    assert_eq!(rows, vec![page, disk]);
    assert!(!d.path().join("ack-run").exists());
}

#[test]
fn an_s3_run_signs_with_the_credentials_file_and_copies_every_put_upstream() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let fake = rt.block_on(FakeS3::start());
    fake.require_credentials("AKID", "s3cr3t");
    let d = dir("ack-s3");
    let creds = d.path().join("credentials");
    std::fs::write(
        &creds,
        "[default]\naws_access_key_id = \"AKID\"\naws_secret_access_key = 's3cr3t'\n",
    )
    .unwrap();
    let mut a = args(&[
        "--count",
        "1",
        "--warmup",
        "0",
        "--large-count",
        "0",
        "--large-warmup",
        "0",
        "--s3-endpoint",
        fake.endpoint(),
        "--s3-bucket",
        "tierstore-fake",
        "--credentials",
        creds.to_str().unwrap(),
    ]);
    a.scratch = d.path().join("scratch");
    let rows = verb(&a, &clock()).unwrap();
    let names: Vec<_> = rows
        .iter()
        .map(|r| {
            (
                r.cell.as_str(),
                r.upstream.as_str(),
                r.answered.clone(),
                r.lat.is_some(),
            )
        })
        .collect();
    let one = |level: &str| BTreeMap::from([(level.to_string(), 1)]);
    assert_eq!(
        names,
        vec![
            ("page-4k", "s3", one("page"), true),
            ("disk-4k", "s3", one("disk"), true),
            ("hot-4k", "s3", one("hot"), true),
            ("disk-8m-create", "s3", BTreeMap::new(), false),
            ("hot-8m-create", "s3", BTreeMap::new(), false),
        ]
    );
    assert_eq!(
        fake.keys(),
        vec!["wb/disk-4k/0", "wb/hot-4k/0", "wb/page-4k/0"]
    );
    assert!(!a.scratch.join("ack-run").exists());
}

#[test]
fn a_put_the_upstream_refuses_fails_the_run_with_the_answer_and_removes_the_files() {
    let d = dir("ack-dead");
    let endpoint = format!("http://{}", tierstore_testkit::port::dead_addr());
    let mut config = s3_config(
        &endpoint,
        "tierstore-fake",
        "us-east-1",
        Credentials::new("k", "s"),
    );
    config.connect_timeout = Duration::from_secs(1);
    config.request_timeout = Duration::from_secs(2);
    let cells = [cell("hot-4k", AckLevel::Hot, false, 0, 1)];
    let err = run(&cells, Upstream::S3(config), d.path(), &clock()).unwrap_err();
    assert!(
        matches!(&err, Error::Net(m) if m.starts_with("/bench/wb/hot-4k/0 was answered ")),
        "{err}"
    );
    assert!(!d.path().join("ack-run").exists());
}

#[test]
fn an_s3_endpoint_that_is_no_url_fails_the_run_before_any_put() {
    let d = dir("ack-endpoint");
    let config = s3_config(
        "nope",
        "tierstore-fake",
        "us-east-1",
        Credentials::new("k", "s"),
    );
    let err = run(&[], Upstream::S3(config), d.path(), &clock()).unwrap_err();
    assert!(
        matches!(&err, Error::Net(m) if m.starts_with("endpoint \"nope\": ")),
        "{err}"
    );
}

#[test]
fn a_scratch_directory_that_is_a_file_fails_the_run_at_the_directory_upstream() {
    let d = dir("ack-file");
    let file = d.path().join("file");
    std::fs::write(&file, "x").unwrap();
    let err = run(&[], Upstream::Dir, &file, &clock()).unwrap_err();
    assert!(matches!(err, Error::Net(_)), "{err}");
}

#[test]
fn a_node_directory_that_cannot_be_made_fails_the_run_naming_the_cache_and_removes_the_files() {
    let d = dir("ack-node");
    let work = d.path().join("ack-run");
    std::fs::create_dir_all(&work).unwrap();
    let node = work.join("node");
    std::fs::write(&node, "x").unwrap();
    let err = run(&[], Upstream::Dir, d.path(), &clock()).unwrap_err();
    assert!(
        matches!(&err, Error::Net(m) if m.starts_with(&format!("the cache in {}", node.join("cache").display()))),
        "{err}"
    );
    assert!(!work.exists());
}

#[test]
fn a_cell_whose_key_is_no_request_fails_the_run_naming_it() {
    let d = dir("ack-no-request");
    let cells = [cell("a b", AckLevel::Page, false, 0, 1)];
    let err = run(&cells, Upstream::Dir, d.path(), &clock()).unwrap_err();
    // The signer's own text after "not a request: " is the text of the `http` crate's error for a
    // space in a uri; it is not pinned here, only that the message goes on past the prefix.
    let prefix = "a put of /bench/wb/a b/0 is no request: not a request: ";
    let message = err.to_string();
    assert!(message.starts_with(prefix), "{message}");
    assert!(message.len() > prefix.len(), "{message}");
    assert!(!d.path().join("ack-run").exists());
}

#[test]
fn a_cell_whose_flush_gives_up_fails_the_run_naming_the_flush() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let fake = rt.block_on(FakeS3::start());
    // The key of the cell's one put already holds other bytes upstream, so the copier keeps the
    // create-only record as a conflict and the flush is answered 503 at once.
    let store = fake.store(objstore_s3::Capabilities::default());
    rt.block_on(store.put_new(
        &objstore_s3::ObjectKey::new("wb/kept/0").unwrap(),
        bytes::Bytes::from_static(b"other bytes"),
        None,
    ))
    .unwrap();
    let d = dir("ack-kept");
    let config = s3_config(
        fake.endpoint(),
        "tierstore-fake",
        "us-east-1",
        Credentials::new("k", "s"),
    );
    let kept = Cell {
        name: "kept",
        level: AckLevel::Disk,
        bytes: 16,
        create_only: true,
        warmup: 0,
        count: 1,
    };
    let err = run(&[kept], Upstream::S3(config), d.path(), &clock()).unwrap_err();
    let message = err.to_string();
    let prefix = "/_tierstore/v1/flush was answered 503: ";
    assert!(message.starts_with(prefix), "{message}");
    assert!(
        message[prefix.len()..].contains(r#""kept":["wb/kept/0"]"#),
        "{message}"
    );
    assert_eq!(fake.keys(), vec!["wb/kept/0"]);
    assert!(!d.path().join("ack-run").exists());
}
