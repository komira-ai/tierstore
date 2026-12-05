//! The checks of the words of the core's requests, before the cache is asked: the keys and paths
//! of a put come from the names a job gives in the put directory, and a placement id from a
//! request. A request that fails one is answered `refused` and the words of its [`Refusal`].

#[cfg(any(target_os = "linux", test))]
use crate::journal::is_reserved;

/// The longest key of an S3 object, in bytes.
#[cfg(any(target_os = "linux", test))]
const MAX_KEY: usize = 1024;

/// Why a request is refused. The text follows `refused ` in the answer.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(in crate::server::treefs) enum Refusal {
    /// A digest that is not sixty-four lower-case hex digits: the digest of a put, which the put
    /// directory makes on Linux alone.
    #[cfg(any(target_os = "linux", test))]
    #[error("not a sha256 digest")]
    Digest,
    /// A key that is empty or longer than an S3 key.
    #[cfg(any(target_os = "linux", test))]
    #[error("not a usable key")]
    Key,
    /// A key under a prefix the proxy keeps for itself.
    #[cfg(any(target_os = "linux", test))]
    #[error("reserved key")]
    Reserved,
    /// A path that is not absolute: the staged file of a put.
    #[cfg(any(target_os = "linux", test))]
    #[error("not an absolute path")]
    Path,
    /// A placement id that is not thirty-two lower-case hex digits.
    #[error("not a placement id")]
    Placement,
}

/// Why the object key `text` cannot be written: empty, longer than an S3 key, or under a prefix
/// the proxy keeps for itself.
#[cfg(any(target_os = "linux", test))]
fn key(text: &str) -> Result<(), Refusal> {
    if text.is_empty() || text.len() > MAX_KEY {
        return Err(Refusal::Key);
    }
    if is_reserved(text) {
        return Err(Refusal::Reserved);
    }
    Ok(())
}

/// Why a put of the file at `path` as the object `target` is refused, once its digest is read: a
/// key that is not usable ([`key`]), a path that is not absolute.
#[cfg(any(target_os = "linux", test))]
pub(in crate::server::treefs) fn check_put(
    target: &str,
    path: &std::path::Path,
) -> Result<(), Refusal> {
    key(target)?;
    if !path.is_absolute() {
        return Err(Refusal::Path);
    }
    Ok(())
}

#[cfg(test)]
#[path = "checks_tests.rs"]
mod tests;
