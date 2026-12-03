//! The bench's requests against the loopback S3 service of `objstore-s3`.

use objstore_s3::Capabilities;
use objstore_s3::s3::fake::FakeS3;

use super::*;

fn store_of(fake: &FakeS3) -> S3Store {
    fake.store(Capabilities {
        conditional_put: false,
        object_lock: false,
    })
}

/// Asserts that an object written with `put` is read back whole by `get` as its bytes, in
/// pieces of 256 KiB (a body that is not a whole number of pieces too), and that a read of a
/// key that is not there, of another object's bytes and of another length each fail naming the
/// key and what was wrong.
#[tokio::test]
async fn a_put_is_read_back_whole_and_a_wrong_read_is_named() {
    let fake = FakeS3::start().await;
    let store = store_of(&fake);
    let len = PIECE * 2 + 5;
    let seed = data::seed_of("cas/bench/x");
    let bytes = Bytes::from(data::object(seed, len));
    let key = key("cas/bench/x").unwrap();
    put(&store, &key, &bytes).await.unwrap();
    assert_eq!(fake.object_len(&key), Some(len as u64));
    get(&store, &key, seed, len as u64).await.unwrap();

    let absent = self::key("cas/bench/none").unwrap();
    let refused = get(&store, &absent, seed, 1).await.unwrap_err();
    assert!(refused.starts_with("GET cas/bench/none: "), "{refused}");
    let other = get(&store, &key, seed ^ 1, len as u64).await.unwrap_err();
    assert!(
        other.starts_with("GET cas/bench/x: the byte at "),
        "{other}"
    );
    let longer = get(&store, &key, seed, len as u64 + 1).await.unwrap_err();
    assert!(
        longer.contains(&format!("the object has {}", len + 1)),
        "{longer}"
    );
    let empty = Bytes::new();
    put(&store, &self::key("cas/bench/e").unwrap(), &empty)
        .await
        .unwrap();
}

/// Asserts that a PUT the store refuses (a service that answers 503) fails naming the key, and
/// that a key the store does not take is refused before a request is made.
#[tokio::test]
async fn a_put_that_is_refused_and_a_bad_key_are_named() {
    let fake = FakeS3::start().await;
    fake.serve_as(objstore_s3::s3::fake::Serving::Failing {
        prefix: String::new(),
        status: 503,
    });
    let store = store_of(&fake);
    let refused = put(
        &store,
        &key("cas/bench/y").unwrap(),
        &Bytes::from_static(b"abc"),
    )
    .await
    .unwrap_err();
    assert!(refused.starts_with("PUT cas/bench/y: "), "{refused}");
    let bad = key("").unwrap_err();
    assert!(bad.starts_with("the key : "), "{bad}");
}

/// Asserts the check of a read's size: it passes when the answer said the object's length or said
/// none and as many bytes came, and fails naming the key, the count that came, what the answer
/// said and the length when the answer said another size, or when other bytes than the object's
/// length came whatever the answer said.
#[test]
fn a_read_whose_size_or_bytes_differ_from_the_object_is_named() {
    let key = key("cas/bench/z").unwrap();
    check_size(&key, Some(10), 10, 10).unwrap();
    check_size(&key, None, 10, 10).unwrap();
    assert_eq!(
        check_size(&key, Some(11), 10, 10).unwrap_err(),
        "GET cas/bench/z: 10 bytes came, the answer said Some(11), the object has 10"
    );
    assert_eq!(
        check_size(&key, Some(10), 9, 10).unwrap_err(),
        "GET cas/bench/z: 9 bytes came, the answer said Some(10), the object has 10"
    );
    assert_eq!(
        check_size(&key, None, 12, 10).unwrap_err(),
        "GET cas/bench/z: 12 bytes came, the answer said None, the object has 10"
    );
}
