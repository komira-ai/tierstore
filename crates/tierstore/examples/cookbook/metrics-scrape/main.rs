//! Probe a node's `/healthz` and `/readyz`, make a few S3 requests, and read what `/metricz`
//! counted.
//!
//! Run: `cargo run -- <endpoint> <key file>`, where the key file is the node's
//! `server.access_key_file` (two lines: the key id, the secret).
//!
//! A Cargo project of its own runs it, with this file as `src/main.rs` and these dependencies:
//! `aws-sdk-s3` 1 (features `behavior-version-latest` and `rt-tokio`), `aws-smithy-http-client` 1
//! (feature `default-client`), `tokio` 1 (features `rt`, `net` and `time`), `hyper` 1 (features
//! `client` and `http1`), `hyper-util` 0.1 (feature `tokio`), `http-body-util` 0.1 and `bytes` 1.

use std::error::Error;
use std::io::Write;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::primitives::ByteStream;
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

/// The bucket the node serves (`server.bucket`).
const BUCKET: &str = "cookbook";

/// The series of `/metricz` the program prints, each as the whole line of the page.
const WANTED: [&str; 8] = [
    "tierstore_hits_total{tier=\"hot\",op=\"get\"}",
    "tierstore_misses_total{tier=\"hot\",op=\"get\"}",
    "tierstore_reads_total{tier=\"hot\",op=\"get\"}",
    "tierstore_bytes_served_total{tier=\"hot\"}",
    "tierstore_hits_total{tier=\"cold\",op=\"get\"}",
    "tierstore_misses_total{tier=\"cold\",op=\"get\"}",
    "tierstore_s3_put_failures_total{reason=\"exists\"}",
    "tierstore_s3_put_failures_total{reason=\"upstream\"}",
];

pub async fn run(args: Vec<String>, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let [endpoint, key_file] = args.as_slice() else {
        return Err("usage: metrics_scrape <endpoint> <key file>".into());
    };
    let s3 = client(endpoint, key_file)?;

    // The probes and the metrics are plain, unsigned GETs on the S3 listener.
    for path in ["/healthz", "/readyz"] {
        let (status, body) = get(endpoint, path).await?;
        writeln!(out, "GET {path}: {status} {body:?}")?;
    }

    // One put, two gets of it, and a get of a key that is not there.
    let body = "hello from tierstore\n";
    s3.put_object()
        .bucket(BUCKET)
        .key("greeting.txt")
        .body(ByteStream::from(body.as_bytes().to_vec()))
        .send()
        .await?;
    writeln!(out, "put greeting.txt: {} bytes", body.len())?;
    for _ in 0..2 {
        let got = s3
            .get_object()
            .bucket(BUCKET)
            .key("greeting.txt")
            .send()
            .await?;
        let bytes = got.body.collect().await?.into_bytes();
        writeln!(out, "get greeting.txt: {} bytes", bytes.len())?;
    }
    match s3
        .get_object()
        .bucket(BUCKET)
        .key("missing.txt")
        .send()
        .await
    {
        Ok(_) => writeln!(out, "get missing.txt: found")?,
        Err(e) if e.as_service_error().is_some_and(|s| s.is_no_such_key()) => {
            writeln!(out, "get missing.txt: NoSuchKey")?;
        }
        Err(e) => return Err(e.into()),
    }

    // The counters of those requests, as the Prometheus text of `/metricz`.
    let (status, text) = get(endpoint, "/metricz").await?;
    writeln!(out, "GET /metricz: {status}")?;
    for name in WANTED {
        match text.lines().find_map(|line| line.strip_prefix(name)) {
            Some(value) => writeln!(out, "{name}{value}")?,
            None => writeln!(out, "{name}: absent")?,
        }
    }
    let info = text
        .lines()
        .any(|line| line.starts_with("tierstore_build_info{") && line.ends_with("} 1"));
    writeln!(
        out,
        "tierstore_build_info: {}",
        if info { "present" } else { "absent" }
    )?;
    Ok(())
}

/// One unsigned HTTP/1.1 GET of `path` on the host and port of `endpoint`: the status and the body.
async fn get(endpoint: &str, path: &str) -> Result<(u16, String), Box<dyn Error>> {
    let address = endpoint.trim_start_matches("http://").trim_end_matches('/');
    let request = hyper::Request::builder()
        .uri(path)
        .header(hyper::header::HOST, address)
        .body(Full::new(Bytes::new()))?;
    let stream = TcpStream::connect(address).await?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(connection);
    let response = sender.send_request(request).await?;
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await?.to_bytes();
    Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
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
