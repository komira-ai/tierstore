//! Two CI jobs share a build cache through tierstore with a scoped key: the first misses and stores
//! the cache with a create-only put, the second hits; the key may not write outside its prefix or
//! delete.
//!
//! Run: `cargo run -- <endpoint> <scoped key file>`, where
//! the key file is one of the node's `server.scoped_key_files` (JSON: `access_key_id`,
//! `secret_access_key` and the three prefix lists).
//!
//! A Cargo project of its own runs it, with this file as `src/main.rs` and these dependencies:
//! `aws-sdk-s3` 1 (features `behavior-version-latest` and `rt-tokio`), `aws-smithy-http-client` 1
//! (feature `default-client`), `tokio` 1 (features `rt`, `net` and `time`), `serde_json` 1,
//! `sha2` 0.11 and `hex` 0.4.

use std::error::Error;
use std::io::Write;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::primitives::ByteStream;
use sha2::{Digest, Sha256};

/// The bucket the node serves (`server.bucket`).
const BUCKET: &str = "cookbook";

/// The lock file both jobs build from: the cache key is derived from its content.
const LOCK_FILE: &str = "serde 1.0.200\ntokio 1.40.0\nhyper 1.4.1\n";

pub async fn run(args: Vec<String>, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let [endpoint, key_file] = args.as_slice() else {
        return Err("usage: ci_cache <endpoint> <scoped key file>".into());
    };
    let s3 = client(endpoint, key_file)?;

    // The same lock file gives the same key in every job.
    let digest = Sha256::digest(LOCK_FILE.as_bytes());
    let key = format!("ci-cache/deps-{}.tar", hex::encode(digest));
    writeln!(
        out,
        "cache key: ci-cache/deps-{}...",
        &hex::encode(digest)[..12]
    )?;

    // Job 1: a miss, then build and store.
    match s3.get_object().bucket(BUCKET).key(&key).send().await {
        Ok(_) => return Err("job 1 found a cache that nobody stored".into()),
        Err(e) if e.as_service_error().is_some_and(|s| s.is_no_such_key()) => {
            writeln!(out, "job 1 get: miss (NoSuchKey)")?;
        }
        Err(e) => return Err(e.into()),
    }
    let built = format!("built dependencies of\n{LOCK_FILE}").into_bytes();
    s3.put_object()
        .bucket(BUCKET)
        .key(&key)
        .if_none_match("*")
        .body(ByteStream::from(built.clone()))
        .send()
        .await?;
    writeln!(out, "job 1 put: stored {} bytes", built.len())?;

    // Job 2: a hit.
    let got = s3.get_object().bucket(BUCKET).key(&key).send().await?;
    let body = got.body.collect().await?.into_bytes();
    writeln!(out, "job 2 get: hit, {} bytes", body.len())?;

    // Job 2 stores it again, as a job that does not know it is a hit would: refused, and fine.
    let again = s3
        .put_object()
        .bucket(BUCKET)
        .key(&key)
        .if_none_match("*")
        .body(ByteStream::from(built))
        .send()
        .await;
    match again {
        Ok(_) => return Err("the second put of the cache was accepted".into()),
        Err(e) if status(&e) == Some(412) => {
            writeln!(
                out,
                "job 2 put: 412 {} (already stored, done)",
                e.code().unwrap_or("?")
            )?;
        }
        Err(e) => return Err(e.into()),
    }

    // What the key cannot do.
    let outside = s3
        .put_object()
        .bucket(BUCKET)
        .key("releases/app.tar")
        .body(ByteStream::from_static(b"not a cache"))
        .send()
        .await;
    match outside {
        Ok(_) => return Err("a put outside the prefix was accepted".into()),
        Err(e) if status(&e) == Some(403) => {
            writeln!(out, "put releases/app.tar: 403 {}", e.code().unwrap_or("?"))?;
        }
        Err(e) => return Err(e.into()),
    }
    match s3.delete_object().bucket(BUCKET).key(&key).send().await {
        Ok(_) => return Err("a delete was accepted".into()),
        Err(e) if status(&e) == Some(403) => {
            writeln!(out, "delete the cache: 403 {}", e.code().unwrap_or("?"))?;
        }
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// The HTTP status of an SDK error, when the server answered.
fn status<E>(e: &aws_sdk_s3::error::SdkError<E>) -> Option<u16> {
    e.raw_response().map(|r| r.status().as_u16())
}

/// A client of the node: path-style addressing, region us-east-1, the key of `key_file` (JSON), and
/// checksums only where an operation requires one (docs/clients.md).
fn client(endpoint: &str, key_file: &str) -> Result<Client, Box<dyn Error>> {
    let key: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(key_file)?)?;
    let (Some(id), Some(secret)) = (
        key["access_key_id"].as_str(),
        key["secret_access_key"].as_str(),
    ) else {
        return Err(format!("{key_file}: no access_key_id and secret_access_key").into());
    };
    let config = aws_sdk_s3::Config::builder()
        .behavior_version_latest()
        // The SDK's own HTTP client, without TLS: the node serves plain HTTP on loopback.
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
