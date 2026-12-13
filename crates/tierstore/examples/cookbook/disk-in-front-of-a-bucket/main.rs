//! Put an object through a node whose hot tier is a local directory and whose cold tier is an S3
//! bucket, watch the node copy it to the bucket, and read an object that only the bucket holds.
//!
//! Run: `cargo run -- <endpoint> <key file> <cold endpoint> <cold key file>`, where the first key
//! file is the node's `server.access_key_file` and the second is the node's
//! `cold_store.credentials_file` (each has two lines: the key id, the secret).
//!
//! A Cargo project of its own runs it, with this file as `src/main.rs` and these dependencies:
//! `aws-sdk-s3` 1 (features `behavior-version-latest` and `rt-tokio`), `aws-smithy-http-client` 1
//! (feature `default-client`) and `tokio` 1 (features `rt`, `net` and `time`).

use std::error::Error;
use std::io::Write;
use std::time::Duration;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::primitives::ByteStream;

/// The bucket the node serves (`server.bucket`).
const BUCKET: &str = "cookbook";
/// The bucket of the cold tier (`cold_store.bucket`).
const COLD_BUCKET: &str = "cold";
/// How many times the program asks the bucket for the copy, 100 ms apart, before it gives up.
const POLLS: u32 = 600;

pub async fn run(args: Vec<String>, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let [endpoint, key_file, cold_endpoint, cold_key_file] = args.as_slice() else {
        return Err(
            "usage: disk_in_front_of_a_bucket <endpoint> <key file> <cold endpoint> <cold key file>"
                .into(),
        );
    };
    let node = client(endpoint, key_file)?;
    // A client of the bucket itself, with the key of `cold_store.credentials_file`.
    let bucket = client(cold_endpoint, cold_key_file)?;

    // A put through the node lands on the hot disk and is answered from there.
    let body = "written through tierstore\n";
    node.put_object()
        .bucket(BUCKET)
        .key("hello.txt")
        .body(ByteStream::from(body.as_bytes().to_vec()))
        .send()
        .await?;
    writeln!(out, "put hello.txt: {} bytes", body.len())?;
    let got = node
        .get_object()
        .bucket(BUCKET)
        .key("hello.txt")
        .send()
        .await?;
    let read = got.body.collect().await?.into_bytes();
    writeln!(out, "get hello.txt: {:?}", String::from_utf8_lossy(&read))?;

    // The node copies the object to the bucket in the background: ask the bucket until it has it.
    let mut copied = None;
    for _ in 0..POLLS {
        match bucket
            .head_object()
            .bucket(COLD_BUCKET)
            .key("hello.txt")
            .send()
            .await
        {
            Ok(head) => {
                copied = head.content_length();
                break;
            }
            Err(e) if e.as_service_error().is_some_and(|s| s.is_not_found()) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
    let Some(size) = copied else {
        return Err("the bucket did not get hello.txt in time".into());
    };
    writeln!(out, "bucket holds hello.txt: {size} bytes")?;
    let copy = bucket
        .get_object()
        .bucket(COLD_BUCKET)
        .key("hello.txt")
        .send()
        .await?;
    let copy = copy.body.collect().await?.into_bytes();
    writeln!(out, "bucket copy equals the put: {}", copy == read)?;

    // An object written straight into the bucket, under its own key, is read through the node.
    let seeded = "only the bucket has this\n";
    bucket
        .put_object()
        .bucket(COLD_BUCKET)
        .key("archive/old.txt")
        .body(ByteStream::from(seeded.as_bytes().to_vec()))
        .send()
        .await?;
    writeln!(
        out,
        "put archive/old.txt into the bucket: {} bytes",
        seeded.len()
    )?;
    let old = node
        .get_object()
        .bucket(BUCKET)
        .key("archive/old.txt")
        .send()
        .await?;
    let old = old.body.collect().await?.into_bytes();
    writeln!(
        out,
        "get archive/old.txt: {:?}",
        String::from_utf8_lossy(&old)
    )?;
    Ok(())
}

/// A client of an S3 endpoint: path-style addressing, region us-east-1, the key of `key_file`, and
/// checksums only where an operation requires one (docs/clients.md).
fn client(endpoint: &str, key_file: &str) -> Result<Client, Box<dyn Error>> {
    let key = std::fs::read_to_string(key_file)?;
    let mut lines = key.lines();
    let (Some(id), Some(secret)) = (lines.next(), lines.next()) else {
        return Err(format!("{key_file}: not two lines, a key id and a secret").into());
    };
    let config = aws_sdk_s3::Config::builder()
        .behavior_version_latest()
        // The SDK's own HTTP client, without TLS: both services are plain HTTP on loopback.
        .http_client(aws_smithy_http_client::Builder::new().build_http())
        .endpoint_url(endpoint)
        .force_path_style(true)
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::new(id, secret, None, None, "key file"))
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .build();
    Ok(Client::from_conf(config))
}

fn main() -> Result<(), Box<dyn Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run(
        std::env::args().skip(1).collect(),
        &mut std::io::stdout(),
    ))
}
