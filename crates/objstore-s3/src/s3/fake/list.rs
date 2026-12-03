//! ListObjectsV2 of the service: in key order, as a general purpose bucket lists, or as a
//! directory bucket of S3 Express One Zone lists ([`FakeS3::list_as_directory_bucket`]).
//!
//! A directory bucket gives its keys in an order of its own, not in key order, and refuses
//! `start-after` with 501 `NotSupported`; only its continuation tokens resume a listing. Here
//! that order is the order of a hash of each key (the same in every run, and one that does not
//! follow the keys), and a continuation token names the place in that order after the last key of
//! the page before, so that a key held all through a listing is in it once whatever is written
//! or deleted between its pages, as on S3.

use std::hash::{DefaultHasher, Hash, Hasher};

use super::dates::iso_date;
use super::escape::{unescape, xml_text};
use super::{FakeS3, Request, State, Stored, answer, error};

impl FakeS3 {
    /// From now on lists as a directory bucket does (module docs): in an order that is not the
    /// order of the keys, with continuation tokens of its own, and a request that names
    /// `start-after` answered 501 `NotSupported`.
    pub fn list_as_directory_bucket(&self) {
        self.lock().directory = true;
    }
}

/// Where `key` stands in a directory bucket's listing: the hash of the key, then the key, so
/// that two keys of one hash still have an order.
fn place(key: &str) -> (u64, &str) {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    (hasher.finish(), key)
}

/// The continuation token of a directory bucket's page whose last key is `key`: its place, in hex.
fn token_of(key: &str) -> String {
    let (hash, key) = place(key);
    format!("{hash:016x}{}", hex::encode(key))
}

/// The place a token of [`token_of`] names, or `None` for a token this service did not issue.
fn place_of(token: &str) -> Option<(u64, String)> {
    let hash = u64::from_str_radix(token.get(..16)?, 16).ok()?;
    let key = String::from_utf8(hex::decode(token.get(16..)?).ok()?).ok()?;
    Some((hash, key))
}

/// A ListObjectsV2: at most `max-keys` of the keys under `prefix`, after the continuation token or,
/// without one, after `start-after`; for a directory bucket, in its own order (module docs).
pub(super) fn list(state: &State, request: &Request) -> Vec<u8> {
    let query = |name: &str| request.query.get(name).map(|value| unescape(value));
    let prefix = query("prefix").unwrap_or_default();
    let max_keys: usize = query("max-keys")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    let token = query("continuation-token");
    let under = state
        .objects
        .iter()
        .filter(|(key, _)| key.starts_with(&prefix));
    let matching: Vec<(&String, &Stored)> = if state.directory {
        if query("start-after").is_some() {
            return error("501 Not Implemented", "NotSupported");
        }
        let from = match token.as_deref().map(place_of) {
            None => None,
            Some(Some(from)) => Some(from),
            Some(None) => return error("400 Bad Request", "InvalidArgument"),
        };
        let mut matching: Vec<(&String, &Stored)> = under
            .filter(|(key, _)| {
                let (hash, key) = place(key);
                from.as_ref()
                    .is_none_or(|(at, after)| (hash, key) > (*at, after.as_str()))
            })
            .collect();
        matching.sort_by_key(|(key, _)| place(key));
        matching
    } else {
        let after = token.or_else(|| query("start-after")).unwrap_or_default();
        under
            .filter(|(key, _)| key.as_str() > after.as_str())
            .collect()
    };
    let page = &matching[..matching.len().min(max_keys)];
    let mut body = String::from("<ListBucketResult>");
    for (key, stored) in page {
        body.push_str(&format!(
            "<Contents><Key>{}</Key><Size>{}</Size>\
             <LastModified>{}</LastModified><ETag>{}</ETag></Contents>",
            xml_text(key),
            stored.kept.len,
            iso_date(stored.modified),
            stored.etag()
        ));
    }
    let more = page.last().filter(|_| matching.len() > page.len());
    let tail = match more {
        Some((last, _)) => {
            let next = if state.directory {
                token_of(last)
            } else {
                xml_text(last)
            };
            format!(
                "<IsTruncated>true</IsTruncated>\
                 <NextContinuationToken>{next}</NextContinuationToken>"
            )
        }
        None => "<IsTruncated>false</IsTruncated>".to_owned(),
    };
    body.push_str(&tail);
    body.push_str("</ListBucketResult>");
    answer("200 OK", &[], body.as_bytes())
}

#[cfg(test)]
#[path = "list_tests.rs"]
mod tests;
