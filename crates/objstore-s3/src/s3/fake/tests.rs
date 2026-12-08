//! Unit tests of the service: the escapes, the kept bytes and the tags.

use super::*;

/// Catches: a request signed over an escaped query (defect: `unescape` leaves `%2F`
/// alone, so the fake signs the escape again and refuses a request it should take).
#[test]
fn escapes_are_decoded_and_what_is_not_one_stays() {
    assert_eq!(unescape("a%2Fb%41"), "a/bA");
    assert_eq!(unescape("100%"), "100%");
    assert_eq!(unescape("%zz%4"), "%zz%4");
    assert_eq!(unescape(""), "");
}

/// Catches: kept bytes that read back other than written (a zero run merged with
/// its neighbour's length wrong, a range cut at the wrong run).
#[test]
fn kept_bytes_read_back_as_written() {
    let mut bytes = vec![0u8; 3 * RUN + 10];
    bytes[RUN + 5] = 7;
    bytes[3 * RUN + 9] = 9;
    let kept = Kept::of(&bytes);
    assert_eq!(kept.len, bytes.len() as u64);
    assert_eq!(kept.read(0, kept.len), bytes);
    assert_eq!(kept.read(RUN as u64, RUN as u64 + 6), bytes[RUN..RUN + 6]);
    let mut joined = Kept::of(&bytes[..RUN]);
    joined.extend(&Kept::of(&bytes[RUN..]));
    assert_eq!(joined.read(1, joined.len), bytes[1..]);
}

/// Catches: consecutive zero runs kept separately (a 5 GiB object of zeros would
/// keep tens of thousands of entries), or merged with a wrong total.
#[test]
fn consecutive_zero_runs_are_kept_as_one_run() {
    let kept = Kept::of(&vec![0u8; 3 * RUN + 1]);
    assert_eq!(kept.runs.len(), 1);
    assert_eq!(kept.runs[0].as_ref().err(), Some(&(3 * RUN as u64 + 1)));
    assert_eq!(kept.len, 3 * RUN as u64 + 1);
    assert_eq!(kept.read(RUN as u64 - 1, RUN as u64 + 1), [0, 0]);
}

/// Asserts that a time is written in the two forms S3 writes it in: the HTTP date, to
/// the weekday (the documented example, and the epoch, a Thursday), and the ISO form
/// of a listing with its milliseconds.
#[test]
fn times_are_written_as_s3_writes_them() {
    assert_eq!(http_date(784_111_777), "Sun, 06 Nov 1994 08:49:37 GMT");
    assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
    assert_eq!(iso_date(1_255_369_830), "2009-10-12T17:50:30.000Z");
}

/// Asserts that the tag of a part is quoted and depends on the bytes of the part and
/// nothing else: the same for the same bytes, another for other bytes, for zeros of
/// another length, and for the same number of zeros with a one in another place.
#[test]
fn the_tag_of_a_part_depends_on_its_bytes() {
    let tag = part_etag(b"hello ");
    assert_eq!(tag, part_etag(b"hello "));
    assert_ne!(tag, part_etag(b"HELLO "));
    assert!(tag.starts_with('"'), "{tag}");
    assert!(tag.ends_with('"'), "{tag}");
    assert_eq!(tag.trim_matches('"').len(), 16);
    let zeros = |n: usize| part_etag(&vec![0_u8; n]);
    assert_eq!(zeros(3 * RUN), zeros(3 * RUN));
    assert_ne!(zeros(3 * RUN), zeros(3 * RUN + 1));
    let mut shifted = vec![0_u8; 2 * RUN];
    shifted[RUN] = 1;
    let mut other = vec![0_u8; 2 * RUN];
    other[RUN + 1] = 1;
    assert_ne!(part_etag(&shifted), part_etag(&other));
}

/// Asserts that the entity tag is the quoted hex MD5 of the bytes (the tag S3 gives an
/// object of one PUT), and does not depend on the runs the bytes are kept in.
#[test]
fn the_entity_tag_is_the_quoted_md5_of_the_bytes() {
    let whole = Kept::of(b"abc");
    assert_eq!(etag_of(&whole), "\"900150983cd24fb0d6963f7d28e17f72\"");
    let mut joined = Kept::of(b"a");
    joined.extend(&Kept::of(b"bc"));
    assert_eq!(etag_of(&joined), etag_of(&whole));
}

/// A request of `method` to `/bucket/<key>?<query>` with `headers` and `body`.
fn request(
    method: &str,
    key: &str,
    query: &[(&str, &str)],
    headers: &[(&str, &str)],
    body: &[u8],
) -> Request {
    let pairs = |list: &[(&str, &str)]| {
        let owned = list.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned()));
        owned.collect::<BTreeMap<String, String>>()
    };
    Request {
        front: 0,
        method: method.to_owned(),
        path: format!("/bucket/{key}"),
        query: pairs(query),
        headers: pairs(headers),
        body: body.to_vec(),
    }
}

/// The status line of an answer.
fn status(answer: &[u8]) -> String {
    let text = String::from_utf8_lossy(answer);
    text.lines().next().unwrap_or_default().to_owned()
}

/// Asserts that an upload begun with the SHA-256 algorithm refuses a part that carries no
/// checksum (400) and one whose checksum is not its bytes' (400 `BadDigest`), and takes a part
/// whose checksum is right; and that an upload begun with another algorithm wants none.
#[test]
fn the_parts_of_a_checksummed_upload_must_carry_their_checksum() {
    let mut state = State::default();
    let algorithm = [("x-amz-checksum-algorithm", "SHA256")];
    let begun = handle(
        &mut state,
        &request("POST", "k", &[("uploads", "")], &algorithm, b""),
    );
    assert_eq!(status(&begun), "HTTP/1.1 200 OK");
    let part = [("partNumber", "1"), ("uploadId", "upload-1")];
    let bare = handle(&mut state, &request("PUT", "k", &part, &[], b"abc"));
    assert_eq!(status(&bare), "HTTP/1.1 400 Bad Request");
    assert!(String::from_utf8_lossy(&bare).contains("InvalidRequest"));
    let wrong = [("x-amz-checksum-sha256", "AAAA")];
    let refused = handle(&mut state, &request("PUT", "k", &part, &wrong, b"abc"));
    assert!(String::from_utf8_lossy(&refused).contains("BadDigest"));
    // The base64 SHA-256 of "abc".
    let right = [(
        "x-amz-checksum-sha256",
        "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=",
    )];
    let taken = handle(&mut state, &request("PUT", "k", &part, &right, b"abc"));
    assert_eq!(status(&taken), "HTTP/1.1 200 OK");
    let crc = [("x-amz-checksum-algorithm", "CRC32")];
    handle(
        &mut state,
        &request("POST", "j", &[("uploads", "")], &crc, b""),
    );
    let part = [("partNumber", "1"), ("uploadId", "upload-2")];
    let plain = handle(&mut state, &request("PUT", "j", &part, &[], b"abc"));
    assert_eq!(status(&plain), "HTTP/1.1 200 OK");
}

/// Asserts that a HEAD gives an object's checksum only when it asks for it, and its metadata
/// whether it asks or not.
#[test]
fn a_head_gives_the_checksum_only_when_asked() {
    let mut state = State::default();
    let headers = [
        (
            "x-amz-checksum-sha256",
            "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=",
        ),
        ("x-amz-meta-sha256", "ba78"),
    ];
    handle(&mut state, &request("PUT", "k", &[], &headers, b"abc"));
    let plain = handle(&mut state, &request("HEAD", "k", &[], &[], b""));
    let plain = String::from_utf8_lossy(&plain).into_owned();
    assert!(plain.contains("x-amz-meta-sha256: ba78\r\n"), "{plain}");
    assert!(!plain.contains("x-amz-checksum"), "{plain}");
    let mode = [("x-amz-checksum-mode", "ENABLED")];
    let asked = handle(&mut state, &request("HEAD", "k", &[], &mode, b""));
    let asked = String::from_utf8_lossy(&asked).into_owned();
    assert!(
        asked.contains("x-amz-checksum-type: FULL_OBJECT\r\n"),
        "{asked}"
    );
}

/// Asserts that the MD5 of kept bytes is the MD5 of the bytes whatever the runs they are kept in:
/// bytes and zeros mixed, zeros of a length that is not a multiple of a run, and no bytes at all.
#[test]
fn the_md5_of_kept_bytes_is_that_of_the_bytes() {
    let mut bytes = vec![0u8; 3 * RUN + 10];
    bytes[RUN + 5] = 7;
    bytes[3 * RUN + 9] = 9;
    for bytes in [
        &bytes[..],
        &bytes[RUN + 6..],
        &[][..],
        &vec![0u8; 2 * RUN + 3][..],
    ] {
        assert_eq!(Kept::of(bytes).md5().to_vec(), Md5::digest(bytes).to_vec());
    }
}

/// Asserts that kept bytes are written to a stream as `read` gives them, whole and for a range
/// that starts and ends inside runs of bytes and of zeros.
#[tokio::test]
async fn kept_bytes_are_written_as_they_are_read() {
    let mut bytes = vec![0u8; 3 * RUN + 10];
    bytes[RUN + 5] = 7;
    bytes[3 * RUN + 9] = 9;
    let kept = Kept::of(&bytes);
    for (from, to) in [
        (0, kept.len),
        (3, RUN as u64 + 6),
        (RUN as u64 + 6, kept.len),
        (5, 5),
    ] {
        let mut out = Vec::new();
        kept.write_to(&mut out, from, to).await.unwrap();
        assert_eq!(out, kept.read(from, to));
    }
    let (mut gone, reader) = tokio::io::duplex(8);
    drop(reader);
    let refused = kept.write_to(&mut gone, 0, kept.len).await;
    assert!(refused.is_err());
}

/// Asserts that a service that holds its answers (`delay_answers`) still answers a PUT, a whole
/// GET and a ranged GET with the bytes written, that the GET's entity tag is the MD5 the PUT's
/// answer named, and that an object of zeros reads back as zeros.
#[tokio::test]
async fn a_service_that_holds_its_answers_still_serves_the_bytes_it_took() {
    use crate::ObjectStore as _;
    use futures::StreamExt as _;
    let fake = FakeS3::start().await;
    fake.delay_answers(Duration::from_millis(1));
    let store = fake.store(Capabilities {
        conditional_put: false,
        object_lock: false,
    });
    let mut bytes: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8 + 1).collect();
    bytes.extend(vec![0u8; 3 * RUN + 7]);
    let key = ObjectKey::new("held").unwrap();
    store
        .put_new(&key, bytes::Bytes::from(bytes.clone()), None)
        .await
        .unwrap();
    let mut read = store.get_stream(&key, None).await.unwrap();
    assert_eq!(
        read.etag,
        Some(format!("\"{}\"", hex::encode(Md5::digest(&bytes))))
    );
    let mut got = Vec::new();
    while let Some(piece) = read.body.next().await {
        got.extend_from_slice(&piece.unwrap());
    }
    assert_eq!(got, bytes);
    let range = crate::ByteRange::new(199_990, 100).unwrap();
    let part = store.get_range(&key, range).await.unwrap();
    assert_eq!(part.to_vec(), bytes[199_990..200_090]);
}

/// Asserts that a front counts the connections open now and the most open at once: two plain
/// connections to the first front make both 2, while the second front counts none; as they
/// close the count open falls to 0 and the most open at once stays 2; and a third connection
/// after them, one open at a time, leaves the most at 2.
#[tokio::test]
async fn a_front_keeps_the_most_connections_open_at_once_after_they_close() {
    let first = FakeS3::start().await;
    let second = first.start_front().await;
    let one = tokio::net::TcpStream::connect(first.addr).await.unwrap();
    let two = tokio::net::TcpStream::connect(first.addr).await.unwrap();
    first.wait_for(|fake| fake.connections_open() == 2).await;
    assert_eq!(first.most_connections_open(), 2);
    assert_eq!(
        (second.connections_open(), second.most_connections_open()),
        (0, 0)
    );
    drop(one);
    first.wait_for(|fake| fake.connections_open() == 1).await;
    assert_eq!(first.most_connections_open(), 2);
    drop(two);
    first.wait_for(|fake| fake.connections_open() == 0).await;
    assert_eq!(first.most_connections_open(), 2);
    let three = tokio::net::TcpStream::connect(first.addr).await.unwrap();
    first.wait_for(|fake| fake.connections_open() == 1).await;
    drop(three);
    first.wait_for(|fake| fake.connections_open() == 0).await;
    assert_eq!(first.most_connections_open(), 2);
    assert_eq!(first.most_requests_at_once(), 0);
}
