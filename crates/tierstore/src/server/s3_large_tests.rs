//! A cache node started from its file, with `[cache]` or without it, over the loopback S3 service
//! as its cold store: a GET of a large object through its S3 front goes through the read path the
//! start built (`local_cache::large::stack`), after the front's own first GET (ranged, with no
//! `If-Match`, dropped once its answer says the object is large) every part of it a ranged GET with
//! `If-Match`, and none
//! of it is kept whole in `obj/`; an object of a multipart upload shows the store's `ETag` on a
//! HEAD and a GET alike; and a start whose `packs-v2/` cannot be made is refused before it serves.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use objstore_s3::s3::fake::FakeS3;
use objstore_s3::s3::{Addressing, Credentials, S3Config, S3Store};
use objstore_s3::{BodyStream, ByteRange, Capabilities, ObjectKey, ObjectStore as _};
use tierstore_testkit::dir::TestDir;
use tokio::sync::oneshot;

use crate::server::boot_source::BootSource;
use crate::server::cache_cli::run_cache;
use crate::server::cache_cli_tests::probe;
use crate::server::cli::{Addresses, exit_status};
use crate::server::config_cache::CacheSettings;
use crate::server::local_cache::large::testing::{MIB, cache_node_file, cache_settings, object};
use crate::server::testing::{BUCKET, KEY_ID, SECRET};

/// A client of the S3 front at `addr`, signing with the key of the node's file.
fn front(addr: SocketAddr) -> S3Store {
    let config = S3Config {
        endpoint: format!("http://{addr}"),
        region: "us-east-1".to_owned(),
        bucket: BUCKET.to_owned(),
        addressing: Addressing::Auto,
        ca_pem: None,
        credentials: Credentials::new(KEY_ID, SECRET),
        capabilities: Capabilities::default(),
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(30),
        min_body_rate: None,
    };
    S3Store::new(config).unwrap()
}

/// The settings of a cache node under `dir` over `fake`, whose `[cache]` root is `root`, with a
/// boot id file of its own and no free floor, so that what is free on the machine's file system
/// does not make the evictor remove what a test reads.
fn with_cache(dir: &TestDir, fake: &FakeS3, root: &Path) -> CacheSettings {
    let table = format!("root = \"{}\"\nbudget = \"64MiB\"", root.display());
    on_own_boot(dir, &cache_node_file(dir.path(), fake.endpoint(), &table))
}

/// The settings of the cache node's file `text`, whose read path reads a boot id file under `dir`,
/// with no free floor.
fn on_own_boot(dir: &TestDir, text: &str) -> CacheSettings {
    let mut settings = cache_settings(text);
    let boot = dir.path().join("boot_id");
    std::fs::write(&boot, "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0\n").unwrap();
    settings.read_path.as_mut().unwrap().boot = BootSource::of(&boot, "false", &[]);
    settings.cache.free_floor = 0;
    settings
}

/// Asserts what the cold store saw of a large object that a front read once: the front's own GET,
/// the first of the read (ranged as the client's range is, with no `If-Match`: the object's tag is
/// not known yet), and then the engine's parts, every one a ranged GET with `If-Match` of `etag`.
fn only_the_engine_matches(reads: &[objstore_s3::s3::fake::FakeRead], etag: &str) {
    let (own, engine): (Vec<_>, Vec<_>) = reads.iter().partition(|read| read.if_match.is_none());
    assert_eq!(own.len(), 1, "{reads:?}");
    assert!(own[0].range.is_some(), "{reads:?}");
    assert!(!engine.is_empty(), "{reads:?}");
    for read in engine {
        assert_eq!(read.if_match.as_deref(), Some(etag), "{read:?}");
        assert!(read.range.is_some(), "{read:?}");
    }
}

/// Every file under `dir`, at any depth (none if it is not there).
fn files_under(dir: &Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(files_under(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// Asserts that a node started from a file whose cold store holds an object larger than its
/// `whole_fill_limit` serves a ranged GET of it through the engine: the bytes of the range, of the
/// GETs the cold store saw of the object the front's own first one ranged with no `If-Match` and
/// every other a ranged one with `If-Match` of the object's tag, no file
/// of the object in `obj/`, its pack under `packs-v2/`, and the families of the read path on
/// `/metricz`, with the bounds of its open entries and of the upstream's connections, of the one
/// endpoint, none in use once the GET is answered, and the budget of the read path (see
/// [`budget_shown`]).
#[tokio::test]
async fn s3_get_of_a_large_object_goes_through_the_engine_in_a_started_server() {
    let dir = TestDir::under(std::env::temp_dir(), "tss3large");
    let fake = FakeS3::start().await;
    let direct = fake.store(Capabilities {
        conditional_put: true,
        object_lock: false,
    });
    let key = ObjectKey::new("cas/big/object").unwrap();
    let bytes = object(3 * MIB + 11, 1);
    direct.put_new(&key, bytes.clone(), None).await.unwrap();
    let etag = direct.head(&key).await.unwrap().etag;
    // The design's example: the new cache's root is the directory of the old one.
    let root = dir.path().join("cache");
    let settings = with_cache(&dir, &fake, &root);
    let (stop, stopped) = oneshot::channel::<()>();
    let (told, bound) = oneshot::channel::<Addresses>();
    let running = run_cache(
        &settings,
        async move {
            let _ = stopped.await;
        },
        move |at| drop(told.send(at)),
    );
    let (first, len) = (MIB - 3, MIB + 10);
    let driving = async move {
        let at = bound.await.unwrap();
        let asked = ByteRange::new(first, len).unwrap();
        let got: Bytes = front(at.s3).get_range(&key, asked).await.unwrap();
        let (_, page) = probe(at.s3, "/metricz").await;
        let _ = stop.send(());
        (got, page)
    };
    let (ran, (got, page)) = tokio::join!(running, driving);
    ran.unwrap();
    let start = usize::try_from(first).unwrap();
    let end = start + usize::try_from(len).unwrap();
    assert_eq!(got, bytes.slice(start..end));
    let reads: Vec<_> = fake
        .reads()
        .into_iter()
        .filter(|read| read.key == "cas/big/object")
        .collect();
    only_the_engine_matches(&reads, &etag);
    budget_shown(&page, reads.iter().filter(|r| r.if_match.is_some()).count());
    assert_eq!(
        files_under(&root.join("obj")),
        Vec::<std::path::PathBuf>::new()
    );
    let packs = files_under(&root.join("packs-v2"));
    let pack = packs
        .iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "pack"))
        .count();
    assert_eq!(pack, 1, "{packs:?}");
    assert!(
        page.contains("# TYPE tierstore_gets_total counter\n"),
        "{page}"
    );
    assert_eq!(
        page.matches("# TYPE tierstore_build_info ").count(),
        1,
        "{page}"
    );
    let limit = format!(
        "tierstore_cache_entries_open_limit {}\n",
        crate::server::local_cache::large::stack::OPEN_MOST
    );
    assert!(page.contains(&limit), "{page}");
    assert!(
        page.contains("tierstore_upstream_connections_limit 64\n"),
        "{page}"
    );
    let in_use = format!(
        "tierstore_upstream_connections_in_use{{endpoint=\"{}\"}} 0\n",
        fake.endpoint()
    );
    assert!(page.contains(&in_use), "{page}");
    assert_eq!(
        page.matches("tierstore_upstream_connections_in_use{")
            .count(),
        1,
        "{page}"
    );
}

/// Asserts that the page shows the budget of the read path: its one device, the store
/// (`hot-0`), at its 8 permits and out of a decrease after a read too short for a controller
/// window, the ceiling's ladder at none, and each part's wait for its permits counted, at least
/// the one part that served the read and at most one for each part's GET the store saw
/// (`engine_gets`, counted after the page was read).
fn budget_shown(page: &str, engine_gets: usize) {
    assert_eq!(
        sample(page, "tierstore_drive_permits{drive=\"hot-0\"}"),
        8,
        "{page}"
    );
    let decrease = "tierstore_drive_decrease_state{drive=\"hot-0\"}";
    assert_eq!(sample(page, decrease), 0, "{page}");
    assert_eq!(sample(page, "tierstore_budget_ladder_step"), 0, "{page}");
    let waits: u64 = page
        .lines()
        .filter(|line| line.starts_with("tierstore_part_permit_wait_seconds_count{"))
        .map(|line| line.rsplit(' ').next().unwrap().parse::<u64>().unwrap())
        .sum();
    let most = u64::try_from(engine_gets).unwrap();
    assert!((1..=most).contains(&waits), "{waits} of {most}: {page}");
}

/// The value of the sample `series` (its name and labels) on the page `page`.
fn sample(page: &str, series: &str) -> u64 {
    let line = page.lines().find(|line| {
        line.strip_prefix(series)
            .is_some_and(|rest| rest.starts_with(' '))
    });
    let value = line.and_then(|line| line.rsplit(' ').next());
    value
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{series}: {page}"))
}

/// Asserts that a node started from its file charges the entries of its read path on the
/// process's resource manager, the one whose budgets its `/metricz` shows: after a large GET, the
/// page's descriptor budget is that manager's, and the descriptors it shows held are at least
/// [`FDS_PER_ENTRY`](tierstore_entry::inproc::FDS_PER_ENTRY) for each entry it shows open (exactly
/// that in a process of its own, as the test runner gives each test; the manager is the process's,
/// which another test in the same process may charge too), under one family of held. Catches a
/// read path whose store charges a manager no gauge of the page shows, and a family shown twice.
#[tokio::test]
async fn large_stack_starts_with_the_real_descriptor_budget() {
    let dir = TestDir::under(std::env::temp_dir(), "tss3large-limits");
    let fake = FakeS3::start().await;
    let direct = fake.store(Capabilities {
        conditional_put: true,
        object_lock: false,
    });
    let key = ObjectKey::new("cas/big/charged").unwrap();
    let bytes = object(3 * MIB, 4);
    direct.put_new(&key, bytes.clone(), None).await.unwrap();
    let root = dir.path().join("cache");
    let settings = with_cache(&dir, &fake, &root);
    let (stop, stopped) = oneshot::channel::<()>();
    let (told, bound) = oneshot::channel::<Addresses>();
    let running = run_cache(
        &settings,
        async move {
            let _ = stopped.await;
        },
        move |at| drop(told.send(at)),
    );
    let driving = async move {
        let at = bound.await.unwrap();
        let asked = ByteRange::new(0, 3 * MIB).unwrap();
        let got: Bytes = front(at.s3).get_range(&key, asked).await.unwrap();
        let (_, page) = probe(at.s3, "/metricz").await;
        let _ = stop.send(());
        (got, page)
    };
    let (ran, (got, page)) = tokio::join!(running, driving);
    ran.unwrap();
    assert_eq!(got, bytes);
    let manager = crate::server::runtime::limits::manager();
    let budget = manager.row(tierstore_limits::Resource::Descriptors).budget;
    let series = "tierstore_resource_budget{resource=\"descriptors\"}";
    assert_eq!(sample(&page, series), budget, "{page}");
    let open = sample(&page, "tierstore_cache_entries_open");
    assert!(open >= 1, "{page}");
    let families = page.matches("# TYPE tierstore_resource_held gauge").count();
    assert_eq!(families, 1, "one family of held, the process's: {page}");
    let held = sample(&page, "tierstore_resource_held{resource=\"descriptors\"}");
    assert!(
        held >= tierstore_entry::inproc::FDS_PER_ENTRY * open,
        "{page}"
    );
}

/// Asserts that a node whose file has no `[cache]` serves the same GET through the read path of
/// its local cache: of the reads the cold store saw of the object, the front's own first one is
/// ranged with no `If-Match` and every other a ranged one with `If-Match` of its tag, nothing of it in `obj/`, and its pack under `packs-v2/` of `local_cache.path`.
#[tokio::test]
async fn a_file_without_a_cache_table_serves_through_the_local_caches_read_path() {
    let dir = TestDir::under(std::env::temp_dir(), "tss3large-none");
    let fake = FakeS3::start().await;
    let direct = fake.store(Capabilities::default());
    let key = ObjectKey::new("cas/big/plain").unwrap();
    let bytes = object(3 * MIB, 2);
    direct.put_new(&key, bytes.clone(), None).await.unwrap();
    let etag = direct.head(&key).await.unwrap().etag;
    let settings = on_own_boot(&dir, &cache_node_file(dir.path(), fake.endpoint(), ""));
    let cache = settings.cache.path.clone();
    assert_eq!(cache, dir.path().join("cache"));
    let (stop, stopped) = oneshot::channel::<()>();
    let (told, bound) = oneshot::channel::<Addresses>();
    let running = run_cache(
        &settings,
        async move {
            let _ = stopped.await;
        },
        move |at| drop(told.send(at)),
    );
    let driving = async move {
        let at = bound.await.unwrap();
        let asked = ByteRange::new(0, 10).unwrap();
        let got: Bytes = front(at.s3).get_range(&key, asked).await.unwrap();
        let _ = stop.send(());
        got
    };
    let (ran, got) = tokio::join!(running, driving);
    ran.unwrap();
    assert_eq!(got, bytes.slice(0..10));
    let reads: Vec<_> = fake
        .reads()
        .into_iter()
        .filter(|read| read.key == "cas/big/plain")
        .collect();
    only_the_engine_matches(&reads, &etag);
    assert_eq!(
        files_under(&cache.join("obj")),
        Vec::<std::path::PathBuf>::new()
    );
    let packs = files_under(&cache.join("packs-v2"));
    let pack = packs
        .iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "pack"))
        .count();
    assert_eq!(pack, 1, "{packs:?}");
}

/// Asserts that an object a multipart upload made (its `ETag` is `<hex>-<parts>`, which no
/// generation spells) shows one `ETag` through the S3 front of a node with `[cache]`: a HEAD and a
/// ranged GET served through the engine both show the store's tag without its quotes, so a GET
/// whose `If-Match` is the tag of the HEAD is answered with the bytes of the range, and of the reads
/// the cold store saw of the object the front's own first was ranged with no `If-Match` and every
/// other a ranged one with `If-Match` of the store's tag.
#[tokio::test]
async fn a_head_and_a_get_of_a_multipart_object_show_the_stores_etag() {
    let dir = TestDir::under(std::env::temp_dir(), "tss3large-multi");
    let fake = FakeS3::start().await;
    fake.set_min_part_bytes(1);
    let direct = fake.store(Capabilities::default());
    let key = ObjectKey::new("cas/big/multi").unwrap();
    let bytes = object(3 * MIB + 11, 3);
    let id = direct.create_multipart(&key).await.unwrap();
    let cut = usize::try_from(2 * MIB).unwrap();
    let mut done = Vec::new();
    for (number, piece) in [(1, bytes.slice(..cut)), (2, bytes.slice(cut..))] {
        let len = u64::try_from(piece.len()).unwrap();
        let body: BodyStream = futures::stream::once(async move { Ok(piece) }).boxed();
        let tag = direct
            .upload_part_stream(&key, &id, number, len, body)
            .await;
        done.push((number, tag.unwrap()));
    }
    direct.complete_multipart(&key, &id, &done).await.unwrap();
    let etag = direct.head(&key).await.unwrap().etag;
    let stores = etag.trim_matches('"').to_owned();
    assert!(stores.ends_with("-2"), "{etag}");
    let settings = with_cache(&dir, &fake, &dir.path().join("cache"));
    let (stop, stopped) = oneshot::channel::<()>();
    let (told, bound) = oneshot::channel::<Addresses>();
    let running = run_cache(
        &settings,
        async move {
            let _ = stopped.await;
        },
        move |at| drop(told.send(at)),
    );
    let (first, len) = (MIB - 3, MIB + 10);
    let wanted = key.clone();
    let driving = async move {
        let at = bound.await.unwrap();
        let client = front(at.s3);
        let headed = client.head(&wanted).await.unwrap().etag;
        let asked = ByteRange::new(first, len).unwrap();
        let read = client.get_stream_if_match(&wanted, asked, &headed).await;
        let read = read.unwrap();
        let mut got = Vec::new();
        let mut body = read.body;
        while let Some(piece) = body.next().await {
            got.extend_from_slice(&piece.unwrap());
        }
        let _ = stop.send(());
        (headed, read.etag, got)
    };
    let (ran, (headed, answered, got)) = tokio::join!(running, driving);
    ran.unwrap();
    assert_eq!(headed.trim_matches('"'), stores);
    assert_eq!(
        answered.as_deref().map(|tag| tag.trim_matches('"')),
        Some(stores.as_str())
    );
    let start = usize::try_from(first).unwrap();
    let end = start + usize::try_from(len).unwrap();
    assert_eq!(got, bytes.slice(start..end).to_vec());
    let reads: Vec<_> = fake
        .reads()
        .into_iter()
        .filter(|read| read.key == "cas/big/multi")
        .collect();
    only_the_engine_matches(&reads, &etag);
}

/// Asserts that a node whose `cache.root` is a file is refused at its start with exit status 2,
/// naming `cache.root`, before it serves: it binds nothing and makes no `packs-v2/`.
#[tokio::test]
async fn a_start_whose_packs_v2_cannot_be_made_is_refused_before_it_serves() {
    let dir = TestDir::under(std::env::temp_dir(), "tss3large-badroot");
    let fake = FakeS3::start().await;
    let root = dir.path().join("file");
    std::fs::write(&root, b"not a directory").unwrap();
    let settings = with_cache(&dir, &fake, &root);
    let ran = run_cache(&settings, std::future::pending(), |_| {
        panic!("the node served")
    })
    .await;
    let why = ran.err().unwrap();
    assert_eq!(exit_status(&why), 2);
    assert_eq!(
        why.to_string(),
        format!(
            "cache.root: {}/packs-v2 cannot be made: {} is not a directory",
            root.display(),
            root.display()
        )
    );
}
