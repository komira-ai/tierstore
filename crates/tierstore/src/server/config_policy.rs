//! The `[[policy]]` tables of the configuration file and the rules every shape applies to them.

use serde::Deserialize;

use super::config::{ConfigError, invalid};
use super::config_units::Dur;
use super::ops::ack::AckLevel;
use super::ops::ack::config_ack::{check_claim_segments, check_policy_levels};
use crate::journal::RESERVED_PREFIXES;

/// `[[policy]]`: what is done with the keys under a prefix.
#[derive(Debug, Deserialize)]
pub(super) struct Policy {
    /// The keys it is about: empty for all the rest, or ending in `/`.
    pub prefix: String,
    /// Whether to keep the keys under the prefix in the local cache. Only a cache node has one.
    #[serde(default)]
    pub cache: bool,
    /// How old a hit of a key under the prefix may be before it is checked against the upstream
    /// with one HEAD (`0s`: every hit); left out, `local_cache.revalidate_after` decides. Only a
    /// `cache = true` policy has one, and an object named by its hash is never checked.
    #[serde(default)]
    pub revalidate_after: Option<Dur>,
    /// The level of acknowledgement of the writes under the prefix, a floor (see `config_ack`):
    /// none, a write's answer is what it was before levels.
    #[serde(default)]
    pub ack: Option<AckLevel>,
    /// Who writes the keys under the prefix: `"node"`, this node alone, which opens the prefix to
    /// write-behind; none, any node.
    #[serde(default)]
    pub writers: Option<String>,
    /// The order group of the policy: none, its own.
    #[serde(default)]
    pub order: Option<String>,
    /// How many path segments below the prefix make a claimable prefix
    /// (`docs/design/write-behind-ownership.md` 4.1): the policy's prefix and exactly this many
    /// more segments. None: the prefix names no claimable prefix.
    #[serde(default)]
    pub claim_segments: Option<u32>,
}

/// Refuses the policies that are duplicates, overlap or name a reserved prefix, those that ask for
/// a cache when the shape has none (`caching` says whether it has), a `revalidate_after` on a
/// policy that keeps nothing, and those whose levels of acknowledgement the table of legal
/// combinations refuses (`check_policy_levels`); first, the `claim_segments` that the rules of the
/// claimable prefixes refuse (`check_claim_segments`).
pub(super) fn check_policies(policies: &[Policy], caching: bool) -> Result<(), ConfigError> {
    check_claim_segments(policies)?;
    for (at, policy) in policies.iter().enumerate() {
        let key = format!("policy[{at}]");
        let prefix = policy.prefix.as_str();
        if !prefix.is_empty() && !prefix.ends_with('/') {
            return Err(invalid(
                &format!("{key}.prefix"),
                format!("{prefix:?} does not end in /"),
            ));
        }
        if let Some(reserved) = RESERVED_PREFIXES
            .iter()
            .find(|name| prefix.starts_with(**name))
        {
            let why = format!("{prefix:?} is under {reserved:?}, which tierstore keeps for itself");
            return Err(invalid(&format!("{key}.prefix"), why));
        }
        if policy.cache && !caching {
            let why = "a node without [local_cache] keeps no cache: give it [local_cache]";
            return Err(invalid(&format!("{key}.cache"), why));
        }
        if policy.revalidate_after.is_some() && !policy.cache {
            let why = "a policy without cache = true keeps nothing to check: give it cache = true \
                       or leave out revalidate_after";
            return Err(invalid(&format!("{key}.revalidate_after"), why));
        }
        check_policy_levels(policy, &key, caching)?;
        for (before, other) in policies.iter().enumerate().take(at) {
            let (theirs, ours) = (other.prefix.as_str(), prefix);
            if theirs == ours {
                let why = format!("{ours:?} is also the prefix of policy[{before}]");
                return Err(invalid(&format!("{key}.prefix"), why));
            }
            let nested = !theirs.is_empty() && !ours.is_empty();
            if nested && (theirs.starts_with(ours) || ours.starts_with(theirs)) {
                let why = format!("{ours:?} overlaps {theirs:?} of policy[{before}]");
                return Err(invalid(&format!("{key}.prefix"), why));
            }
        }
    }
    Ok(())
}

/// Refuses a file whose `[[policy]]` tables keep nothing: a cache with no `cache = true` policy
/// would hold nothing.
pub(super) fn require_keeping(policies: &[Policy]) -> Result<(), ConfigError> {
    if policies.iter().any(|policy| policy.cache) {
        return Ok(());
    }
    let why = "no policy has cache = true, so nothing would be kept";
    Err(invalid("policy", why))
}

#[cfg(test)]
#[path = "config_policy_tests.rs"]
mod tests;
