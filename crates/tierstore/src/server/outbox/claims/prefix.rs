//! Claimable prefixes (`docs/design/write-behind-ownership.md` 4.1): a policy's prefix and exactly
//! `claim_segments` more path segments. Every key with more segments than that below the policy's
//! prefix has exactly one, so two claims never nest; a key with as many or fewer has none, and is
//! never written behind.

use std::num::NonZeroU32;

/// The claimable prefix of `key` under the policy of prefix `policy` and `segments` claim
/// segments: `policy` and the first `segments` segments of the rest of `key`, each with the `/`
/// that ends it. None when `key` is not under `policy`, has no more than `segments` segments below
/// it, or one of those segments is empty (`a//b`): such a key is never claimed.
pub(crate) fn claimable<'k>(policy: &str, segments: NonZeroU32, key: &'k str) -> Option<&'k str> {
    if !super::CLAIMS {
        return None;
    }
    let mut rest = key.strip_prefix(policy)?;
    let mut end = policy.len();
    for _ in 0..segments.get() {
        let (segment, after) = rest.split_once('/')?;
        if segment.is_empty() {
            return None;
        }
        end += segment.len() + 1;
        rest = after;
    }
    (!rest.is_empty()).then(|| &key[..end])
}

/// Whether `prefix` is itself a claimable prefix of the policy of prefix `policy` and `segments`
/// claim segments: the claimable prefix of every key under it, and not of a key beside it.
pub(crate) fn is_claimable(policy: &str, segments: NonZeroU32, prefix: &str) -> bool {
    // A key one segment below `prefix` has `prefix` as its claimable prefix only if `prefix` is
    // the policy's prefix and exactly `segments` segments, each ended by its `/`.
    let below = format!("{prefix}k");
    claimable(policy, segments, &below) == Some(prefix)
}
