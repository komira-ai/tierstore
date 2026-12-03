//! Keys with `pins/` in them, through `Server::handle`: the front gives them no meaning of its own,
//! so a write of one is stored and read back as a write of any other key is, whatever its body.

use hyper::StatusCode;

use crate::server::testing::{BUCKET, Rig};

const MEBIBYTE: u64 = 1 << 20;

/// The SHA-1 of no bytes, in lower-case hex: the pin of a key `pins/sha1/<hex>`.
const SHA1_HEX: &str = "da39a3ee5e6b4b0d3255bfef95601890afd80709";

/// The SHA-256 of no bytes: a body that names `cas/l/<it>`, a blob no test here stores.
const UNSTORED_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn uri(key: &str) -> String {
    format!("/{BUCKET}/{key}")
}

/// The body the front reads back for `key`, or `None` if it holds no such key.
async fn read(rig: &Rig, key: &str) -> Option<String> {
    let got = rig.get(key, None).await;
    (got.status == StatusCode::OK).then_some(got.body)
}

/// Asserts that a `PUT` of `pins/sha1/<hex>` whose body names a blob the store does not hold is
/// answered 200 and reads back its body, at the top of the bucket, under `ns/shared/` and under
/// `ns/private/<principal>/`. Catches a front that checks such a key against a blob.
#[tokio::test(start_paused = true)]
async fn a_put_under_pins_naming_no_stored_blob_is_stored_and_read_back() {
    let rig = Rig::new(MEBIBYTE).await;
    for prefix in ["", "ns/shared/", "ns/private/alice/"] {
        let key = format!("{prefix}pins/sha1/{SHA1_HEX}");
        let reply = rig.call("PUT", &key, UNSTORED_SHA256.as_bytes()).await;
        assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
        assert_eq!(
            read(&rig, &key).await.as_deref(),
            Some(UNSTORED_SHA256),
            "{key}"
        );
    }
}

/// Asserts that a key under `pins/` of any shape takes a body of any bytes: a kind no hash has, a
/// pin that is not hex, an upper-case pin, a segment more and no pin at all, each with a body that
/// is no SHA-256 (empty, a trailing newline, free text). Catches a front that refuses such a key or
/// body by its form.
#[tokio::test(start_paused = true)]
async fn a_key_under_pins_of_any_shape_takes_any_body() {
    let rig = Rig::new(MEBIBYTE).await;
    let upper = SHA1_HEX.to_uppercase();
    let keys = [
        format!("pins/md5/{SHA1_HEX}"),
        "pins/sha1/not-hex".to_owned(),
        format!("pins/sha1/{upper}"),
        format!("pins/sha1/{SHA1_HEX}/more"),
        "pins/sha512/".to_owned(),
    ];
    let bodies: [&[u8]; 3] = [b"", b"a line\n", b"any bytes at all"];
    for (key, body) in keys.iter().zip(bodies.iter().cycle()) {
        let reply = rig.call("PUT", key, body).await;
        assert_eq!(reply.status, StatusCode::OK, "{key}: {}", reply.body);
        let want = String::from_utf8_lossy(body).into_owned();
        assert_eq!(read(&rig, key).await, Some(want), "{key}");
    }
}

/// One request of a run: the method, what follows the key in the path, the extra headers, the body.
type Step<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)], &'a [u8]);

/// The status of each step of a run of writes to `key`, each step the request a client could send:
/// a first `PUT`, the same `PUT` again, a create-only `PUT` of another body, a `PUT` with
/// `If-Match`, a copy from `source`, and the start of a multipart upload; then the body it reads.
async fn writes(rig: &Rig, key: &str, source: &str) -> (Vec<u16>, Option<String>) {
    let copy = format!("/{BUCKET}/{source}");
    let steps: [Step<'_>; 6] = [
        ("PUT", "", &[], b"first"),
        ("PUT", "", &[], b"first"),
        ("PUT", "", &[("if-none-match", "*")], b"second"),
        ("PUT", "", &[("if-match", "\"abc\"")], b"third"),
        ("PUT", "", &[("x-amz-copy-source", copy.as_str())], b""),
        ("POST", "?uploads", &[], b""),
    ];
    let mut statuses = Vec::new();
    for (method, query, extra, body) in steps {
        let path = format!("{}{query}", uri(key));
        let reply = rig.send(method, &path, extra, body).await;
        statuses.push(reply.status.as_u16());
    }
    (statuses, read(rig, key).await)
}

/// Asserts that every write a client could send to `pins/sha1/<hex>` (a repeat, a create-only
/// overwrite, `If-Match`, a copy, a multipart start) is answered as the same write to a key
/// without `pins/` in it, and leaves the same body. Catches a front that sends such a key down a
/// path of its own.
#[tokio::test(start_paused = true)]
async fn a_key_under_pins_is_answered_as_any_other_key() {
    let rig = Rig::new(MEBIBYTE).await;
    let source = "sources/blob";
    let put = rig.put(source, b"copied bytes").await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.body);
    let plain = writes(&rig, &format!("data/sha1/{SHA1_HEX}"), source).await;
    let pinned = writes(&rig, &format!("pins/sha1/{SHA1_HEX}"), source).await;
    assert_eq!(pinned, plain);
}
