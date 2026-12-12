//! Put, get, head, list and delete objects through tierstore's S3 front with the AWS SDK for Rust.
//!
//! Run: `cargo run -- <endpoint> <key file>`, where the
//! key file is the node's `server.access_key_file` (two lines: the key id, the secret).
//!
//! A Cargo project of its own runs it, with this file as `src/main.rs` and these dependencies:
//! `aws-sdk-s3` 1 (features `behavior-version-latest` and `rt-tokio`), `aws-smithy-http-client` 1
//! (feature `default-client`) and `tokio` 1 (features `rt`, `net` and `time`).

use std::error::Error;
use std::io::Write;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::primitives::ByteStream;

/// The bucket the node serves (`server.bucket`).
const BUCKET: &str = "cookbook";

pub async fn run(args: Vec<String>, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let [endpoint, key_file] = args.as_slice() else {
        return Err("usage: put_and_get <endpoint> <key file>".into());
    };
    let s3 = client(endpoint, key_file)?;

    // Three objects, two of them under one prefix.
    for (key, body) in [
        ("notes/a.txt", "first note\n"),
        ("notes/b.txt", "second note\n"),
        ("readme.txt", "hello from tierstore\n"),
    ] {
        s3.put_object()
            .bucket(BUCKET)
            .key(key)
            .body(ByteStream::from(body.as_bytes().to_vec()))
            .send()
            .await?;
        writeln!(out, "put {key}: {} bytes", body.len())?;
    }

    let got = s3
        .get_object()
        .bucket(BUCKET)
        .key("readme.txt")
        .send()
        .await?;
    let body = got.body.collect().await?.into_bytes();
    writeln!(out, "get readme.txt: {:?}", String::from_utf8_lossy(&body))?;

    let head = s3
        .head_object()
        .bucket(BUCKET)
        .key("notes/a.txt")
        .send()
        .await?;
    writeln!(
        out,
        "head notes/a.txt: {} bytes",
        head.content_length().unwrap_or(-1)
    )?;

    // A listing with a delimiter: the keys at the top, and each "directory" once.
    let listed = s3
        .list_objects_v2()
        .bucket(BUCKET)
        .delimiter("/")
        .send()
        .await?;
    for object in listed.contents() {
        writeln!(out, "list: {}", object.key().unwrap_or_default())?;
    }
    for prefix in listed.common_prefixes() {
        writeln!(
            out,
            "list: {} (a prefix)",
            prefix.prefix().unwrap_or_default()
        )?;
    }
    let notes = s3
        .list_objects_v2()
        .bucket(BUCKET)
        .prefix("notes/")
        .send()
        .await?;
    for object in notes.contents() {
        writeln!(
            out,
            "list notes/: {} ({} bytes)",
            object.key().unwrap_or_default(),
            object.size().unwrap_or(-1)
        )?;
    }

    s3.delete_object()
        .bucket(BUCKET)
        .key("notes/b.txt")
        .send()
        .await?;
    writeln!(out, "delete notes/b.txt: done")?;
    match s3
        .get_object()
        .bucket(BUCKET)
        .key("notes/b.txt")
        .send()
        .await
    {
        Ok(_) => writeln!(out, "get notes/b.txt: still there")?,
        Err(e) if e.as_service_error().is_some_and(|s| s.is_no_such_key()) => {
            writeln!(out, "get notes/b.txt: NoSuchKey")?;
        }
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// A client of the node: path-style addressing, region us-east-1, the key of `key_file`, and
/// checksums only where an operation requires one (docs/clients.md).
fn client(endpoint: &str, key_file: &str) -> Result<Client, Box<dyn Error>> {
    let key = std::fs::read_to_string(key_file)?;
    let mut lines = key.lines();
    let (Some(id), Some(secret)) = (lines.next(), lines.next()) else {
        return Err(format!("{key_file}: not two lines, a key id and a secret").into());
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
