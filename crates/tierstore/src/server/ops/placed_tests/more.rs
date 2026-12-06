//! More of the S3 front under a placement: a file of a large pack read through the engine, the
//! escaping of a link's target, the `response-*` overrides and the date conditions, the paging of
//! a delimited listing, and the time a listing shows.

use hyper::StatusCode;

use super::{Fixture, ROOT, at, link, raw, texts};
use crate::server::local_cache::large::testing::{LargeRig, MIB, generation, object};
use crate::server::local_cache::trees::{CreateRequest, Location, TreeStore, TreesConfig};
use crate::server::testing::{BUCKET, Rig};
use crate::server::time::{http_date, iso8601};
use crate::{BlobSource, NewEntry, NewKind, Op, TreeDigest, TreeLimits, build_tree};

/// Asserts that a GET of a file of a pack too large for `obj/` is served through the engine: the
/// whole file and a range across a cell's edge are its bytes of the pack with the headers of the
/// file, the engine fetched the pack, and the cache's own upstream was asked for it once, by the
/// first read, whose GET learns the pack is large and is dropped for the engine.
#[tokio::test]
async fn a_get_of_a_file_of_a_large_pack_is_served_through_the_engine() {
    let large = LargeRig::new("placed-large");
    let pack = object(3 * MIB, 9);
    large.stored("cas/big", &pack, generation(3));
    let (offset, size) = (
        usize::try_from(MIB / 2).unwrap(),
        2 * usize::try_from(MIB).unwrap() + 5,
    );
    let file = &pack[offset..offset + size];
    let entry = NewEntry {
        path: "data".to_owned(),
        kind: NewKind::File {
            mode: None,
            sha256: TreeDigest::of(file),
            size: size as u64,
            from: Some(BlobSource {
                key: "cas/big".into(),
                offset: offset as u64,
            }),
        },
    };
    let store = TreeStore::open(large.rig.cache.clone(), TreesConfig::default()).unwrap();
    let request = CreateRequest {
        built: build_tree(None, vec![entry], &TreeLimits::default()).unwrap(),
        at: vec![Location::s3(BUCKET, "big/").unwrap()],
        ttl: None,
    };
    store.create(request).unwrap();
    let held = store.clone();
    let rig = Rig::with(1 << 20, move |config| config.trees = Some(held)).await;
    assert!(large.gets().is_empty());
    let whole = raw(&rig, "GET", "big/data", &[]).await;
    assert_eq!(whole.status, StatusCode::OK);
    assert_eq!(whole.body, file);
    assert_eq!(
        whole.header("etag"),
        format!("\"{}\"", TreeDigest::of(file))
    );
    assert!(!large.gets().is_empty());
    let (from, to) = (
        usize::try_from(MIB / 2).unwrap() - 9,
        usize::try_from(MIB / 2).unwrap() + 90,
    );
    let range = format!("bytes={from}-{to}");
    let part = raw(&rig, "GET", "big/data", &[("range", range.as_str())]).await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.body, &file[from..=to]);
    assert_eq!(
        part.header("content-range"),
        format!("bytes {from}-{to}/{size}")
    );
    // The first GET's own GET of the pack, whose answer said the pack is large and was dropped for
    // the engine; the ranged GET finds the pack in the front's book and asks the upstream nothing.
    assert_eq!(large.rig.calls_on(Op::Get, "cas/big"), 1);
}

/// Asserts that every byte of a link's target that is not printable ASCII (a tab, a newline,
/// DEL, a control character), and `%`, is written `%XX` in `x-amz-meta-symlink-target`, and that
/// the printable bytes at both ends of the range (space and `~`) are kept; on GET and HEAD.
#[tokio::test]
async fn a_links_target_is_escaped_at_the_edges_of_printable_ascii() {
    let fx = Fixture::new("placed-escape").await;
    let mut entries = fx.entries();
    entries.push(link("ctl", "a\tb\nc ~!%\u{7f}\u{1f}"));
    fx.place("jobs/3/", entries);
    for method in ["GET", "HEAD"] {
        let reply = raw(&fx.rig, method, "jobs/3/ctl", &[]).await;
        assert_eq!(reply.status, StatusCode::OK, "{method}");
        let target = reply.header("x-amz-meta-symlink-target");
        assert_eq!(target, "a%09b%0Ac ~!%25%7F%1F", "{method}");
    }
}

/// Asserts that the `response-*` parameters set their headers on a GET and a HEAD of a file under
/// a placement, and that a value that is not a header value is `400 InvalidArgument`.
#[tokio::test]
async fn the_response_overrides_set_the_headers_of_a_placed_file() {
    let fx = Fixture::new("placed-overrides").await;
    fx.placed();
    let key =
        at("bin/tool?response-content-type=text%2Fplain&response-content-disposition=attachment");
    for method in ["GET", "HEAD"] {
        let reply = raw(&fx.rig, method, &key, &[]).await;
        assert_eq!(reply.status, StatusCode::OK, "{method}");
        assert_eq!(reply.header("content-type"), "text/plain", "{method}");
        assert_eq!(
            reply.header("content-disposition"),
            "attachment",
            "{method}"
        );
    }
    let bad = raw(
        &fx.rig,
        "GET",
        &at("bin/tool?response-content-type=a%0Ab"),
        &[],
    )
    .await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert_eq!(bad.code(), "InvalidArgument");
}

/// Asserts that the date conditions are judged on the time the placement was made: a GET
/// `If-Modified-Since` that time is `304`, one a second before it is `200`; and
/// `If-Unmodified-Since` a second before it is `412`, that time itself `200`.
#[tokio::test]
async fn the_date_conditions_are_judged_on_the_time_of_the_placement() {
    let fx = Fixture::new("placed-dates").await;
    // A time with a second before it, on the cache's clock.
    fx.cache.clock.advance(1_000_000);
    let id = fx.placed();
    let made = fx.made(&id);
    let (now, before) = (http_date(made), http_date(made - 1000));
    let key = at("bin/other");
    let cases = [
        ("if-modified-since", &now, StatusCode::NOT_MODIFIED),
        ("if-modified-since", &before, StatusCode::OK),
        (
            "if-unmodified-since",
            &before,
            StatusCode::PRECONDITION_FAILED,
        ),
        ("if-unmodified-since", &now, StatusCode::OK),
    ];
    for (name, date, status) in cases {
        let reply = raw(&fx.rig, "GET", &key, &[(name, date.as_str())]).await;
        assert_eq!(reply.status, status, "{name}: {date}");
    }
}

/// The keys and common prefixes of every page of a ListObjectsV2 of `query` of one entry each,
/// in order, and how many pages it took.
async fn walk_entries(fx: &Fixture, query: &str) -> (Vec<String>, usize) {
    let mut entries = Vec::new();
    let mut token = String::new();
    let mut pages = 0;
    loop {
        let mut asked = format!("{query}&max-keys=1");
        if !token.is_empty() {
            asked.push_str(&format!("&continuation-token={token}"));
        }
        let reply = fx.rig.list(&asked).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        pages += 1;
        entries.extend(texts(&reply.body, "Key"));
        entries.extend(super::common_prefixes(&reply.body));
        token = texts(&reply.body, "NextContinuationToken").concat();
        if token.is_empty() {
            return (entries, pages);
        }
        assert!(pages < 50, "the walk does not end");
    }
}

/// Asserts that a delimited listing pages over the merged keys one entry at a time with each
/// directory of the tree and each common prefix of the ordinary objects given once, in key
/// order; and that a prefix that is the placement's without its `/` folds the placement into one
/// common prefix.
#[tokio::test]
async fn a_delimited_listing_pages_over_the_merged_keys() {
    let fx = Fixture::new("placed-delimited").await;
    for key in ["jobs/0/a", "jobs/9/z"] {
        assert_eq!(fx.rig.put(key, b"x").await.status, StatusCode::OK);
    }
    fx.placed();
    let inside = walk_entries(&fx, &format!("prefix={ROOT}&delimiter=/")).await;
    let expected = ["bin/", "lib/", "link", "zero"].map(at).to_vec();
    assert_eq!(inside, (expected, 4));
    let above = walk_entries(&fx, "prefix=jobs/&delimiter=/").await;
    let expected = ["jobs/0/", "jobs/1/", "jobs/9/"]
        .map(str::to_owned)
        .to_vec();
    assert_eq!(above, (expected, 3));
    let reply = fx.rig.list("prefix=jobs/1/root&delimiter=/").await;
    assert_eq!(super::common_prefixes(&reply.body), vec![ROOT.to_owned()]);
    assert!(texts(&reply.body, "Key").is_empty());
}

/// Asserts that every key a placement shows in a listing has the time the placement was made as
/// its `LastModified`, the time a GET of it gives as `Last-Modified`.
#[tokio::test]
async fn a_listing_shows_the_time_of_the_placement() {
    let fx = Fixture::new("placed-listed-time").await;
    let id = fx.placed();
    let made = fx.made(&id);
    let reply = fx.rig.list(&format!("prefix={ROOT}")).await;
    let times = texts(&reply.body, "LastModified");
    assert_eq!(times, vec![iso8601(made); 5]);
    let got = raw(&fx.rig, "HEAD", &at("bin/tool"), &[]).await;
    assert_eq!(got.header("last-modified"), http_date(made));
}
