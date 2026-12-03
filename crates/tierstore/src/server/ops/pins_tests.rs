//! Pin index entries written through `Server::handle`: the front stores an entry only once the blob
//! it names hashes to the pin, whichever key signs the write (`ops::pins`).

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, StatusCode};
use ring::digest::{Algorithm, SHA1_FOR_LEGACY_USE_ONLY, SHA256, SHA512, digest};

use crate::server::presign::Grant;
use crate::server::presign::presign_url;
use crate::server::presign::tests::{SECRET as PRESIGN_SECRET, access, request};
use crate::server::testing::{BUCKET, Reply, Rig};
use crate::server::{Prefixes, PresignKey, ScopedKey, ServerConfig};
use crate::{Backend as _, Error, Op};

const MEBIBYTE: u64 = 1 << 20;

/// The bytes of the download the tests pin.
const BLOB: &[u8] = b"the bytes of a pinned download";

/// A key such as the job agent's: it reads and creates under `pins/` and `cas/l/`, nothing else.
const AGENT: (&str, &str) = ("agent-key", "agent-secret-0123456789");

/// The presigning key of the tests, whose URLs create under `pins/`.
const PRESIGN: &str = "pins-presign";

fn hex_of(algorithm: &'static Algorithm, bytes: &[u8]) -> String {
    hex::encode(digest(algorithm, bytes))
}

/// The SHA-256 of `bytes` in hex: the name of their blob, and the value of an entry.
fn sha256(bytes: &[u8]) -> String {
    hex_of(&SHA256, bytes)
}

fn sha512(bytes: &[u8]) -> String {
    hex_of(&SHA512, bytes)
}

fn sha1(bytes: &[u8]) -> String {
    hex_of(&SHA1_FOR_LEGACY_USE_ONLY, bytes)
}

fn uri(key: &str) -> String {
    format!("/{BUCKET}/{key}")
}

fn outcome(reply: &Reply) -> (u16, String) {
    (reply.status.as_u16(), reply.code())
}

fn not_verified() -> (u16, String) {
    (409, "PinNotVerified".to_owned())
}

fn invalid_argument() -> (u16, String) {
    (400, "InvalidArgument".to_owned())
}

fn invalid_request() -> (u16, String) {
    (400, "InvalidRequest".to_owned())
}

/// A rig with the agent's key and the presigning key, changed by `change`.
async fn rig_with(change: impl FnOnce(&mut ServerConfig)) -> Rig {
    Rig::with(MEBIBYTE, |config| {
        let prefixes = Prefixes {
            read: &["pins/", "cas/l/"],
            write: &["pins/", "cas/l/"],
            delete: &[],
        };
        config.scoped_keys = vec![ScopedKey::new(AGENT.0, AGENT.1, &prefixes).unwrap()];
        let grant = Grant {
            prefix: "pins/".to_owned(),
            max_expires_secs: 600,
            max_object_bytes: MEBIBYTE,
        };
        config.presign_keys = vec![PresignKey::new(PRESIGN, PRESIGN_SECRET, grant).unwrap()];
        change(config);
    })
    .await
}

/// A rig that holds the blob `BLOB` as `cas/l/<its SHA-256>`.
async fn rig() -> Rig {
    let rig = rig_with(|_| {}).await;
    stored(&rig, BLOB).await;
    rig
}

/// Puts `bytes` as their blob through the front.
async fn stored(rig: &Rig, bytes: &[u8]) {
    let blob = rig.put(&format!("cas/l/{}", sha256(bytes)), bytes).await;
    assert_eq!(blob.status, StatusCode::OK, "{}", blob.body);
}

/// A `PUT` of the entry `key` with `value` by the full key, with no `If-None-Match`.
async fn write(rig: &Rig, key: &str, value: &str) -> Reply {
    rig.call("PUT", key, value.as_bytes()).await
}

/// The value the front reads back for `key`, or `None` if it holds no such key.
async fn read(rig: &Rig, key: &str) -> Option<String> {
    let got = rig.get(key, None).await;
    (got.status == StatusCode::OK).then_some(got.body)
}

/// Asserts that an entry whose pin is not the hash of the blob it names is refused 409
/// `PinNotVerified`, naming the hash the blob has, and that nothing is stored, under each kind, in
/// each namespace and whether or not the write has `If-None-Match: *`. It fails on a front that
/// takes an entry unverified.
#[tokio::test(start_paused = true)]
async fn a_wrong_pin_is_refused_and_nothing_is_stored() {
    let rig = rig().await;
    let value = sha256(BLOB);
    let other = b"the bytes a pin was made of";
    for (kind, pin, got) in [
        ("sha512", sha512(other), sha512(BLOB)),
        ("sha1", sha1(other), sha1(BLOB)),
        ("sha256", sha256(other), sha256(BLOB)),
    ] {
        for prefix in ["", "ns/shared/", "ns/private/alice/"] {
            let key = format!("{prefix}pins/{kind}/{pin}");
            for extra in [&[][..], &[("if-none-match", "*")][..]] {
                let reply = rig.send("PUT", &uri(&key), extra, value.as_bytes()).await;
                assert_eq!(outcome(&reply), not_verified(), "{key}: {}", reply.body);
                let blob = format!("cas/l/{value}");
                let said =
                    format!("The blob {blob} hashes to {kind} {got}, not to the pin {kind} {pin}.");
                assert!(reply.body.contains(&said), "{key}: {}", reply.body);
                assert_eq!(read(&rig, &key).await, None, "{key}");
            }
        }
    }
}

/// Asserts that an entry is stored when its blob hashes to the pin: a `sha512` and a `sha1` pin, a
/// `sha256` pin (which needs no entry, and is taken all the same), at the top of the bucket and in
/// both namespaces; the answer has the `ETag` a HEAD gives, and a GET reads back the value.
#[tokio::test(start_paused = true)]
async fn an_entry_whose_blob_hashes_to_the_pin_is_stored() {
    let rig = rig().await;
    let value = sha256(BLOB);
    for (kind, pin) in [
        ("sha512", sha512(BLOB)),
        ("sha1", sha1(BLOB)),
        ("sha256", sha256(BLOB)),
    ] {
        for prefix in ["", "ns/shared/", "ns/private/alice/"] {
            let key = format!("{prefix}pins/{kind}/{pin}");
            let reply = write(&rig, &key, &value).await;
            assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
            let head = rig.call("HEAD", &key, b"").await;
            assert_eq!(reply.header("etag"), head.header("etag"), "{key}");
            assert_eq!(read(&rig, &key).await.as_deref(), Some(value.as_str()));
        }
    }
}

/// Asserts that an entry that names a blob the store does not hold is refused 409, saying so, and
/// is not stored.
#[tokio::test(start_paused = true)]
async fn an_entry_for_a_missing_blob_is_refused() {
    let rig = rig_with(|_| {}).await;
    let key = format!("pins/sha512/{}", sha512(BLOB));
    let value = sha256(BLOB);
    let reply = write(&rig, &key, &value).await;
    assert_eq!(outcome(&reply), not_verified(), "{}", reply.body);
    let said = format!("The blob cas/l/{value} that the entry names is not in the store.");
    assert!(reply.body.contains(&said), "{}", reply.body);
    assert_eq!(read(&rig, &key).await, None);
}

/// Asserts that a second write of the value an entry holds is answered 200 with the same `ETag` and
/// changes nothing, with or without `If-None-Match: *`, and that a write of another value whose
/// blob verifies it too is 412 `PreconditionFailed` and leaves the first value.
#[tokio::test(start_paused = true)]
async fn a_second_identical_write_is_a_no_op_and_another_value_is_refused() {
    let rig = rig().await;
    let key = format!("pins/sha512/{}", sha512(BLOB));
    let value = sha256(BLOB);
    let first = write(&rig, &key, &value).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    for extra in [&[][..], &[("if-none-match", "*")][..]] {
        let again = rig.send("PUT", &uri(&key), extra, value.as_bytes()).await;
        assert_eq!(again.status, StatusCode::OK, "{}", again.body);
        assert_eq!(again.header("etag"), first.header("etag"));
    }
    assert_eq!(read(&rig, &key).await.as_deref(), Some(value.as_str()));
    // A `sha256` pin is its own key: the entry of BLOB's pin names a blob of BLOB, so the only
    // other value one key can verify is under a hash that two blobs share. Store the entry of the
    // pin of `other` with BLOB's value by hand, as a release without the check would have, and
    // write the value that does verify it.
    let other = b"other bytes";
    stored(&rig, other).await;
    let held = format!("pins/sha1/{}", sha1(other));
    rig.hot_mem
        .put(&held, Bytes::from(value.clone()))
        .await
        .unwrap();
    let replaced = write(&rig, &held, &sha256(other)).await;
    assert_eq!(outcome(&replaced), (412, "PreconditionFailed".to_owned()));
    assert_eq!(read(&rig, &held).await.as_deref(), Some(value.as_str()));
}

/// Asserts that a key such as the job agent's, which may create under `pins/`, has its entry
/// stored only when the front's own hash of the blob is the pin: the same key's wrong pin is 409
/// and nothing is stored. The check is the gate, not the key.
#[tokio::test(start_paused = true)]
async fn an_agent_key_writes_an_entry_only_when_the_hash_check_passes() {
    let rig = rig().await;
    let value = sha256(BLOB);
    let wrong = format!("pins/sha512/{}", sha512(b"not the blob"));
    let refused = rig
        .send_as(AGENT, "PUT", &uri(&wrong), &[], value.as_bytes())
        .await;
    assert_eq!(outcome(&refused), not_verified(), "{}", refused.body);
    assert_eq!(read(&rig, &wrong).await, None);
    let right = format!("pins/sha512/{}", sha512(BLOB));
    let stored = rig
        .send_as(AGENT, "PUT", &uri(&right), &[], value.as_bytes())
        .await;
    assert_eq!(stored.status, StatusCode::OK, "{}", stored.body);
    assert_eq!(read(&rig, &right).await.as_deref(), Some(value.as_str()));
}

/// A `PUT` of `key` with `body` through a URL presigned for it.
async fn presigned(rig: &Rig, key: &str, body: &str) -> Reply {
    let url = presign_url("PUT", &access(PRESIGN), &request(key, 300), &[]).unwrap();
    let rest = url.split_once("://").unwrap().1;
    let at = rest.find('/').unwrap();
    let put = Request::builder()
        .method("PUT")
        .uri(&rest[at..])
        .header("host", &rest[..at])
        .body(Full::new(Bytes::from(body.to_owned())))
        .unwrap();
    rig.send_raw(put).await
}

/// Asserts that a presigned URL writes an entry under the same check: a wrong pin is 409 and not
/// stored, a right one is stored in the hot tier.
#[tokio::test(start_paused = true)]
async fn a_presigned_entry_is_checked_and_stored_in_the_hot_tier() {
    let rig = rig().await;
    let value = sha256(BLOB);
    let wrong = format!("pins/sha512/{}", sha512(b"not the blob"));
    let refused = presigned(&rig, &wrong, &value).await;
    assert_eq!(outcome(&refused), not_verified(), "{}", refused.body);
    assert_eq!(read(&rig, &wrong).await, None);
    let right = format!("pins/sha512/{}", sha512(BLOB));
    let reply = presigned(&rig, &right, &value).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let held = rig.hot_mem.get(&right, None).await.unwrap();
    assert_eq!(held, Bytes::from(value));
}

/// Asserts that a key under `pins/` that is not an entry's is refused 400 `InvalidArgument` before
/// anything is read, and nothing is stored: a kind that is not one of the three, a hash of the
/// wrong length for its kind, upper-case hex, a hash that is not hex, a missing hash, more path,
/// and an empty principal. A key that only has `pins/` deeper in its path is no entry, and is
/// stored as any object is.
#[tokio::test(start_paused = true)]
async fn a_key_under_pins_that_is_not_an_entry_is_refused() {
    let rig = rig().await;
    let value = sha256(BLOB);
    let pin = sha512(BLOB);
    let short = &pin[..127];
    let upper = pin.to_uppercase();
    let not_hex = format!("g{}", &pin[1..]);
    let keys = [
        format!("pins/md5/{}", &pin[..32]),
        format!("pins/sha512/{short}"),
        format!("pins/sha512/{pin}0"),
        format!("pins/sha1/{}", &pin[..64]),
        format!("pins/sha512/{upper}"),
        format!("pins/sha512/{not_hex}"),
        "pins/sha512".to_owned(),
        "pins/sha512/".to_owned(),
        format!("pins/sha512/{pin}/more"),
        format!("ns/shared/pins/sha256/{pin}"),
        format!("ns/private//pins/sha512/{pin}"),
    ];
    for key in keys {
        let reply = write(&rig, &key, &value).await;
        assert_eq!(outcome(&reply), invalid_argument(), "{key}: {}", reply.body);
        assert_eq!(read(&rig, &key).await, None, "{key}");
    }
    // A principal is a key segment like any other: one a listing cannot carry, or one that makes
    // the key longer than S3 takes, is refused as the key of any put is.
    let control = format!("ns/private/a%01b/pins/sha512/{pin}");
    let reply = write(&rig, &control, &value).await;
    assert_eq!(outcome(&reply), invalid_argument(), "{}", reply.body);
    let long = format!("ns/private/{}/pins/sha512/{pin}", "p".repeat(1000));
    let reply = write(&rig, &long, &value).await;
    assert_eq!(
        outcome(&reply),
        (400, "KeyTooLongError".to_owned()),
        "{}",
        reply.body
    );
    for key in [
        "data/pins/sha512/x",
        "ns/other/pins/sha512/x",
        "ns/private/alice",
    ] {
        let reply = write(&rig, key, "anything").await;
        assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
    }
}

/// Asserts that a body that is not the SHA-256 of a blob in lower-case hex is refused 400
/// `InvalidArgument` and nothing is stored: shorter and longer bodies (refused by their length
/// before they are read), a trailing newline, upper-case hex, and 64 characters that are not hex.
#[tokio::test(start_paused = true)]
async fn a_body_that_is_not_a_sha256_is_refused() {
    let rig = rig().await;
    let key = format!("pins/sha512/{}", sha512(BLOB));
    let value = sha256(BLOB);
    let bodies = [
        String::new(),
        value[..63].to_owned(),
        format!("{value}\n"),
        value.to_uppercase(),
        format!("z{}", &value[1..]),
    ];
    for body in bodies {
        let reply = write(&rig, &key, &body).await;
        assert_eq!(
            outcome(&reply),
            invalid_argument(),
            "{body:?}: {}",
            reply.body
        );
        assert_eq!(read(&rig, &key).await, None, "{body:?}");
    }
}

/// Asserts that an entry is written by one `PUT` and never replaced: a copy, the start of a
/// multipart upload, a part, a completion and a `PUT` with `If-Match` are 400 `InvalidRequest`, an
/// `If-None-Match` other than `*` is 501 as for any put, and nothing is stored.
#[tokio::test(start_paused = true)]
async fn an_entry_is_written_by_one_put_only() {
    let rig = rig().await;
    let key = format!("pins/sha512/{}", sha512(BLOB));
    let value = sha256(BLOB);
    let source = format!("/{BUCKET}/cas/l/{value}");
    let copy = rig
        .send("PUT", &uri(&key), &[("x-amz-copy-source", &source)], b"")
        .await;
    assert_eq!(outcome(&copy), invalid_request(), "{}", copy.body);
    for (method, query) in [
        ("POST", "?uploads"),
        ("PUT", "?partNumber=1&uploadId=1"),
        ("POST", "?uploadId=1"),
    ] {
        let path = format!("{}{query}", uri(&key));
        let reply = rig.send(method, &path, &[], value.as_bytes()).await;
        assert_eq!(
            outcome(&reply),
            invalid_request(),
            "{method} {query}: {}",
            reply.body
        );
    }
    let swap = rig
        .send(
            "PUT",
            &uri(&key),
            &[("if-match", "\"abc\"")],
            value.as_bytes(),
        )
        .await;
    assert_eq!(outcome(&swap), invalid_request(), "{}", swap.body);
    let other = rig
        .send(
            "PUT",
            &uri(&key),
            &[("if-none-match", "\"abc\"")],
            value.as_bytes(),
        )
        .await;
    assert_eq!(other.status, StatusCode::NOT_IMPLEMENTED, "{}", other.body);
    assert_eq!(read(&rig, &key).await, None);
}

/// Asserts `server.pin_verify_max_bytes`: a blob of exactly the cap is read and its entry stored,
/// and a blob one byte longer is refused 409 naming the setting, with nothing stored.
#[tokio::test(start_paused = true)]
async fn a_blob_longer_than_the_cap_is_refused() {
    let cap = BLOB.len() as u64;
    let rig = rig_with(|config| config.pin_verify_max_bytes = cap).await;
    stored(&rig, BLOB).await;
    let within = format!("pins/sha512/{}", sha512(BLOB));
    let reply = write(&rig, &within, &sha256(BLOB)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let longer = [BLOB, b"!"].concat();
    stored(&rig, &longer).await;
    let over = format!("pins/sha512/{}", sha512(&longer));
    let reply = write(&rig, &over, &sha256(&longer)).await;
    assert_eq!(outcome(&reply), not_verified(), "{}", reply.body);
    let said = format!("is longer than server.pin_verify_max_bytes ({cap} bytes)");
    assert!(reply.body.contains(&said), "{}", reply.body);
    assert_eq!(read(&rig, &over).await, None);
}

/// Asserts that the read of the blob holds a read permit of the front: with none free the entry is
/// answered 503 `SlowDown` and not stored.
#[tokio::test(start_paused = true)]
async fn an_entry_waits_for_no_read_permit() {
    let rig = rig_with(|config| config.max_concurrent_reads = 0).await;
    let key = format!("pins/sha512/{}", sha512(BLOB));
    let reply = write(&rig, &key, &sha256(BLOB)).await;
    assert_eq!(
        outcome(&reply),
        (503, "SlowDown".to_owned()),
        "{}",
        reply.body
    );
    assert_eq!(rig.hot_mem.get(&key, None).await.ok(), None);
}

/// Asserts that a read of the blob that fails for a reason other than its absence is answered as
/// that failure (a 5xx), not as a verdict on the pin, and stores nothing; and that a failed write of
/// the entry is answered as its failure too.
#[tokio::test(start_paused = true)]
async fn a_failed_read_or_write_is_its_own_failure() {
    let rig = rig().await;
    let key = format!("pins/sha512/{}", sha512(BLOB));
    let value = sha256(BLOB);
    for tier in [&rig.hot, &rig.cold] {
        tier.fail_next_on(
            Op::Get,
            "cas/l/",
            Error::Other("the disk went away".to_owned()),
        );
    }
    let reply = write(&rig, &key, &value).await;
    assert!(
        reply.status.is_server_error(),
        "{}: {}",
        reply.status,
        reply.body
    );
    assert_ne!(reply.code(), "PinNotVerified", "{}", reply.body);
    assert_eq!(read(&rig, &key).await, None);
    rig.hot.fail_next_on(
        Op::Put,
        "pins/",
        Error::Other("the disk went away".to_owned()),
    );
    let reply = write(&rig, &key, &value).await;
    assert!(
        reply.status.is_server_error(),
        "{}: {}",
        reply.status,
        reply.body
    );
}
