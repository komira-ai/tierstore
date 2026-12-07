//! The marker a put writes beside its object names that object (`put`, the write token the object
//! is written with), so that the copier can tell whether the object it names has landed: the
//! streamed create-only put and the streamed plain put of a new key, which write the two together,
//! name it; a put whose write carries no token (a held body, a completed upload) and a put over a
//! hot tier that keeps no tokens name nothing, which is the marker of before.

use super::marked_put_rig::{MarkRig, body, chunks};
use crate::{Backend, PutBody, PutClaim};

/// The marker's `put` of `key` and the write token of the hot object of `key`.
async fn names(rig: &MarkRig, key: &str) -> (Option<String>, Option<String>) {
    let marker = rig.marker(key).await.expect("the put left its marker");
    let hot = rig.hot_mem.head(key).await.unwrap();
    (marker.put, hot.write_token)
}

/// Asserts that a streamed create-only put and a streamed plain put of a new key each leave a
/// marker whose `put` is the write token of the object they wrote (32 hex digits), and that two
/// puts name different objects.
/// Catches: a marker that names nothing, or a token other than the one the object carries, which
/// the copier would wait for until `orphan_after`.
#[tokio::test]
async fn a_streamed_put_of_a_new_key_names_its_object_in_its_marker() {
    let rig = MarkRig::new().await;
    let created = rig.proxy.put_stream("s", Some(3), chunks(&["a", "bc"]));
    created.await.unwrap();
    let stream = PutBody::Stream {
        len: Some(1),
        body: chunks(&["v"]),
    };
    let claim = PutClaim { tags: Vec::new() };
    rig.proxy.put_plain("q", stream, &claim).await.unwrap();

    let mut tokens = Vec::new();
    for key in ["s", "q"] {
        let (put, hot) = names(&rig, key).await;
        let put = put.expect("the marker names the put's object");
        assert_eq!(put.len(), 32, "{key}: {put}");
        assert!(put.bytes().all(|b| b.is_ascii_hexdigit()), "{key}: {put}");
        assert_eq!(hot.as_deref(), Some(put.as_str()), "{key}");
        tokens.push(put);
    }
    assert_ne!(tokens[0], tokens[1]);
}

/// Asserts that a put of a held body and a completed multipart upload, whose writes carry no
/// write token, leave the marker they left before: one that names nothing.
#[tokio::test]
async fn a_held_put_and_a_completed_upload_name_no_object() {
    let rig = MarkRig::new().await;
    rig.proxy.put("k", body("v")).await.unwrap();
    let id = rig.proxy.create_upload("u").await.unwrap();
    let part = rig.proxy.upload_part("u", &id, 1, chunks(&["part"]));
    let tag = part.await.unwrap();
    rig.proxy
        .complete_upload("u", &id, &[(1, tag)])
        .await
        .unwrap();

    for key in ["k", "u"] {
        assert_eq!(names(&rig, key).await, (None, None), "{key}");
    }
}

/// Asserts that a streamed put over a hot tier that keeps no write tokens leaves a marker that
/// names nothing, as the copier could never see the token in hot.
/// Catches: a marker naming a token no hot object can carry, which delays every copy by
/// `orphan_after`.
#[tokio::test]
async fn a_put_over_a_hot_tier_that_keeps_no_write_tokens_names_no_object() {
    let rig = MarkRig::tokenless().await;
    let created = rig.proxy.put_stream("s", Some(3), chunks(&["a", "bc"]));
    created.await.unwrap();
    assert_eq!(rig.marker("s").await.unwrap().put, None);
}
