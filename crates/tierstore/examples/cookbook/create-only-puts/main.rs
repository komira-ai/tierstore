//! Create-only puts: write a key once with `If-None-Match: *`, see a second put refused with 412,
//! and treat the 412 as "someone already wrote it".
//!
//! Run: `cargo run -- <endpoint> <key file>`, where
//! the key file is the node's `server.access_key_file` (two lines: the key id, the secret).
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

/// What a write-once put came to.
enum Written {
    /// This put created the key.
    Created,
    /// The key was already there (412): another writer, or an earlier run, got it first.
    AlreadyThere,
}

pub async fn run(args: Vec<String>, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let [endpoint, key_file] = args.as_slice() else {
        return Err("usage: create_only_puts <endpoint> <key file>".into());
    };
    let s3 = client(endpoint, key_file)?;

    // A create-only put of a new key, then the same put again.
    let first = s3
        .put_object()
        .bucket(BUCKET)
        .key("config/v1.json")
        .if_none_match("*")
        .body(ByteStream::from_static(b"{\"version\":1}\n"))
        .send()
        .await;
    writeln!(out, "first put: {}", outcome(first)?)?;
    let second = s3
        .put_object()
        .bucket(BUCKET)
        .key("config/v1.json")
        .if_none_match("*")
        .body(ByteStream::from_static(b"{\"version\":2}\n"))
        .send()
        .await;
    writeln!(out, "second put: {}", outcome(second)?)?;
    writeln!(
        out,
        "get config/v1.json: {:?}",
        read(&s3, "config/v1.json").await?
    )?;

    // A put with no condition is create-only on this node too: it creates a new key, and a key
    // that exists is refused.
    let plain_new = s3
        .put_object()
        .bucket(BUCKET)
        .key("config/v2.json")
        .body(ByteStream::from_static(b"{\"version\":2}\n"))
        .send()
        .await;
    writeln!(out, "plain put of a new key: {}", outcome(plain_new)?)?;
    let plain_old = s3
        .put_object()
        .bucket(BUCKET)
        .key("config/v1.json")
        .body(ByteStream::from_static(b"{\"version\":3}\n"))
        .send()
        .await;
    writeln!(out, "plain put of an existing key: {}", outcome(plain_old)?)?;
    writeln!(
        out,
        "get config/v1.json: {:?}",
        read(&s3, "config/v1.json").await?
    )?;

    // Conditions the node does not serve.
    let with_tag = s3
        .put_object()
        .bucket(BUCKET)
        .key("config/v3.json")
        .if_none_match("\"0123456789abcdef\"")
        .body(ByteStream::from_static(b"{}\n"))
        .send()
        .await;
    writeln!(
        out,
        "put with If-None-Match of a tag: {}",
        outcome(with_tag)?
    )?;
    let both = s3
        .put_object()
        .bucket(BUCKET)
        .key("config/v3.json")
        .if_match("\"0123456789abcdef\"")
        .if_none_match("*")
        .body(ByteStream::from_static(b"{}\n"))
        .send()
        .await;
    writeln!(
        out,
        "put with If-Match and If-None-Match: {}",
        outcome(both)?
    )?;

    // The pattern: write once, or learn that someone else already wrote it.
    for round in 1..=2 {
        match write_once(&s3, "config/v4.json", b"{\"version\":4}\n").await? {
            Written::Created => writeln!(out, "write once, try {round}: written by this run")?,
            Written::AlreadyThere => writeln!(out, "write once, try {round}: already there")?,
        }
    }
    Ok(())
}

/// Writes `body` to `key` only if the key does not exist; a 412 is not an error but "already
/// there". Any other failure is returned.
async fn write_once(
    s3: &Client,
    key: &str,
    body: &'static [u8],
) -> Result<Written, Box<dyn Error>> {
    match s3
        .put_object()
        .bucket(BUCKET)
        .key(key)
        .if_none_match("*")
        .body(ByteStream::from_static(body))
        .send()
        .await
    {
        Ok(_) => Ok(Written::Created),
        Err(e) if e.raw_response().map(|r| r.status().as_u16()) == Some(412) => {
            Ok(Written::AlreadyThere)
        }
        Err(e) => Err(e.into()),
    }
}

/// The body of `key`, as text.
async fn read(s3: &Client, key: &str) -> Result<String, Box<dyn Error>> {
    let got = s3.get_object().bucket(BUCKET).key(key).send().await?;
    let body = got.body.collect().await?.into_bytes();
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// What a put answered: "ok", or the status and S3 code of a refusal. A failure that is not an
/// answer of the node (no connection, say) is returned.
fn outcome<T>(
    sent: Result<T, aws_sdk_s3::error::SdkError<aws_sdk_s3::operation::put_object::PutObjectError>>,
) -> Result<String, Box<dyn Error>> {
    match sent {
        Ok(_) => Ok("ok".to_owned()),
        Err(e) => match (e.raw_response().map(|r| r.status().as_u16()), e.code()) {
            (Some(status), Some(code)) => Ok(format!("{status} {code}")),
            _ => Err(e.into()),
        },
    }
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
