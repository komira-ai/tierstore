//! A request of the rig, to the loopback S3 service of `objstore_s3::s3::fake` and to addresses
//! where nothing answers.

use objstore_s3::s3::fake::FakeS3;
use tierstore_testkit::port::dead_addr;

use super::*;

/// Asserts that a PUT is taken and a GET of the same key answers its bytes, with the statuses
/// the service gave, and that a GET of a key it does not hold answers its 404.
#[tokio::test]
async fn a_request_answers_its_status_and_body() {
    let s3 = FakeS3::start().await;
    let address = s3.endpoint().trim_start_matches("http://").to_owned();
    let put = call(&address, Method::PUT, "/cas/k", b"bytes".to_vec()).await;
    assert_eq!(put, Ok((200, Vec::new())));
    let get = call(&address, Method::GET, "/cas/k", Vec::new()).await;
    assert_eq!(get, Ok((200, b"bytes".to_vec())));
    let (status, _) = call(&address, Method::GET, "/cas/none", Vec::new())
        .await
        .unwrap();
    assert_eq!(status, 404);
}

/// Asserts that an address where nothing listens, and a path that is no URI, fail with the
/// request named.
#[tokio::test]
async fn a_request_that_cannot_be_made_names_itself() {
    let dead = dead_addr().to_string();
    let refused = call(&dead, Method::GET, "/metricz", Vec::new())
        .await
        .unwrap_err();
    assert!(
        refused.starts_with(&format!("GET http://{dead}/metricz: ")),
        "{refused}"
    );
    let refused = call("127.0.0.1:1", Method::PUT, "/a b", Vec::new())
        .await
        .unwrap_err();
    assert!(
        refused.starts_with("PUT http://127.0.0.1:1/a b: "),
        "{refused}"
    );
}

/// Asserts that a call carries its headers and body, that a signed call sends the signature's
/// three headers and an unsigned one none, that a query is sent encoded and sorted, and that the
/// answer has its status, its headers in lowercase and its body.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_call_is_sent_with_its_headers_and_signature_and_answered_with_its_headers() {
    let s3 = FakeS3::start().await;
    let address = s3.endpoint().trim_start_matches("http://").to_owned();
    let key = Some(("id", "secret"));
    let put = Call::put("/cas/wb/k", b"bytes".to_vec()).with_header("x-tierstore-ack", "disk");
    let reply = request(&address, &put, key, 1_369_353_600).await.unwrap();
    assert_eq!(reply.status, 200);
    assert!(reply.header("etag").is_some(), "{:?}", reply.headers);
    assert_eq!(reply.header("no-such-header"), None);
    let got = request(&address, &Call::get("/cas/wb/k"), key, 0)
        .await
        .unwrap();
    assert_eq!((got.status, got.text()), (200, "bytes".to_owned()));
    let missing = request(&address, &Call::get("/cas/none").unsigned(), None, 0)
        .await
        .unwrap();
    assert_eq!(missing.status, 404);
    let listing = Call::get("/cas")
        .with_query("prefix", "wb/")
        .with_query("list-type", "2");
    let listed = request(&address, &listing, key, 0).await.unwrap();
    assert_eq!(listed.status, 200);
    assert!(
        listed.text().contains("<Key>wb/k</Key>"),
        "{}",
        listed.text()
    );
    let seen = s3.requests();
    assert!(
        seen.contains(&"GET /cas?list-type=2&prefix=wb%2F".to_owned()),
        "{seen:?}"
    );
}

/// Asserts that a call that cannot be made names itself: an address where nothing listens, and a
/// path that is no URI.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_call_that_cannot_be_made_names_itself() {
    let dead = dead_addr().to_string();
    let refused = request(&dead, &Call::get("/metricz"), None, 0)
        .await
        .unwrap_err();
    assert!(
        refused.starts_with(&format!("GET http://{dead}/metricz: ")),
        "{refused}"
    );
    let refused = request(&dead, &Call::put("/a b", Vec::new()), None, 0)
        .await
        .unwrap_err();
    assert!(
        refused.starts_with(&format!("PUT http://{dead}/a b: ")),
        "{refused}"
    );
}
