//! The SigV4 signer, held to the worked examples of the S3 documentation, signed at another
//! date: the canonical requests are the documentation's, and the signatures are those of that date.

use super::*;

/// The example credentials of the S3 SigV4 documentation.
const KEY: (&str, &str) = (
    "AKIAIOSFODNN7EXAMPLE",
    "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
);

/// 2026-09-15T00:00:00Z.
const DATE: u64 = 1_789_430_400;

fn signature(headers: &[(String, String)]) -> String {
    let (_, auth) = headers
        .iter()
        .find(|(name, _)| name == "authorization")
        .unwrap();
    auth.rsplit_once("Signature=").unwrap().1.to_owned()
}

/// Asserts the documented "GET Object" request (a `Range` header, an empty body): the signature,
/// the credential scope and the signed headers, and the three headers the signer gives back.
#[test]
fn the_documented_get_object_example_is_signed_as_documented() {
    let headers = [("range".to_owned(), "bytes=0-9".to_owned())];
    let signed = sign(
        KEY,
        &Signed {
            method: "GET",
            host: "examplebucket.s3.amazonaws.com",
            path: "/test.txt",
            query: &[],
            headers: &headers,
            body: b"",
        },
        DATE,
    );
    assert_eq!(
        signature(&signed),
        "5f0cc341a46713548d4459bb9c05ac8f883cda9186e8a3a45907d191a073a971"
    );
    let names: Vec<&str> = signed.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        ["x-amz-date", "x-amz-content-sha256", "authorization"]
    );
    assert_eq!(signed[0].1, "20260915T000000Z");
    assert_eq!(
        signed[1].1,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert!(signed[2].1.starts_with(
        "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20260915/us-east-1/s3/aws4_request, \
         SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, "
    ));
}

/// Asserts the documented "GET Bucket (List Objects)" request, whose query is sorted and encoded.
#[test]
fn the_documented_list_example_signs_a_sorted_query() {
    let query = [
        ("prefix".to_owned(), "J".to_owned()),
        ("max-keys".to_owned(), "2".to_owned()),
    ];
    let signed = sign(
        KEY,
        &Signed {
            method: "GET",
            host: "examplebucket.s3.amazonaws.com",
            path: "/",
            query: &query,
            headers: &[],
            body: b"",
        },
        DATE,
    );
    assert_eq!(
        signature(&signed),
        "6bb8d971e412570b40c555dad505af6a82d1d515dec7f0414d3c91df1e3fbd3b"
    );
}

/// Asserts the encodings: a space, a slash and a multi-byte character in a name are percent
/// encoded (the slashes of a key's path kept), and the query is sorted by encoded name.
#[test]
fn names_and_keys_are_percent_encoded_as_sigv4_asks() {
    assert_eq!(uri_encode("a b/c~d_e-f.g"), "a%20b%2Fc~d_e-f.g");
    assert_eq!(uri_encode("é"), "%C3%A9");
    assert_eq!(key_path("wb/p 0/seg"), "wb/p%200/seg");
    let query = [
        ("prefix".to_owned(), "a/b".to_owned()),
        ("list-type".to_owned(), "2".to_owned()),
    ];
    assert_eq!(canonical_query(&query), "list-type=2&prefix=a%2Fb");
    assert_eq!(canonical_query(&[]), "");
}

/// Asserts the HMAC-SHA-256 cases of RFC 4231 that bracket the block size (a short key padded and
/// a key longer than the block hashed first), and a key of exactly one block.
#[test]
fn hmac_keys_shorter_and_longer_than_the_block_give_the_standard_tags() {
    assert_eq!(
        hex::encode(hmac(&[0x0b; 20], b"Hi There")),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    assert_eq!(
        hex::encode(hmac(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        )),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
    assert_eq!(block_key(&[7; BLOCK]), [7; BLOCK]);
}

/// Asserts the `x-amz-date` form of the epoch, of the tests' date, of a leap day and of
/// a time of day.
#[test]
fn the_date_is_the_amz_form_of_the_seconds() {
    assert_eq!(amz_date(0), "19700101T000000Z");
    assert_eq!(amz_date(DATE), "20260915T000000Z");
    // A leap day, at 23:59:58.
    assert_eq!(amz_date(1_835_481_598), "20280229T235958Z");
    // 2026-12-13T01:02:03Z.
    assert_eq!(amz_date(1_797_123_723), "20261213T010203Z");
}

/// Asserts that the body is part of the signature (its hash is sent and signed) and so are the
/// request's own headers, in lowercase and trimmed.
#[test]
fn the_body_and_the_headers_change_the_signature() {
    let request = |body: &'static [u8], value: &'static str| {
        let headers = [("X-Tierstore-Ack".to_owned(), value.to_owned())];
        let signed = Signed {
            method: "PUT",
            host: "127.0.0.1:9",
            path: "/cas/wb/p0/seg",
            query: &[],
            headers: &headers,
            body,
        };
        sign(KEY, &signed, DATE)
    };
    let base = request(b"one", "disk");
    assert_ne!(signature(&base), signature(&request(b"two", "disk")));
    assert_ne!(signature(&base), signature(&request(b"one", "hot")));
    assert_eq!(signature(&base), signature(&request(b"one", " disk ")));
    assert!(
        base[2]
            .1
            .contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-tierstore-ack,")
    );
}
