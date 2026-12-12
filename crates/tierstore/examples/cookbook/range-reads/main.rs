//! Read parts of an object with the `Range` header: a first and last byte, an open end, the last
//! bytes, an end past the object, a start past the object, and a form tierstore does not read as
//! a range.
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
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::primitives::ByteStream;

/// The bucket the node serves (`server.bucket`).
const BUCKET: &str = "cookbook";

/// The object every read is of: 26 bytes, `a` to `z`.
const KEY: &str = "alphabet.txt";

pub async fn run(args: Vec<String>, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let [endpoint, key_file] = args.as_slice() else {
        return Err("usage: range_reads <endpoint> <key file>".into());
    };
    let s3 = client(endpoint, key_file)?;

    s3.put_object()
        .bucket(BUCKET)
        .key(KEY)
        .body(ByteStream::from(b"abcdefghijklmnopqrstuvwxyz".to_vec()))
        .send()
        .await?;
    let head = s3.head_object().bucket(BUCKET).key(KEY).send().await?;
    writeln!(
        out,
        "head {KEY}: {} bytes, accept-ranges {}",
        head.content_length().unwrap_or(-1),
        head.accept_ranges().unwrap_or("none")
    )?;

    for range in [
        "bytes=0-4",
        "bytes=20-",
        "bytes=-3",
        "bytes=24-100",
        "bytes=26-",
        "bytes=0-1,3-4",
    ] {
        let got = s3
            .get_object()
            .bucket(BUCKET)
            .key(KEY)
            .range(range)
            .send()
            .await;
        match got {
            Ok(got) => {
                let content_range = got.content_range().unwrap_or("none").to_string();
                let body = got.body.collect().await?.into_bytes();
                writeln!(
                    out,
                    "{range}: content-range {content_range}, body {:?}",
                    String::from_utf8_lossy(&body)
                )?;
            }
            Err(e) if e.code() == Some("InvalidRange") => {
                let status = e.raw_response().map(|r| r.status().as_u16());
                writeln!(out, "{range}: {} InvalidRange", status.unwrap_or(0))?;
            }
            Err(e) => return Err(e.into()),
        }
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
