//! The bench's clients: one request to a store whole, timed from its first byte sent to its last
//! byte received. The same code serves both arms, the node's front and `fake-s3`.

use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream;
use objstore_s3::s3::S3Store;
use objstore_s3::{BodyStream, ObjectKey, ObjectStore as _};

use super::data;
use crate::clock::Stopwatch;

/// The size of the pieces a body is sent in.
const PIECE: usize = 256 << 10;

/// The key `name` of a store, or why it is none.
pub(super) fn key(name: &str) -> Result<ObjectKey, String> {
    ObjectKey::new(name).map_err(|why| format!("the key {name}: {why}"))
}

/// The body `bytes` as the pieces a streamed PUT sends.
fn pieces(bytes: &Bytes) -> BodyStream {
    let sliced: Vec<Result<Bytes, objstore_s3::ObjectStoreError>> = (0..bytes.len())
        .step_by(PIECE)
        .map(|from| Ok(bytes.slice(from..bytes.len().min(from + PIECE))))
        .collect();
    stream::iter(sliced).boxed()
}

/// Writes `bytes` under `key` as one streamed PUT (a body sent as `UNSIGNED-PAYLOAD`, hashed by
/// no one): the time it took.
///
/// # Errors
/// The store refused or failed the write, as text naming the key.
pub(super) async fn put(
    store: &S3Store,
    key: &ObjectKey,
    bytes: &Bytes,
) -> Result<Duration, String> {
    let clock = Stopwatch::start();
    store
        .put_stream(key, bytes.len() as u64, pieces(bytes))
        .await
        .map_err(|why| format!("PUT {key}: {why}"))?;
    Ok(clock.elapsed())
}

/// Whether the `got` bytes that came and the `size` the answer said (if it said) are the `len` of
/// the object.
///
/// # Errors
/// The answer said another size than `len`, or another count of bytes than `len` came.
fn check_size(key: &ObjectKey, size: Option<u64>, got: u64, len: u64) -> Result<(), String> {
    if size.is_some_and(|size| size != len) || got != len {
        return Err(format!(
            "GET {key}: {got} bytes came, the answer said {size:?}, the object has {len}"
        ));
    }
    Ok(())
}

/// Reads the whole object under `key`, which is the `len` bytes of `seed`, as one GET drained to
/// its end: the time it took. The bytes are checked after the clock stopped.
///
/// # Errors
/// The store failed or refused the read, answered another size than `len`, or gave bytes other
/// than the object's, as text naming the key.
pub(super) async fn get(
    store: &S3Store,
    key: &ObjectKey,
    seed: u64,
    len: u64,
) -> Result<Duration, String> {
    let clock = Stopwatch::start();
    let mut read = store
        .get_stream(key, None)
        .await
        .map_err(|why| format!("GET {key}: {why}"))?;
    let mut pieces = Vec::new();
    while let Some(piece) = read.body.next().await {
        pieces.push(piece.map_err(|why| format!("GET {key}: the body: {why}"))?);
    }
    let took = clock.elapsed();
    let got: u64 = pieces.iter().map(|piece| piece.len() as u64).sum();
    check_size(key, read.size, got, len)?;
    let mut offset = 0;
    for piece in &pieces {
        if let Some(at) = data::first_wrong(seed, offset, piece) {
            return Err(format!("GET {key}: the byte at {at} is not the object's"));
        }
        offset += piece.len() as u64;
    }
    Ok(took)
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
