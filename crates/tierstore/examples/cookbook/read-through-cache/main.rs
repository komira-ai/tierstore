//! Read an object through a tierstore read cache: the first read comes from the upstream store, the
//! copy is kept on disk, and the second read is served from it.
//!
//! Run: `cargo run -- <endpoint> <key file> <upstream endpoint> <upstream key file>`, where the key
//! file is the node's `server.access_key_file` and the upstream key file is the node's
//! `cold_store.credentials_file` (two lines each: the key id, the secret).
//!
//! A Cargo project of its own runs it, with this file as `src/main.rs` and these dependencies:
//! `aws-sdk-s3` 1 (features `behavior-version-latest` and `rt-tokio`), `aws-smithy-http-client` 1
//! (feature `default-client`), `tokio` 1 (features `rt`, `net` and `time`), `hyper` 1 (features
//! `client` and `http1`), `hyper-util` 0.1 (feature `tokio`), `http-body-util` 0.1 and `bytes` 1.

use std::error::Error;
use std::io::Write;
use std::time::Duration;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::primitives::ByteStream;
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

/// The bucket the node serves (`server.bucket`).
const BUCKET: &str = "cookbook";
/// The upstream's bucket (`cold_store.bucket`).
const UPSTREAM_BUCKET: &str = "artifacts";
/// The counters the node shows on `/metricz`.
const COUNTERS: [&str; 3] = [
    "tierstore_cache_hits_total",
    "tierstore_cache_misses_total",
    "tierstore_cache_fills_total",
];

pub async fn run(args: Vec<String>, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let [endpoint, key_file, upstream, upstream_key_file] = args.as_slice() else {
        return Err(
            "usage: read_through_cache <endpoint> <key file> <upstream endpoint> <upstream key file>"
                .into(),
        );
    };
    let node = client(endpoint, key_file)?;
    let store = client(upstream, upstream_key_file)?;

    // The store is written by others; the node only reads from it.
    for (key, body) in [
        ("cas/ab/layer-1", "layer one of an image\n"),
        ("logs/build.txt", "a log the cache does not keep\n"),
    ] {
        store
            .put_object()
            .bucket(UPSTREAM_BUCKET)
            .key(key)
            .body(ByteStream::from(body.as_bytes().to_vec()))
            .send()
            .await?;
        writeln!(out, "upstream put {key}: {} bytes", body.len())?;
    }

    // A miss: the bytes come from the upstream while the node keeps a copy.
    let first = read(&node, "cas/ab/layer-1").await?;
    writeln!(out, "first read cas/ab/layer-1: {first:?}")?;
    let address = endpoint.trim_start_matches("http://");
    wait_for_fill(address, 1).await?;
    writeln!(out, "the node kept a copy")?;

    // A hit: the same bytes from the node's disk.
    let second = read(&node, "cas/ab/layer-1").await?;
    writeln!(out, "second read cas/ab/layer-1: {second:?}")?;
    show_counters(address, out).await?;

    // A key outside every `cache = true` policy is passed through to the upstream.
    let log = read(&node, "logs/build.txt").await?;
    writeln!(out, "read logs/build.txt: {log:?}")?;
    show_counters(address, out).await?;

    // A read cache takes no writes.
    let put = node
        .put_object()
        .bucket(BUCKET)
        .key("cas/ab/layer-2")
        .body(ByteStream::from_static(b"new"))
        .send()
        .await;
    match put {
        Ok(_) => writeln!(out, "put cas/ab/layer-2: accepted")?,
        Err(e) => {
            let status = e.raw_response().map(|r| r.status().as_u16());
            writeln!(
                out,
                "put cas/ab/layer-2: {} {}",
                status.unwrap_or(0),
                e.code().unwrap_or("no code")
            )?;
        }
    }
    Ok(())
}

/// The body of `key`, read through the node.
async fn read(s3: &Client, key: &str) -> Result<String, Box<dyn Error>> {
    let got = s3.get_object().bucket(BUCKET).key(key).send().await?;
    let body = got.body.collect().await?.into_bytes();
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// The node's `/metricz`, unsigned: the text of the page.
async fn metricz(address: &str) -> Result<String, Box<dyn Error>> {
    let request = hyper::Request::builder()
        .uri("/metricz")
        .header(hyper::header::HOST, address)
        .body(Full::new(Bytes::new()))?;
    let stream = TcpStream::connect(address).await?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let response = sender.send_request(request).await?;
    let status = response.status().as_u16();
    let body = response.into_body().collect().await?.to_bytes();
    if status != 200 {
        return Err(format!("GET /metricz: {status}").into());
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Waits until the node says it has kept `fills` objects: the copy is kept after the last byte
/// of the read, off the reader's path, so the program polls the counter.
async fn wait_for_fill(address: &str, fills: u64) -> Result<(), Box<dyn Error>> {
    let line = format!("tierstore_cache_fills_total {fills}\n");
    for _ in 0..600 {
        if metricz(address).await?.contains(&line) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("the node did not keep the object".into())
}

/// Prints the cache counters of the node, one line each.
async fn show_counters(address: &str, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let text = metricz(address).await?;
    for name in COUNTERS {
        let prefix = format!("{name} ");
        let line = text
            .lines()
            .find(|l| l.starts_with(&prefix))
            .ok_or_else(|| format!("{name} is not on /metricz"))?;
        writeln!(out, "{line}")?;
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
