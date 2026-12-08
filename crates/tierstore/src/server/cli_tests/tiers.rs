//! The chunk sizes and depths of the I/O keys, as they reach the tiers the flags open.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use crate::Backend as _;
use bytes::Bytes;
use futures::StreamExt as _;
use objstore_s3::s3::fake::FakeS3;
use tierstore_testkit::dir::TestDir;

use crate::s3::CredentialSource;
use crate::server::cli::{S3Flags, dir_tier, open_tier, s3_backend};
use crate::server::config_tier::SourceSetting;
use crate::server::config_tuning::S3Client;

/// Asserts that the chunk sizes of the settings reach a `dir:<path>` tier as `open_tier` makes
/// it: an object of 2500 bytes is read as chunks of 1000, 1000 and 500 bytes by a tier whose read
/// chunk is 1000, and the copy chunk is the one given, and a tier made with the defaults reads it
/// whole.
#[tokio::test]
async fn a_dir_tier_takes_its_chunk_sizes_from_the_settings() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-tier-chunks");
    let path = dir.path().join("tier");
    let path = path.to_str().unwrap();
    let spec = format!("dir:{path}");
    let flags = S3Flags {
        endpoint: None,
        more_endpoints: &[],
        region: None,
        credentials: None,
        source: None,
        conditional_delete: None,
    };
    let body: Vec<u8> = (0..2500_u32).map(|at| (at % 251) as u8).collect();
    let timeout = Duration::from_secs(30);

    let client = S3Client {
        dir_copy_chunk: 7,
        dir_read_chunk: 1000,
        ..S3Client::default()
    };
    let tier = open_tier("--hot", &spec, &flags, timeout, &client).unwrap();
    tier.put("k", Bytes::from(body.clone())).await.unwrap();
    let mut read = tier.get_stream("k", None).await.unwrap();
    let mut sizes = Vec::new();
    while let Some(chunk) = read.next().await {
        sizes.push(chunk.unwrap().len());
    }
    assert_eq!(sizes, [1000, 1000, 500]);
    let opened = dir_tier(path, &client).unwrap();
    assert_eq!(opened.copy_chunk(), 7);

    let plain = open_tier("--hot", &spec, &flags, timeout, &S3Client::default()).unwrap();
    let mut read = plain.get_stream("k", None).await.unwrap();
    let mut sizes = Vec::new();
    while let Some(chunk) = read.next().await {
        sizes.push(chunk.unwrap().len());
    }
    assert_eq!(sizes, [2500]);
}

/// Asserts that the depth of the settings reaches the backend an S3 tier opens as: a depth of 3
/// is held by the backend, and the default depth by one made with the default settings.
#[test]
fn an_s3_tier_takes_its_chunks_waiting_from_the_settings() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-tier-waiting");
    let credentials = dir.path().join("credentials");
    std::fs::write(&credentials, "test-key\ntest-secret\n").unwrap();
    std::fs::set_permissions(&credentials, Permissions::from_mode(0o600)).unwrap();
    let flags = S3Flags {
        endpoint: Some("http://127.0.0.1:9"),
        more_endpoints: &[],
        region: None,
        credentials: Some(credentials.as_path()),
        source: None,
        conditional_delete: None,
    };
    let timeout = Duration::from_secs(30);
    let deep = S3Client {
        chunks_waiting: 3,
        ..S3Client::default()
    };
    let built = s3_backend(
        "--cold",
        "s3:tier-test",
        "tier-test",
        &flags,
        (timeout, &deep),
        None,
    );
    assert_eq!(built.unwrap().chunks_waiting(), 3);
    let plain = S3Client::default();
    let built = s3_backend(
        "--cold",
        "s3:tier-test",
        "tier-test",
        &flags,
        (timeout, &plain),
        None,
    );
    assert_eq!(built.unwrap().chunks_waiting(), plain.chunks_waiting);
}

/// Asserts that the endpoints a tier is given reach the backend an S3 tier opens as: six puts to
/// a tier with an endpoint and two more land on the three services two each, in turn.
#[tokio::test]
async fn an_s3_tier_sends_its_requests_to_its_endpoints_in_turn() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-tier-endpoints");
    let credentials = dir.path().join("credentials");
    std::fs::write(&credentials, "test-key\ntest-secret\n").unwrap();
    std::fs::set_permissions(&credentials, Permissions::from_mode(0o600)).unwrap();
    let services = [
        FakeS3::start().await,
        FakeS3::start().await,
        FakeS3::start().await,
    ];
    let more = [
        services[1].endpoint().to_owned(),
        services[2].endpoint().to_owned(),
    ];
    let flags = S3Flags {
        endpoint: Some(services[0].endpoint()),
        more_endpoints: &more,
        region: None,
        credentials: Some(credentials.as_path()),
        source: None,
        conditional_delete: None,
    };
    let client = S3Client::default();
    let timeout = Duration::from_secs(30);
    let tier = s3_backend(
        "--cold",
        "s3:tierstore-fake",
        "tierstore-fake",
        &flags,
        (timeout, &client),
        None,
    )
    .unwrap();
    for at in 0..6 {
        tier.put(&format!("k{at}"), Bytes::from_static(b"x"))
            .await
            .unwrap();
    }
    let seen: Vec<usize> = services.iter().map(|s| s.requests().len()).collect();
    assert_eq!(seen, [2, 2, 2]);
    assert_eq!(
        services[1].requests(),
        ["PUT /tierstore-fake/k1?", "PUT /tierstore-fake/k4?"]
    );
}

/// Asserts that a backend opened with the connections of another of the same endpoints shares
/// their pools (a read it holds shows in the other's counts), and that one whose endpoints are
/// not those of the connections is refused, with the message exactly.
#[tokio::test]
async fn an_s3_tier_shares_the_connections_of_another_of_its_endpoints_only() {
    let dir = TestDir::under(std::env::temp_dir(), "tierstore-tier-shared");
    let credentials = dir.path().join("credentials");
    std::fs::write(&credentials, "test-key\ntest-secret\n").unwrap();
    std::fs::set_permissions(&credentials, Permissions::from_mode(0o600)).unwrap();
    let services = [FakeS3::start().await, FakeS3::start().await];
    let more = [services[1].endpoint().to_owned()];
    let mut flags = S3Flags {
        endpoint: Some(services[0].endpoint()),
        more_endpoints: &more,
        region: None,
        credentials: Some(credentials.as_path()),
        source: None,
        conditional_delete: None,
    };
    let client = S3Client::default();
    let limits = (Duration::from_secs(30), &client);
    let first = s3_backend(
        "--cold",
        "s3:tierstore-fake",
        "tierstore-fake",
        &flags,
        limits,
        None,
    )
    .unwrap();
    let pools = first.connections().unwrap();
    let second = s3_backend(
        "--cold",
        "s3:tierstore-fake",
        "tierstore-fake",
        &flags,
        limits,
        Some(&pools),
    )
    .unwrap();
    // The puts go to the two endpoints in turn, so both hold the key the read asks for.
    for _ in 0..2 {
        second.put("k", Bytes::from_static(b"x")).await.unwrap();
    }
    let held = second.get_stream("k", None).await.unwrap();
    let shown = format!("{pools:?}");
    // The read went to one of the two endpoints, in turn: that one has one connection in use.
    assert_eq!(shown.matches("\", 1)").count(), 1, "{shown}");
    drop(held);

    flags.more_endpoints = &[];
    let refused = s3_backend(
        "--cold",
        "s3:tierstore-fake",
        "tierstore-fake",
        &flags,
        limits,
        Some(&pools),
    );
    assert_eq!(
        refused.err().unwrap(),
        "--cold \"s3:tierstore-fake\": the endpoints are not those of the connections shared"
    );
}

/// Asserts that a tier whose credentials come from a source opens with no key file and asks
/// nothing of the source or the store when it opens, and that a key file given beside a source is
/// refused, with the message exactly.
#[test]
fn an_s3_tier_takes_its_credentials_from_a_source_or_a_file_not_both() {
    let setting = SourceSetting {
        source: CredentialSource::Container,
        profile: None,
    };
    let mut flags = S3Flags {
        endpoint: Some("http://127.0.0.1:9"),
        more_endpoints: &[],
        region: None,
        credentials: None,
        source: Some(&setting),
        conditional_delete: None,
    };
    let limits = (Duration::from_secs(30), &S3Client::default());
    assert!(s3_backend("--cold", "s3:tier-test", "tier-test", &flags, limits, None).is_ok());
    let file = std::path::Path::new("/nonexistent/credentials");
    flags.credentials = Some(file);
    let refused = s3_backend("--cold", "s3:tier-test", "tier-test", &flags, limits, None);
    assert_eq!(
        refused.err().unwrap(),
        "--cold \"s3:tier-test\": --cold-credentials-file is not for --cold-credential-source \
         container"
    );
}
