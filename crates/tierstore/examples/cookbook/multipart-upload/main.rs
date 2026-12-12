//! Upload one object in two parts, read it back, and abort a second upload, through tierstore's
//! S3 front with the AWS SDK for Rust.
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
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{CompletedMultipartUpload, CompletedPart};

/// The bucket the node serves (`server.bucket`).
const BUCKET: &str = "cookbook";

/// S3 takes no part under 5 MiB except the last.
const FIRST_PART: usize = 5 * 1024 * 1024;
const SECOND_PART: usize = 1_000_000;

pub async fn run(args: Vec<String>, out: &mut dyn Write) -> Result<(), Box<dyn Error>> {
    let [endpoint, key_file] = args.as_slice() else {
        return Err("usage: multipart_upload <endpoint> <key file>".into());
    };
    let s3 = client(endpoint, key_file)?;

    // A fixed pattern, so that the bytes read back can be compared with the bytes sent.
    let bytes: Vec<u8> = (0..FIRST_PART + SECOND_PART)
        .map(|i| (i % 251) as u8)
        .collect();
    let (first, second) = bytes.split_at(FIRST_PART);

    let created = s3
        .create_multipart_upload()
        .bucket(BUCKET)
        .key("big/archive.bin")
        .send()
        .await?;
    let upload_id = created.upload_id().ok_or("no upload id")?;
    writeln!(out, "create: an upload id was given")?;

    let mut completed = Vec::new();
    for (number, body) in [(1, first), (2, second)] {
        let part = s3
            .upload_part()
            .bucket(BUCKET)
            .key("big/archive.bin")
            .upload_id(upload_id)
            .part_number(number)
            .body(ByteStream::from(body.to_vec()))
            .send()
            .await?;
        writeln!(out, "upload part {number}: {} bytes", body.len())?;
        completed.push(
            CompletedPart::builder()
                .part_number(number)
                .set_e_tag(part.e_tag().map(str::to_owned))
                .build(),
        );
    }

    let parts = s3
        .list_parts()
        .bucket(BUCKET)
        .key("big/archive.bin")
        .upload_id(upload_id)
        .send()
        .await?;
    for part in parts.parts() {
        writeln!(
            out,
            "list parts: part {} is {} bytes",
            part.part_number().unwrap_or(-1),
            part.size().unwrap_or(-1)
        )?;
    }

    let done = s3
        .complete_multipart_upload()
        .bucket(BUCKET)
        .key("big/archive.bin")
        .upload_id(upload_id)
        .multipart_upload(
            CompletedMultipartUpload::builder()
                .set_parts(Some(completed))
                .build(),
        )
        .send()
        .await?;
    writeln!(out, "complete: done")?;

    let head = s3
        .head_object()
        .bucket(BUCKET)
        .key("big/archive.bin")
        .send()
        .await?;
    writeln!(
        out,
        "head big/archive.bin: {} bytes",
        head.content_length().unwrap_or(-1)
    )?;
    writeln!(
        out,
        "head big/archive.bin: ETag is the completion's: {}",
        head.e_tag().is_some() && head.e_tag() == done.e_tag()
    )?;

    let got = s3
        .get_object()
        .bucket(BUCKET)
        .key("big/archive.bin")
        .send()
        .await?;
    let body = got.body.collect().await?.into_bytes();
    writeln!(
        out,
        "get big/archive.bin: bytes match: {}",
        body.as_ref() == bytes.as_slice()
    )?;

    // A second upload, given up before it is completed.
    let abandoned = s3
        .create_multipart_upload()
        .bucket(BUCKET)
        .key("big/abandoned.bin")
        .send()
        .await?;
    let abandoned_id = abandoned.upload_id().ok_or("no upload id")?;
    s3.upload_part()
        .bucket(BUCKET)
        .key("big/abandoned.bin")
        .upload_id(abandoned_id)
        .part_number(1)
        .body(ByteStream::from(first.to_vec()))
        .send()
        .await?;
    let open = s3.list_multipart_uploads().bucket(BUCKET).send().await?;
    writeln!(out, "uploads open before abort: {}", open.uploads().len())?;
    s3.abort_multipart_upload()
        .bucket(BUCKET)
        .key("big/abandoned.bin")
        .upload_id(abandoned_id)
        .send()
        .await?;
    let open = s3.list_multipart_uploads().bucket(BUCKET).send().await?;
    writeln!(
        out,
        "abort: done; uploads open after: {}",
        open.uploads().len()
    )?;
    match s3
        .head_object()
        .bucket(BUCKET)
        .key("big/abandoned.bin")
        .send()
        .await
    {
        Ok(_) => writeln!(out, "head big/abandoned.bin: there")?,
        Err(e) if e.as_service_error().is_some_and(|s| s.is_not_found()) => {
            writeln!(out, "head big/abandoned.bin: not found")?;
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
