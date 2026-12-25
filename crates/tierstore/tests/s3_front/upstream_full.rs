//! The S3 front over one S3 store with nothing between, as a cold node serves its store, the store
//! being the loopback S3 service: what a client is answered for a write the store refuses for want
//! of room (507, MinIO's answer for a full drive), and for one it fails otherwise (500, 503). A
//! put, the part, the copied part and the completion of a multipart upload, and a copy each reach
//! the store, so each is asked of a store that refuses them all.

use std::fmt::Debug;
use std::sync::Arc;

use aws_sdk_s3::config::http::HttpResponse;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::config::{
    Builder, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_s3::types::{CompletedMultipartUpload, CompletedPart};
use aws_sdk_s3::{Client, Config};
use objstore_s3::Capabilities;
use objstore_s3::s3::fake::{FakeS3, Serving};
use tierstore::server::{Server, ServerConfig};
use tierstore::{S3Backend, SystemClock};
use tokio::net::TcpListener;

use crate::support::{BUCKET, KEY_ID, SECRET};

/// The writes of the store are refused under this prefix; the sources of the copies are outside
/// it.
const REFUSED: &str = "full/";

/// The capabilities the front's backend claims of the loopback service.
const CONDITIONAL: Capabilities = Capabilities {
    conditional_put: true,
    object_lock: false,
};

/// An SDK client of the front at `addr`, configured as `copy.rs` configures it, that sends each
/// request once: a refusal is what the test looks at, and a retry would only repeat it.
fn client(addr: &str) -> Client {
    let settings: Builder = Config::builder()
        .behavior_version_latest()
        .http_client(aws_smithy_http_client::Builder::new().build_http())
        .endpoint_url(format!("http://{addr}"))
        .force_path_style(true)
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::new(KEY_ID, SECRET, None, None, "static"))
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .retry_config(RetryConfig::disabled());
    Client::from_conf(settings.build())
}

/// The HTTP status, the S3 error code and whether `Retry-After` was sent, of a call the front
/// refused.
fn refusal<T: Debug, E: ProvideErrorMetadata + Debug>(
    result: Result<T, SdkError<E, HttpResponse>>,
) -> (u16, String, bool) {
    let error = result.unwrap_err();
    let raw = error.raw_response().expect("an answer");
    let retry_after = raw.headers().get("retry-after").is_some();
    let code = error.code().unwrap_or_default().to_owned();
    (raw.status().as_u16(), code, retry_after)
}

/// A front over the S3 backend of a fresh loopback S3 service, and the SDK client of the front.
async fn front() -> (FakeS3, Client) {
    let fake = FakeS3::start().await;
    let backend = S3Backend::new(fake.config(CONDITIONAL)).expect("a backend");
    let config = ServerConfig::new(BUCKET, KEY_ID, SECRET, Arc::new(SystemClock));
    let server = Server::new(Arc::new(backend), config);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bound");
    let addr = listener.local_addr().expect("an address").to_string();
    tokio::spawn(async move { server.serve(listener).await });
    (fake, client(&addr))
}

/// What the client is answered for each write that reaches a store that answers every request
/// under [`REFUSED`] with `status`, in the order put, part, copied part, completion, copy. The
/// upload, its first part and the source of the copies are made before the store refuses.
async fn answers_while_the_store_answers(status: u16) -> Vec<(&'static str, (u16, String, bool))> {
    let (fake, sdk) = front().await;
    let source = format!("{BUCKET}/src/a");
    let put = |key: &str, body: &[u8]| {
        sdk.put_object()
            .bucket(BUCKET)
            .key(key)
            .body(ByteStream::from(body.to_vec()))
            .send()
    };
    put("src/a", b"the source").await.unwrap();
    let upload_key = format!("{REFUSED}upload");
    let created = sdk
        .create_multipart_upload()
        .bucket(BUCKET)
        .key(&upload_key)
        .send()
        .await
        .unwrap();
    let id = created.upload_id().expect("an upload id").to_owned();
    let part = |number: i32| {
        sdk.upload_part()
            .bucket(BUCKET)
            .key(&upload_key)
            .upload_id(&id)
            .part_number(number)
            .body(ByteStream::from_static(b"a part"))
            .send()
    };
    let first = part(1).await.unwrap();
    let tag = first.e_tag().expect("a tag").to_owned();
    fake.serve_as(Serving::Failing {
        prefix: REFUSED.to_owned(),
        status,
    });

    let mut answers = Vec::new();
    let refused = put(&format!("{REFUSED}put"), b"bytes").await;
    answers.push(("put", refusal(refused)));
    answers.push(("part", refusal(part(2).await)));
    let copied = sdk
        .upload_part_copy()
        .bucket(BUCKET)
        .key(&upload_key)
        .upload_id(&id)
        .part_number(3)
        .copy_source(&source)
        .send()
        .await;
    answers.push(("copied part", refusal(copied)));
    let parts = CompletedMultipartUpload::builder()
        .parts(CompletedPart::builder().part_number(1).e_tag(tag).build())
        .build();
    let completed = sdk
        .complete_multipart_upload()
        .bucket(BUCKET)
        .key(&upload_key)
        .upload_id(&id)
        .multipart_upload(parts)
        .send()
        .await;
    answers.push(("completion", refusal(completed)));
    let copy = sdk
        .copy_object()
        .bucket(BUCKET)
        .key(format!("{REFUSED}copy"))
        .copy_source(&source)
        .send()
        .await;
    answers.push(("copy", refusal(copy)));
    answers
}

/// Each of the five writes, answered `answer`.
fn each(answer: (u16, &str, bool)) -> Vec<(&'static str, (u16, String, bool))> {
    let (status, code, retry_after) = answer;
    ["put", "part", "copied part", "completion", "copy"]
        .into_iter()
        .map(|write| (write, (status, code.to_owned(), retry_after)))
        .collect()
}

/// Asserts that a store that refuses writes for want of room (507, as MinIO answers for a drive
/// below its free-space floor) has each write of the client (a put, a part, a copied part, a
/// completion and a copy) answered 507 `XMinioStorageFull` without `Retry-After`: the client is
/// told the store is full, so that one that makes room when it is (by deleting what it holds) can.
/// Catches the 507 of the store answered 503 `SlowDown`, which such a client takes for a store that
/// is down for a moment and only retries.
#[tokio::test]
async fn a_full_store_is_answered_507_for_every_write() {
    let answers = answers_while_the_store_answers(507).await;
    assert_eq!(answers, each((507, "XMinioStorageFull", false)));
}

/// Asserts that a store that answers writes `500 InternalError` has each write of the client
/// answered 503 `ServiceUnavailable` without `Retry-After`, as before: a 500 is a failure a retry
/// may get past, and no 507. SeaweedFS's S3 gateway answers a write that finds no writable volume
/// that way too (with the same generic text as any other 500), so the front cannot tell its full
/// store from a failing one, and answers it as a failing one.
#[tokio::test]
async fn a_store_that_answers_500_is_answered_503_for_every_write() {
    let answers = answers_while_the_store_answers(500).await;
    assert_eq!(answers, each((503, "ServiceUnavailable", false)));
}

/// Asserts that a store that throttles writes (`503 SlowDown`) has each write of the client
/// answered 503 `ServiceUnavailable`, as before: a store that is busy is no full store.
#[tokio::test]
async fn a_store_that_answers_503_is_answered_503_for_every_write() {
    let answers = answers_while_the_store_answers(503).await;
    assert_eq!(answers, each((503, "ServiceUnavailable", false)));
}
