//! Reading a file of a placement: `open_file` by placement and path, and the body of the open file,
//! which is the file's range of its pack read through the cache's own read of the pack's key and
//! hashed as it streams. The small tree of the fixture has its pack in `obj/`; a tree of one file
//! of a large pack is read through the engine.

use std::sync::Arc;

use bytes::Bytes;
use futures::{StreamExt as _, stream};

use super::super::large::testing::{LargeRig, MIB, generation, object};
use super::fetch::verified;
use super::testing::{Bench, built, s3_at};
use super::{
    CreateRequest, FetchError, OpenFile, PlacementId, ReadError, Resolved, SweepReport, TreeStore,
    TreesConfig,
};
use crate::{BlobSource, Error, Mode, NewEntry, NewKind, Op, ReadBody, TreeDigest};

async fn placed(name: &str) -> (Bench, PlacementId) {
    let bench = Bench::new(name).await;
    let made = bench
        .store
        .create(bench.request(vec![s3_at("jobs/1/root/")]))
        .unwrap();
    (bench, made.placement)
}

/// The calls the upstream has had: HEADs and GETs.
fn upstream_calls(bench: &Bench) -> (u64, u64) {
    (bench.rig.calls(Op::Head), bench.rig.calls(Op::Get))
}

/// Every chunk of `body`, in order, with the error that ended it if one did.
async fn chunks(mut body: ReadBody) -> (Vec<u8>, Option<Error>) {
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        match chunk {
            Ok(chunk) => bytes.extend_from_slice(&chunk),
            Err(error) => return (bytes, Some(error)),
        }
    }
    (bytes, None)
}

/// The `len` bytes from `start` of the file `open`, which must be given whole and without error.
async fn read(open: OpenFile, start: u64, len: u64) -> Vec<u8> {
    let body = open.body(start, len).await.unwrap();
    let (bytes, error) = chunks(body).await;
    assert_eq!(error, None);
    bytes
}

/// Places a tree of the one file `path`, whose bytes are `size` bytes of `pack` from `offset`
/// and which says its SHA-256 is `sha256`, at `prefix` of the bucket.
fn place_file(
    store: &TreeStore,
    prefix: &str,
    path: &str,
    from: (&str, u64),
    size: u64,
    sha256: TreeDigest,
) -> PlacementId {
    let entry = NewEntry {
        path: path.to_owned(),
        kind: NewKind::File {
            mode: None,
            sha256,
            size,
            from: Some(BlobSource {
                key: Arc::from(from.0),
                offset: from.1,
            }),
        },
    };
    let request = CreateRequest {
        built: built(vec![entry]),
        at: vec![s3_at(prefix)],
        ttl: None,
    };
    store.create(request).unwrap().placement
}

/// Asserts that a file opens with its mode (the setuid bit kept), its size, its digest and where
/// its bytes are (the pack and the offset), for each of the three files, and that opening makes
/// no request of the upstream.
#[tokio::test]
async fn a_file_opens_with_its_mode_size_digest_and_pack_span() {
    let (bench, id) = placed("trees-open").await;
    let before = upstream_calls(&bench);
    for (path, blob, mode) in [
        ("bin/tool", 0, Mode::new(0o4755).unwrap()),
        ("bin/other", 1, Mode::FILE),
        ("lib/deep/data", 2, Mode::FILE),
    ] {
        let open = bench.store.open_file(&id, path).unwrap();
        let (sha, offset, size) = &bench.pack.blobs[blob];
        assert_eq!(open.mode, mode, "{path}");
        assert_eq!(open.size, *size, "{path}");
        assert_eq!(open.sha256, TreeDigest::from_hex(sha).unwrap(), "{path}");
        let span = open.span.as_ref().expect("a span");
        assert_eq!(
            (span.pack.as_str(), span.offset),
            (bench.pack.key.as_str(), *offset)
        );
    }
    assert_eq!(upstream_calls(&bench), before);
}

/// Asserts that the body of an open file is its bytes of the pack, whole, and for a window of it
/// (from the start, from the middle, the last byte), read through the cache from the upstream's
/// pack, which the first read of a file not in the cache asks for.
#[tokio::test]
async fn the_body_of_a_file_is_its_bytes_of_the_pack_whole_or_in_part() {
    let (bench, id) = placed("trees-body").await;
    let content = bench.pack.content(2);
    let open = |path: &str| bench.store.open_file(&id, path).unwrap();
    assert_eq!(bench.rig.calls_on(Op::Get, &bench.pack.key), 0);
    assert_eq!(read(open("lib/deep/data"), 0, 3000).await, content);
    assert!(bench.rig.calls_on(Op::Get, &bench.pack.key) > 0);
    assert_eq!(read(open("lib/deep/data"), 0, 10).await, &content[..10]);
    assert_eq!(read(open("lib/deep/data"), 10, 20).await, &content[10..30]);
    assert_eq!(read(open("lib/deep/data"), 2999, 1).await, &content[2999..]);
    assert_eq!(read(open("bin/tool"), 0, 1000).await, bench.pack.content(0));
    assert_eq!(
        read(open("bin/other"), 1990, 10).await,
        &bench.pack.content(1)[1990..]
    );
}

/// Asserts that the open file keeps its placement: after the placement is released and swept it
/// is still there while the open file or the body it gave is kept (its locations are gone), and
/// once the body is dropped a sweep leaves nothing of it.
#[tokio::test]
async fn an_open_file_and_its_body_hold_the_placement_until_dropped() {
    let (bench, id) = placed("trees-open-hold").await;
    let store = &bench.store;
    let open = store.open_file(&id, "bin/tool").unwrap();
    assert_eq!(store.placement(&id).unwrap().reads, 1);
    store.release(&id).unwrap();
    assert_eq!(store.sweep(), SweepReport::default());
    assert!(store.placement(&id).is_some());
    assert!(store.resolve(&id, "bin/tool").is_ok());
    let body = open.body(0, 1000).await.unwrap();
    assert_eq!(store.placement(&id).unwrap().reads, 1);
    assert_eq!(store.sweep(), SweepReport::default());
    drop(body);
    store.sweep();
    assert!(store.placement(&id).is_none());
    assert_eq!(store.sizes(), (0, 0));
    assert_eq!(
        store.open_file(&id, "bin/tool").unwrap_err(),
        FetchError::Read(ReadError::NoPlacement)
    );
}

/// Asserts that the empty file opens with no span, size 0 and the digest of no bytes, and that its
/// body is empty and asks the upstream for nothing.
#[tokio::test]
async fn the_empty_file_has_no_span_and_an_empty_body() {
    let (bench, id) = placed("trees-open-empty").await;
    let open = bench.store.open_file(&id, "zero").unwrap();
    assert_eq!(open.span, None);
    assert_eq!(open.size, 0);
    assert_eq!(open.sha256, TreeDigest::of(b""));
    assert_eq!(open.mode, Mode::FILE);
    assert_eq!(read(open, 0, 0).await, Vec::<u8>::new());
    assert_eq!(upstream_calls(&bench), (0, 0));
    assert_eq!(bench.store.placement(&id).unwrap().reads, 0);
}

/// Asserts that a directory (the root, a named one, an empty one) and a symbolic link are refused
/// as not a file, each with what it is, and that nothing is read from the upstream for them.
#[tokio::test]
async fn a_directory_or_a_link_is_not_a_file() {
    let (bench, id) = placed("trees-open-not-file").await;
    let open = |path: &'static str| bench.store.open_file(&id, path);
    let dir = |entries| {
        FetchError::NotAFile(Resolved::Dir {
            mode: Mode::DIR,
            entries,
        })
    };
    assert_eq!(open("bin").unwrap_err(), dir(2));
    assert_eq!(open("").unwrap_err(), dir(5));
    assert_eq!(open("empty").unwrap_err(), dir(0));
    assert_eq!(
        open("link").unwrap_err(),
        FetchError::NotAFile(Resolved::Symlink {
            target: "bin/tool".to_owned()
        })
    );
    assert_eq!(upstream_calls(&bench), (0, 0));
    assert_eq!(
        FetchError::NotAFile(Resolved::Symlink {
            target: String::new()
        })
        .to_string(),
        "not a file"
    );
}

/// Asserts that a path that is not in the tree is `NotFound`, a path below a file is
/// `NotADirectory`, and a placement that is not there (one never made, and one whose lease is over)
/// is `NoPlacement`.
#[tokio::test]
async fn a_path_that_is_not_there_and_a_placement_that_is_not_there_are_refused() {
    let (bench, id) = placed("trees-open-missing").await;
    let store = &bench.store;
    for path in ["nothing", "bin/nothing", "lib/deep/nothing"] {
        assert_eq!(
            store.open_file(&id, path).unwrap_err(),
            FetchError::Read(ReadError::NotFound),
            "{path:?}"
        );
    }
    for path in ["bin/tool/more", "zero/more"] {
        assert_eq!(
            store.open_file(&id, path).unwrap_err(),
            FetchError::Read(ReadError::NotADirectory),
            "{path:?}"
        );
    }
    let nothing = PlacementId::parse(&"ab".repeat(16)).unwrap();
    assert_eq!(
        store.open_file(&nothing, "bin/tool").unwrap_err(),
        FetchError::Read(ReadError::NoPlacement)
    );
    bench.rig.clock.advance(5 * 3600 * 1000);
    assert_eq!(
        store.open_file(&id, "bin/tool").unwrap_err(),
        FetchError::Read(ReadError::NoPlacement)
    );
    assert_eq!(upstream_calls(&bench), (0, 0));
    assert_eq!(
        FetchError::Read(ReadError::NoPlacement).to_string(),
        "no such placement"
    );
}

/// Asserts that a file whose digest the pack's bytes do not have is given as the pack has it and
/// the body then ends with an error naming the pack, the offset, the size and the digest; also
/// for a window that ends before the end of the file, which is still checked against all of it,
/// and that a file of the same tree that is right is read.
#[tokio::test]
async fn a_pack_whose_bytes_do_not_hash_to_the_files_digest_ends_the_body_with_an_error() {
    let bench = Bench::new("trees-body-mismatch").await;
    let wrong = TreeDigest::of(b"other bytes");
    let (right, offset, size) = bench.pack.blobs[1].clone();
    let key = bench.pack.key.as_str();
    let bad = place_file(&bench.store, "bad/", "file", (key, 0), 1000, wrong);
    let right = TreeDigest::from_hex(&right).unwrap();
    let good = place_file(&bench.store, "good/", "file", (key, offset), size, right);
    let said = Error::Other(format!(
        "the 1000 bytes of the pack cas/pack/one from 0 do not hash to {wrong}"
    ));
    let content = bench.pack.content(0);
    for (start, len) in [(0, 1000), (10, 5)] {
        let open = bench.store.open_file(&bad, "file").unwrap();
        let (bytes, error) = chunks(open.body(start, len).await.unwrap()).await;
        let end = usize::try_from(start + len).unwrap();
        assert_eq!(bytes, &content[usize::try_from(start).unwrap()..end]);
        assert_eq!(error.as_ref(), Some(&said), "{start} {len}");
    }
    let open = bench.store.open_file(&good, "file").unwrap();
    assert_eq!(read(open, 0, size).await, bench.pack.content(1));
}

/// Asserts that a file that runs past the end of its pack (its last bytes are not there), and one
/// that starts past it, end the body with an error that says how many bytes the pack gave.
#[tokio::test]
async fn a_pack_shorter_than_the_file_ends_the_body_with_an_error() {
    let bench = Bench::new("trees-body-short").await;
    let key = bench.pack.key.as_str();
    // Each file has a SHA-256 of its own: a tree is kept by what its files are, so two files of
    // one SHA-256 are one source, whichever offsets they are placed at.
    let past = place_file(
        &bench.store,
        "past/",
        "file",
        (key, 5500),
        1000,
        TreeDigest::of(b"a file that runs past the end"),
    );
    let after = place_file(
        &bench.store,
        "after/",
        "file",
        (key, 7000),
        1000,
        TreeDigest::of(b"a file that starts past the end"),
    );
    for (id, gave, from) in [(past, 500, 5500), (after, 0, 7000)] {
        let open = bench.store.open_file(&id, "file").unwrap();
        let (bytes, error) = chunks(open.body(0, 1000).await.unwrap()).await;
        assert_eq!(bytes.len(), gave, "{from}");
        let said =
            format!("the pack cas/pack/one gave {gave} bytes from {from} for a file of 1000");
        assert_eq!(error, Some(Error::Other(said)), "{from}");
    }
}

/// Asserts that a pack the upstream does not have is refused when the body is opened, as the
/// cache's read of that key is, and that an upstream that is down is refused as unavailable and
/// the next read, once it is back, gives the file's bytes.
#[tokio::test]
async fn a_pack_that_cannot_be_read_is_refused_when_the_body_is_opened() {
    let bench = Bench::new("trees-body-refused").await;
    let sha = TreeDigest::of(b"anything");
    let id = place_file(&bench.store, "none/", "file", ("cas/pack/none", 0), 10, sha);
    let open = bench.store.open_file(&id, "file").unwrap();
    let refused = open.body(0, 10).await.err();
    assert_eq!(refused, Some(Error::NotFound("cas/pack/none".to_owned())));

    let made = bench
        .store
        .create(bench.request(vec![s3_at("jobs/1/root/")]))
        .unwrap();
    bench.rig.upstream.set_down(true);
    let open = bench
        .store
        .open_file(&made.placement, "lib/deep/data")
        .unwrap();
    let refused = open.body(0, 3000).await.err().expect("a refusal");
    assert!(refused.is_unavailable(), "{refused}");
    bench.rig.upstream.set_down(false);
    let open = bench
        .store
        .open_file(&made.placement, "lib/deep/data")
        .unwrap();
    assert_eq!(read(open, 0, 3000).await, bench.pack.content(2));
}

/// A tree store over the cache of `rig`, with the tree of one file `data` placed in it: `size`
/// bytes of `cas/big` from `offset`, which it says have the digest `sha256`.
fn big_file(
    rig: &LargeRig,
    offset: u64,
    size: u64,
    sha256: TreeDigest,
) -> (TreeStore, PlacementId) {
    let store = TreeStore::open(rig.rig.cache.clone(), TreesConfig::default()).unwrap();
    let id = place_file(&store, "big/", "data", ("cas/big", offset), size, sha256);
    (store, id)
}

/// Asserts that a file of a pack too large for `obj/` is read through the engine: the whole file
/// and windows of it (one across a cell boundary, the last byte) are its bytes of the pack, the
/// upstream of `obj/` is asked for the pack once (the first read's GET, whose answer says the pack
/// is large and is dropped for the engine; the front's book knows the pack after it), and the
/// engine fetched it.
#[tokio::test]
async fn a_file_of_a_large_pack_is_read_through_the_engine() {
    let rig = LargeRig::new("trees-body-large");
    let pack = object(3 * MIB, 5);
    rig.stored("cas/big", &pack, generation(1));
    let (offset, size) = (MIB / 2 + 7, 2 * MIB);
    let file = &pack[usize::try_from(offset).unwrap()..usize::try_from(offset + size).unwrap()];
    let (store, id) = big_file(&rig, offset, size, TreeDigest::of(file));
    let open = || store.open_file(&id, "data").unwrap();
    assert!(rig.gets().is_empty());
    assert_eq!(read(open(), 0, size).await, file);
    assert!(!rig.gets().is_empty());
    let across = MIB / 2 - 9;
    let from = usize::try_from(across).unwrap();
    assert_eq!(read(open(), across, 100).await, &file[from..from + 100]);
    assert_eq!(read(open(), size - 1, 1).await, &file[file.len() - 1..]);
    assert_eq!(rig.rig.calls_on(Op::Get, "cas/big"), 1);
}

/// Asserts that a file of a large pack whose digest the pack's bytes do not have ends the body
/// with the error after the bytes the pack has.
#[tokio::test]
async fn a_large_pack_whose_bytes_do_not_hash_to_the_files_digest_ends_the_body_with_an_error() {
    let rig = LargeRig::new("trees-body-large-wrong");
    let pack = object(3 * MIB, 6);
    rig.stored("cas/big", &pack, generation(2));
    let wrong = TreeDigest::of(b"other bytes");
    let (store, id) = big_file(&rig, 0, 2 * MIB, wrong);
    let open = store.open_file(&id, "data").unwrap();
    let (bytes, error) = chunks(open.body(0, 2 * MIB).await.unwrap()).await;
    assert_eq!(bytes, &pack[..usize::try_from(2 * MIB).unwrap()]);
    let said = format!("the 2097152 bytes of the pack cas/big from 0 do not hash to {wrong}");
    assert_eq!(error, Some(Error::Other(said)));
}

/// `data` as the chunks of `sizes` (which add up to its length), the body of a read of the pack.
fn in_chunks(data: &[u8], sizes: &[usize]) -> Vec<Result<Bytes, Error>> {
    let mut left = data;
    sizes
        .iter()
        .map(|size| {
            let (chunk, rest) = left.split_at(*size);
            left = rest;
            Ok(Bytes::copy_from_slice(chunk))
        })
        .collect()
}

/// The body of `pieces` as the bytes of the file of `data` that the window `window` cuts out of it.
async fn verified_body(
    bench: &Bench,
    id: &PlacementId,
    pieces: Vec<Result<Bytes, Error>>,
    data: &[u8],
    window: (u64, u64),
) -> (Vec<u8>, Option<Error>) {
    let file = (data.len() as u64, TreeDigest::of(data));
    let pack = ("cas/pack/x".to_owned(), 40);
    let hold = bench.store.open_read(id).unwrap();
    chunks(verified(
        stream::iter(pieces).boxed(),
        file,
        window,
        pack,
        hold,
    ))
    .await
}

/// Asserts that the window asked for is cut from the chunks of the pack's read whatever their
/// edges (a chunk before the window, one that holds its start, one inside it, one that holds its
/// end, an empty one, one after it), and that the body ends without an error.
#[tokio::test]
async fn a_window_is_cut_from_chunks_whatever_their_edges() {
    let (bench, id) = placed("trees-body-chunks").await;
    let data: Vec<u8> = (0..25).collect();
    for (start, len) in [(0, 25), (3, 10), (4, 9), (13, 1), (24, 1), (0, 0), (25, 0)] {
        let pieces = in_chunks(&data, &[4, 0, 9, 1, 11]);
        let (bytes, error) = verified_body(&bench, &id, pieces, &data, (start, len)).await;
        let (from, to) = (
            usize::try_from(start).unwrap(),
            usize::try_from(start + len).unwrap(),
        );
        assert_eq!(bytes, &data[from..to], "{start}+{len}");
        assert_eq!(error, None, "{start}+{len}");
    }
}

/// Asserts that a chunk of the pack's read that fails ends the body with its error, after the
/// bytes of the window that came before it and with none that came after.
#[tokio::test]
async fn a_chunk_that_fails_ends_the_body_with_its_error() {
    let (bench, id) = placed("trees-body-chunk-error").await;
    let data: Vec<u8> = (0..25).collect();
    let down = Error::Unavailable("the read was cut".to_owned());
    let mut pieces = in_chunks(&data, &[10, 15]);
    pieces.insert(1, Err(down.clone()));
    let (bytes, error) = verified_body(&bench, &id, pieces, &data, (0, 25)).await;
    assert_eq!(bytes, &data[..10]);
    assert_eq!(error, Some(down));
}

/// Asserts that a pack that gives more bytes than the file has ends the body with an error, after
/// the file's own bytes.
#[tokio::test]
async fn a_pack_that_gives_more_than_the_file_has_ends_the_body_with_an_error() {
    let (bench, id) = placed("trees-body-long").await;
    let data: Vec<u8> = (0..25).collect();
    let mut longer = data.clone();
    longer.extend_from_slice(&[1, 2, 3, 4, 5]);
    let pieces = in_chunks(&longer, &[20, 10]);
    let (bytes, error) = verified_body(&bench, &id, pieces, &data, (0, 25)).await;
    assert_eq!(bytes, data);
    let said = "the pack cas/pack/x gave 30 bytes from 40 for a file of 25";
    assert_eq!(error, Some(Error::Other(said.to_owned())));
}
