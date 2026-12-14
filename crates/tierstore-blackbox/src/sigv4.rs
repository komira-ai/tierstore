//! AWS Signature Version 4, header form, for the requests the cases send to a node's S3 front and
//! to an upstream: `objstore-s3` keeps its signer to itself and the black-box test links no node
//! runtime, so this is a small signer of its own, held to the worked examples of the S3 documentation
//! by its tests.
//!
//! A request is signed with the scope `<date>/us-east-1/s3/aws4_request`, over the headers it
//! sends (`host`, `x-amz-content-sha256`, `x-amz-date` and the headers the caller names) and the
//! SHA-256 of its body.

use tierstore::TreeDigest;

/// The region of the scope: the node's own and the upstream's default.
pub(crate) const REGION: &str = "us-east-1";

/// The size of the input block of SHA-256, which is the size of an HMAC-SHA-256 key.
const BLOCK: usize = 64;

/// What is signed of one request.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Signed<'a> {
    pub method: &'a str,
    /// The `host` header: `host:port`.
    pub host: &'a str,
    /// The path as sent, percent-encoded.
    pub path: &'a str,
    /// The query parameters, not yet encoded.
    pub query: &'a [(String, String)],
    /// The headers the request sends besides `host` and the three this module adds.
    pub headers: &'a [(String, String)],
    pub body: &'a [u8],
}

/// Percent-encodes everything but the RFC 3986 unreserved characters, as SigV4 asks.
pub(crate) fn uri_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// An object key as the tail of a request path: each segment percent-encoded, the `/` between
/// them kept.
pub(crate) fn key_path(key: &str) -> String {
    key.split('/').map(uri_encode).collect::<Vec<_>>().join("/")
}

/// The query string, sorted and encoded as SigV4 requires: the string that is signed and sent.
pub(crate) fn canonical_query(query: &[(String, String)]) -> String {
    let mut pairs: Vec<(String, String)> = query
        .iter()
        .map(|(name, value)| (uri_encode(name), uri_encode(value)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// `key` as RFC 2104 makes it a key of the hash's block size: hashed first if it is longer than
/// the block, then padded with zeros.
fn block_key(key: &[u8]) -> [u8; BLOCK] {
    let mut block = [0_u8; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(sha256(key).as_slice());
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    block
}

/// The SHA-256 of `bytes`.
fn sha256(bytes: &[u8]) -> [u8; 32] {
    *TreeDigest::of(bytes).as_bytes()
}

/// HMAC-SHA-256 of `data` under `key`, as RFC 2104 defines it: the hash of the key padded and
/// XORed with `0x5c`, followed by the hash of the key XORed with `0x36` and the data.
fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let block = block_key(key);
    let mut inner: Vec<u8> = block.iter().map(|byte| byte ^ 0x36).collect();
    inner.extend_from_slice(data);
    let mut outer: Vec<u8> = block.iter().map(|byte| byte ^ 0x5c).collect();
    outer.extend_from_slice(&sha256(&inner));
    sha256(&outer).to_vec()
}

/// `YYYYMMDDTHHMMSSZ` of `unix` seconds since 1970-01-01 UTC, the `x-amz-date` form.
pub(crate) fn amz_date(unix: u64) -> String {
    let (days, rest) = (unix / 86_400, unix % 86_400);
    let (year, month, day) = civil_from_days(i64::try_from(days).unwrap_or(i64::MAX));
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// Year, month and day of a count of days since 1970-01-01 (proleptic Gregorian), after Howard
/// Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// The headers that sign `request` with the key `(id, secret)` at `unix` seconds: `x-amz-date`,
/// `x-amz-content-sha256` and `authorization`, to be sent beside the request's own headers.
pub(crate) fn sign(key: (&str, &str), request: &Signed<'_>, unix: u64) -> Vec<(String, String)> {
    let (id, secret) = key;
    let amz = amz_date(unix);
    let payload = hex::encode(sha256(request.body));
    let mut headers: Vec<(String, String)> = request
        .headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned()))
        .chain([
            ("host".to_owned(), request.host.to_owned()),
            ("x-amz-content-sha256".to_owned(), payload.clone()),
            ("x-amz-date".to_owned(), amz.clone()),
        ])
        .collect();
    headers.sort();
    let names = headers
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_headers: String = headers
        .iter()
        .map(|(name, value)| format!("{name}:{value}\n"))
        .collect();
    let canonical = format!(
        "{}\n{}\n{}\n{canonical_headers}\n{names}\n{payload}",
        request.method,
        request.path,
        canonical_query(request.query)
    );
    let date = &amz[..8];
    let scope = format!("{date}/{REGION}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz}\n{scope}\n{}",
        hex::encode(sha256(canonical.as_bytes()))
    );
    let k_date = hmac(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k_region = hmac(&k_date, REGION.as_bytes());
    let k_service = hmac(&k_region, b"s3");
    let k_signing = hmac(&k_service, b"aws4_request");
    let signature = hex::encode(hmac(&k_signing, to_sign.as_bytes()));
    vec![
        ("x-amz-date".to_owned(), amz),
        ("x-amz-content-sha256".to_owned(), payload),
        (
            "authorization".to_owned(),
            format!(
                "AWS4-HMAC-SHA256 Credential={id}/{scope}, SignedHeaders={names}, Signature={signature}"
            ),
        ),
    ]
}

#[cfg(test)]
#[path = "sigv4_tests.rs"]
mod tests;
