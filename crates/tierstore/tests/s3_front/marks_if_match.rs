//! `If-Match` on a put through the S3 front over two tiers whose proxy shows write tokens as
//! `ETag`s (`hot_store.token_etags`, `docs/design/hot-tier-at-store-speed.md` section 6): the tag
//! a client is given by a put, a HEAD and a GET is the object's write token, and a put with
//! `If-Match` on it replaces the object.

use tierstore::{Backend, Op};

use crate::raw::call;
use crate::support::Harness;

/// The key of the tests.
const K: &str = "builds/k";

/// The `ETag` header of an answer, quotes included.
fn etag(response: &reqwest::Response) -> String {
    response.headers()["etag"].to_str().unwrap().to_owned()
}

/// Asserts that, with `token_etags` on, the `ETag` of a put's answer, of a HEAD and of a GET is
/// the write token the hot store keeps with the object (quoted); that a put with `If-Match` on it
/// is 200 and its `ETag` is the new object's token; that a put on the old token is then 412, one of
/// a key no tier holds 404, and that neither writes: the key holds the bytes of the one that
/// succeeded.
/// Catches: a front that compares the client's tag with the tier's tag and not the token, and an
/// answer whose `ETag` a later `If-Match` cannot use.
#[tokio::test]
async fn an_if_match_put_through_the_front_replaces_on_the_token_it_was_shown() {
    let h = Harness::start_marks(|proxy| proxy.marks_put.token_etags = true, |_| {}).await;
    let put = call(&h, "PUT", K, &[], &[], b"one").await;
    assert_eq!(put.status(), 200);
    let token = h.hot_mem.head(K).await.unwrap().write_token.unwrap();
    let shown = format!("\"{token}\"");
    assert_eq!(etag(&put), shown);
    let head = call(&h, "HEAD", K, &[], &[], b"").await;
    assert_eq!(etag(&head), shown);
    let get = call(&h, "GET", K, &[], &[], b"").await;
    assert_eq!(etag(&get), shown);

    let swapped = call(&h, "PUT", K, &[], &[("if-match", shown.as_str())], b"two").await;
    assert_eq!(swapped.status(), 200);
    let new = h.hot_mem.head(K).await.unwrap().write_token.unwrap();
    assert_eq!(etag(&swapped), format!("\"{new}\""));
    assert_eq!(h.hot_mem.get(K, None).await.unwrap(), "two");
    assert_eq!(h.hot.calls_on(Op::PutIfMatch, K), 1);

    let stale = call(&h, "PUT", K, &[], &[("if-match", shown.as_str())], b"six").await;
    assert_eq!(stale.status(), 412);
    let absent = call(
        &h,
        "PUT",
        "builds/absent",
        &[],
        &[("if-match", shown.as_str())],
        b"six",
    );
    assert_eq!(absent.await.status(), 404);
    assert_eq!(h.hot_mem.get(K, None).await.unwrap(), "two");
}
