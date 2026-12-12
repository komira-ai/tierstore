//! Hand out presigned URLs: one that reads an object and one that writes under a prefix, used by a
//! plain HTTP client that holds no key, and the refusals of a repeated, a misplaced and an expired
//! URL.
//!
//! Run: `cargo run -- <endpoint> <key file> <presigning key file>`, where the key file is the
//! node's `server.access_key_file` (two lines: the key id, the secret) and the presigning key file
//! is one of `server.presign_key_files` (JSON, with a `ceiling`).
//!
//! A Cargo project of its own runs it, with this file as `src/main.rs` and these dependencies:
//! `aws-sdk-s3` 1 (features `behavior-version-latest` and `rt-tokio`), `aws-smithy-http-client` 1
//! (feature `default-client`), `tokio` 1 (features `rt`, `net` and `time`), `hyper` 1 (features
//! `client` and `http1`), `hyper-util` 0.1 (feature `tokio`), `http-body-util` 0.1, `bytes` 1 and
//! `serde_json` 1.

use std::error::Error;
use std::io::Write;
use std::time::{Duration, UNIX_EPOCH};

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::ByteStream;
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::Method;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

/// The bucket the node serves (`server.bucket`).
const BUCKET: &str = "cookbook";

/// 2026-10-01 00:00:00 UTC, in seconds since the epoch: a time long past, so a URL that starts
/// then and lasts a minute has expired, whatever the day of the run.
const LONG_AGO: u64 = 1_790_812_800;

pub async fn run(args: Vec<String>, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let [endpoint, key_file, presign_key_file] = args.as_slice() else {
        return Err("usage: presigned_urls <endpoint> <key file> <presigning key file>".into());
    };
    // The full key reads and writes; the presigning key only signs URLs for PUT.
    let full = client(endpoint, key_file)?;
    let presigner = client(endpoint, presign_key_file)?;
    let minutes = |n: u64| PresigningConfig::expires_in(Duration::from_secs(60 * n));

    // A presigned GET: signed by the full key, fetched by a client with no key.
    full.put_object()
        .bucket(BUCKET)
        .key("reports/summary.txt")
        .body(ByteStream::from(b"quarterly summary\n".to_vec()))
        .send()
        .await?;
    let url = full
        .get_object()
        .bucket(BUCKET)
        .key("reports/summary.txt")
        .presigned(minutes(5)?)
        .await?;
    let (status, body) = plain(Method::GET, url.uri(), Vec::new()).await?;
    writeln!(out, "get with a presigned URL: {status} {}", show(&body))?;

    // A presigned PUT under the prefix of the presigning key's ceiling.
    let put_url = |key: &'static str, config: PresigningConfig| {
        presigner
            .put_object()
            .bucket(BUCKET)
            .key(key)
            .presigned(config)
    };
    let url = put_url("uploads/photo.txt", minutes(5)?).await?;
    let (status, _) = plain(Method::PUT, url.uri(), b"a photo\n".to_vec()).await?;
    writeln!(out, "put uploads/photo.txt with a presigned URL: {status}")?;
    let got = full
        .get_object()
        .bucket(BUCKET)
        .key("uploads/photo.txt")
        .send()
        .await?;
    let body = got.body.collect().await?.into_bytes();
    writeln!(
        out,
        "get uploads/photo.txt with the full key: {}",
        show(&body)
    )?;

    // The same URL again: the object exists, and a presigned PUT never replaces.
    let (status, reply) = plain(Method::PUT, url.uri(), b"another\n".to_vec()).await?;
    writeln!(
        out,
        "the same put again: {status} {}",
        field(&reply, "Code")
    )?;

    // A key outside the prefix.
    let url = put_url("elsewhere/photo.txt", minutes(5)?).await?;
    let (status, reply) = plain(Method::PUT, url.uri(), b"a photo\n".to_vec()).await?;
    writeln!(
        out,
        "put elsewhere/photo.txt: {status} {}: {}",
        field(&reply, "Code"),
        field(&reply, "Message")
    )?;

    // A URL whose time has passed.
    let old = PresigningConfig::builder()
        .start_time(UNIX_EPOCH + Duration::from_secs(LONG_AGO))
        .expires_in(Duration::from_secs(60))
        .build()?;
    let url = put_url("uploads/late.txt", old).await?;
    let (status, reply) = plain(Method::PUT, url.uri(), b"late\n".to_vec()).await?;
    writeln!(
        out,
        "put uploads/late.txt with an expired URL: {status} {}: {}",
        field(&reply, "Code"),
        field(&reply, "Message")
    )?;
    Ok(())
}

/// The body as text on one line.
fn show(body: &[u8]) -> String {
    format!("{:?}", String::from_utf8_lossy(body))
}

/// The text of the element `name` of an S3 error document, or `?` if it has none.
fn field(document: &[u8], name: &str) -> String {
    let text = String::from_utf8_lossy(document);
    text.split_once(&format!("<{name}>"))
        .and_then(|(_, rest)| rest.split_once(&format!("</{name}>")))
        .map_or_else(|| "?".to_string(), |(value, _)| value.to_string())
}

/// One plain HTTP/1.1 request to `url`, with no key and no signature header: what a client with
/// nothing but the URL sends. Returns the status and the body of the answer.
async fn plain(method: Method, url: &str, body: Vec<u8>) -> Result<(u16, Vec<u8>), Box<dyn Error>> {
    let rest = url
        .strip_prefix("http://")
        .ok_or("a presigned URL of a plain HTTP endpoint")?;
    let (authority, path) = rest.split_once('/').ok_or("a URL with a path")?;
    let request = hyper::Request::builder()
        .method(method)
        .uri(format!("/{path}"))
        .header(hyper::header::HOST, authority)
        .body(Full::new(Bytes::from(body)))?;
    let stream = TcpStream::connect(authority).await?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let response = sender.send_request(request).await?;
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await?.to_bytes();
    Ok((status, bytes.to_vec()))
}

/// A client of the node: path-style addressing, region us-east-1, the key of `key_file`, and
/// checksums only where an operation requires one (docs/clients.md). The file is the two lines
/// of an access key, or the JSON of a presigning key.
fn client(endpoint: &str, key_file: &str) -> Result<Client, Box<dyn Error>> {
    let key = std::fs::read_to_string(key_file)?;
    let (id, secret) = if key.trim_start().starts_with('{') {
        let json: serde_json::Value = serde_json::from_str(&key)?;
        let field = |name: &str| json[name].as_str().map(str::to_string);
        let (Some(id), Some(secret)) = (field("access_key_id"), field("secret_access_key")) else {
            return Err(format!("{key_file}: no access_key_id and secret_access_key").into());
        };
        (id, secret)
    } else {
        let mut lines = key.lines();
        let (Some(id), Some(secret)) = (lines.next(), lines.next()) else {
            return Err(format!("{key_file}: not two lines, a key id and a secret").into());
        };
        (id.to_string(), secret.to_string())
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
