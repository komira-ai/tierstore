//! Keep blobs under their SHA-256 digest, the way a build cache does, through tierstore's S3 front.
//!
//! Each blob is put at `cas/<hex digest of its bytes>` with the digest sent as the request's
//! `x-amz-checksum-sha256`, so that tierstore checks the bytes as they arrive.
//!
//! Run: `cargo run -- <endpoint> <key file>`, where the key file is the node's
//! `server.access_key_file` (two lines: the key id, the secret).
//!
//! A Cargo project of its own runs it, with this file as `src/main.rs` and these dependencies:
//! `aws-sdk-s3` 1 (features `behavior-version-latest` and `rt-tokio`), `aws-smithy-http-client` 1
//! (feature `default-client`), `tokio` 1 (features `rt`, `net` and `time`), `sha2` 0.11, `hex`
//! 0.4 and `base64` 0.23.

use std::error::Error;
use std::io::Write;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::ByteStream;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

/// The bucket the node serves (`server.bucket`).
const BUCKET: &str = "cookbook";

/// What a put of a blob came to.
enum Put {
    Stored,
    /// The key is taken: the blob is already there.
    Exists,
}

pub async fn run(args: Vec<String>, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let [endpoint, key_file] = args.as_slice() else {
        return Err("usage: content_addressed_cache <endpoint> <key file>".into());
    };
    let s3 = client(endpoint, key_file)?;

    let blobs: [&[u8]; 3] = [
        b"object file of util.c\n",
        b"object file of main.c\n",
        b"the linked binary\n",
    ];
    for blob in blobs {
        let digest = Sha256::digest(blob);
        let key = format!("cas/{}", hex::encode(digest));
        match put(&s3, &key, blob.to_vec(), &digest).await? {
            Put::Stored => writeln!(out, "put {}: stored, {} bytes", short(&key), blob.len())?,
            Put::Exists => writeln!(out, "put {}: already there", short(&key))?,
        }
    }

    // The same blob again: the key exists, so the put is refused, and a cache counts that as done.
    let digest = Sha256::digest(blobs[0]);
    let key = format!("cas/{}", hex::encode(digest));
    match put(&s3, &key, blobs[0].to_vec(), &digest).await? {
        Put::Stored => writeln!(out, "second put {}: stored again", short(&key))?,
        Put::Exists => writeln!(out, "second put {}: 412, already there", short(&key))?,
    }

    // Bytes that are not the digest the request names: refused, and nothing is stored.
    let claimed = Sha256::digest(b"the digest of a blob that is not this one\n");
    let key = format!("cas/{}", hex::encode(claimed));
    match s3
        .put_object()
        .bucket(BUCKET)
        .key(&key)
        .checksum_sha256(STANDARD.encode(claimed))
        .body(ByteStream::from(b"corrupted bytes\n".to_vec()))
        .send()
        .await
    {
        Ok(_) => writeln!(out, "bad put {}: stored", short(&key))?,
        Err(e) => writeln!(out, "bad put {}: {}", short(&key), describe(&e))?,
    }
    match s3.head_object().bucket(BUCKET).key(&key).send().await {
        Ok(_) => writeln!(out, "head {}: there", short(&key))?,
        Err(e) if e.as_service_error().is_some_and(|s| s.is_not_found()) => {
            writeln!(out, "head {}: NotFound", short(&key))?;
        }
        Err(e) => return Err(e.into()),
    }

    // A read, and the check a cache client makes of what came back.
    let key = format!("cas/{}", hex::encode(Sha256::digest(blobs[2])));
    let got = s3.get_object().bucket(BUCKET).key(&key).send().await?;
    let body = got.body.collect().await?.into_bytes();
    let verdict = if format!("cas/{}", hex::encode(Sha256::digest(&body))) == key {
        "digest matches its key"
    } else {
        "digest does NOT match its key"
    };
    writeln!(out, "get {}: {} bytes, {verdict}", short(&key), body.len())?;
    Ok(())
}

/// Puts `body` at `key` with its SHA-256 `digest` as the checksum. A 412 is the key being taken.
async fn put(s3: &Client, key: &str, body: Vec<u8>, digest: &[u8]) -> Result<Put, Box<dyn Error>> {
    match s3
        .put_object()
        .bucket(BUCKET)
        .key(key)
        .checksum_sha256(STANDARD.encode(digest))
        .body(ByteStream::from(body))
        .send()
        .await
    {
        Ok(_) => Ok(Put::Stored),
        Err(e) if e.raw_response().is_some_and(|r| r.status().as_u16() == 412) => Ok(Put::Exists),
        Err(e) => Err(e.into()),
    }
}

/// The key with its digest cut to 12 hex digits, so that a line stays short.
fn short(key: &str) -> String {
    key.chars().take("cas/".len() + 12).collect::<String>() + "..."
}

/// An error as its HTTP status and S3 code.
fn describe<E: ProvideErrorMetadata>(e: &SdkError<E>) -> String {
    let status = e.raw_response().map_or(0, |r| r.status().as_u16());
    format!("{status} {}", e.code().unwrap_or("no code"))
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
