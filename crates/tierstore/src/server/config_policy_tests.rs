//! `revalidate_after` of a `[[policy]]`: what the file makes of it, beside the cache's own
//! `local_cache.revalidate_after`, and the policies it is refused on.

use std::time::Duration;

use super::super::config::settings_from_text;
use super::super::config_cache::CacheSettings;
use super::super::config_testing::DEFAULTS;
use super::super::local_cache::CacheConfig;

/// A cache node's file without `[[policy]]` tables: each test adds its own.
const NODE: &str = r#"
[[interface]]
type   = "s3"
params = { addresses = ["127.0.0.1:0"] }

[server]
proxy_id        = "c1"
bucket          = "tier-bucket"
access_key_file = "key"

[local_cache]
path   = "/c"
budget = 1000

[cold_store]
kind             = "s3"
bucket           = "tier-cold"
endpoint         = "http://127.0.0.1:9"
credentials_file = "/k"
"#;

/// The cache that `NODE` with `extra` (a `[local_cache]` key or more tables) after it makes.
fn cache_of(extra: &str) -> CacheConfig {
    let settings = settings_from_text(&format!("{NODE}{extra}"), DEFAULTS).unwrap();
    let settings: CacheSettings = settings.into_cache().unwrap();
    settings.cache
}

/// The message of the refusal of `NODE` with `extra` after it.
fn refusal(extra: &str) -> String {
    let refused = settings_from_text(&format!("{NODE}{extra}"), DEFAULTS).unwrap_err();
    refused.to_string()
}

/// Asserts that a policy's `revalidate_after` is the cache's setting for that prefix, `0s`
/// included, that a policy without one is not listed, and that the cache's own setting stays what
/// `[local_cache]` says, left out here: `None`.
#[test]
fn a_policy_revalidate_after_is_the_setting_of_its_prefix() {
    let cache = cache_of(
        r#"
[[policy]]
prefix = "cas/"
cache  = true
revalidate_after = "0s"

[[policy]]
prefix = "tools/"
cache  = true
revalidate_after = "15m"

[[policy]]
prefix = "logs/"
cache  = true
"#,
    );
    let wanted = [
        ("cas/".to_owned(), Duration::ZERO),
        ("tools/".to_owned(), Duration::from_secs(900)),
    ];
    assert_eq!(cache.revalidate_prefixes, wanted);
    assert_eq!(cache.revalidate_after, None);
    assert_eq!(cache.policies.len(), 3);
}

/// Asserts that a file with no `revalidate_after` anywhere checks nothing, as before the key: the
/// cache's setting is `None` and no prefix has one.
#[test]
fn a_file_without_the_key_checks_no_hit() {
    let cache = cache_of("\n[[policy]]\nprefix = \"cas/\"\ncache  = true\n");
    assert_eq!(cache.revalidate_after, None);
    assert!(cache.revalidate_prefixes.is_empty());
}

/// Asserts that the cache's own `revalidate_after` and the policies' are kept apart: the cache's
/// is the setting of a prefix without its own, and a policy's of `""` is the setting of that
/// policy only, not the cache's.
#[test]
fn the_cache_setting_and_a_setting_of_the_empty_prefix_are_kept_apart() {
    let cache = cache_of(
        r#"
[[policy]]
prefix = "cas/"
cache  = true

[[policy]]
prefix = ""
cache  = true
revalidate_after = "1h"
"#,
    );
    assert_eq!(cache.revalidate_after, None);
    let wanted = [(String::new(), Duration::from_secs(3600))];
    assert_eq!(cache.revalidate_prefixes, wanted);

    let text = NODE.replacen(
        "budget = 1000\n",
        "budget = 1000\nrevalidate_after = \"30s\"\n",
        1,
    );
    let text = format!("{text}\n[[policy]]\nprefix = \"cas/\"\ncache  = true\n");
    let settings = settings_from_text(&text, DEFAULTS).unwrap();
    let both = settings.into_cache().unwrap().cache;
    assert_eq!(both.revalidate_after, Some(Duration::from_secs(30)));
    assert!(both.revalidate_prefixes.is_empty());
}

/// Asserts that a `revalidate_after` on a policy that keeps nothing, said or left out, is refused
/// naming the policy's key, with the whole message: there is no copy for it to check.
#[test]
fn a_revalidate_after_on_a_policy_that_keeps_nothing_is_refused() {
    let wanted = "policy[1].revalidate_after: a policy without cache = true keeps nothing to \
                  check: give it cache = true or leave out revalidate_after";
    for cache in ["cache = false\n", ""] {
        let refused = refusal(&format!(
            "\n[[policy]]\nprefix = \"cas/\"\ncache  = true\n\n[[policy]]\nprefix = \"\"\n{cache}revalidate_after = \"0s\"\n"
        ));
        assert_eq!(refused, wanted, "{cache:?}");
    }
}

/// Asserts that a value that is not a duration is refused naming the key and the kind of value
/// it takes, without the value.
#[test]
fn a_revalidate_after_that_is_not_a_duration_is_refused_without_the_value() {
    let refused =
        refusal("\n[[policy]]\nprefix = \"cas/\"\ncache  = true\nrevalidate_after = \"soon\"\n");
    let wanted = "revalidate_after: not a value this key takes (it is not shown); expected a \
                  duration such as";
    assert!(refused.contains(wanted), "{refused}");
    assert!(!refused.contains("soon"), "{refused}");
}
