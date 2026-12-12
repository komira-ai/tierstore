//! `Cli::check_config_text`: what the loader says of a file of any shape, given as its text.

use super::Cli;
use crate::server::config_testing::MINIMAL;

/// A cache node's file (`[local_cache]` and `[cold_store]`, no `[hot_store]`).
const CACHE_NODE: &str = r#"[[interface]]
type   = "s3"
params = { port = 9300 }

[server]
proxy_id        = "c1"
bucket          = "cas"
access_key_file = "/etc/tierstore/access.key"

[local_cache]
path   = "/var/lib/tierstore-cache/cas"
budget = "185GiB"

[cold_store]
kind = "memory"

[[policy]]
prefix = "cas/"
cache  = true
"#;

/// What `check_config_text` gives for `text`, its refusal as the message a start prints.
fn checked(text: &str) -> Result<Vec<String>, String> {
    Cli::check_config_text(text).map_err(|why| why.to_string())
}

/// Asserts that a storage node's file and a cache node's file, each of keys this release knows,
/// give no warning: the check is not of one shape alone, and the key file they name, which is
/// not there, is not read.
#[test]
fn a_file_of_known_keys_gives_no_warning_whatever_its_shape() {
    assert_eq!(checked(MINIMAL), Ok(Vec::new()));
    assert_eq!(checked(CACHE_NODE), Ok(Vec::new()));
}

/// Asserts that a key and a table this release does not know give the warnings a start prints,
/// one for each, sorted, word for word.
#[test]
fn unknown_keys_give_the_warnings_of_a_start_one_for_each() {
    let text =
        MINIMAL.replacen("[server]\n", "[server]\nnew_knob = 1\n", 1) + "\n[future]\nx = 1\n";
    assert_eq!(
        checked(&text),
        Ok(vec![
            "tierstore: config key future is not known to this release and is ignored".to_owned(),
            "tierstore: config key server.new_knob is not known to this release and is ignored"
                .to_owned(),
        ])
    );
}

/// Asserts that a file the loader refuses gives the start's refusal, here a secret written in the
/// file, by its whole message.
#[test]
fn a_refused_file_gives_the_refusal_of_a_start() {
    let text = MINIMAL.replacen("[server]\n", "[server]\nsecret_access_key = \"x\"\n", 1);
    assert_eq!(
        checked(&text),
        Err(
            "server.secret_access_key: a secret is never in the file; give the path of the file \
             that holds it (a key whose name ends in _file)"
                .to_owned()
        )
    );
}

/// Asserts that text that is not TOML is refused with the line and column of the fault.
#[test]
fn text_that_is_not_toml_is_refused_with_its_place() {
    let refused = checked("[server\n").expect_err("not TOML");
    assert!(refused.starts_with("line 1, column "), "{refused}");
}
