//! What the tests of `tierstore outbox` share: a run of the verb off the runtime a node is served
//! on, and the node file of a cache node whose front is at an address, whose outbox has a
//! `state_prefix` and whose upstream is a directory.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use super::outbox::{Knobs, run_with};
use super::testing::args;
use crate::TestClock;
use crate::server::combined_cli_tests::Node as Scratch;
use crate::server::testing::{KEY_ID, NOW, SECRET};

/// What a run of the verb gave: its status and what it wrote to standard output and error.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Ran {
    pub(super) code: String,
    pub(super) out: String,
    pub(super) err: String,
}

/// Runs `tierstore outbox <words>` at the time the servers of the tests have, with a call that
/// may take `timeout`, off the runtime the node under test is served on.
pub(super) async fn verb_within(words: &[&str], timeout: Duration) -> Ran {
    let words: Vec<String> = words.iter().map(|&word| word.to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        let clock = TestClock::new();
        clock.set(NOW);
        let knobs = Knobs {
            clock: &clock,
            timeout,
        };
        let mut all = vec!["outbox"];
        all.extend(words.iter().map(String::as_str));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_with(&args(&all), &mut out, &mut err, &knobs);
        Ran {
            code: format!("{code:?}"),
            out: String::from_utf8(out).expect("text"),
            err: String::from_utf8(err).expect("text"),
        }
    })
    .await
    .expect("the verb ends")
}

/// [`verb_within`] with a call that may take a minute.
pub(super) async fn verb(words: &[&str]) -> Ran {
    verb_within(words, Duration::from_secs(60)).await
}

/// The scratch directory of a test: the node file it writes and the directories it names.
pub(super) struct Files {
    pub(super) scratch: Scratch,
}

impl Files {
    /// The scratch directory, whose key file holds the full key of the servers of the tests
    /// (`server::testing`), the key a node served from them is called with.
    pub(super) fn new(name: &str) -> Self {
        let scratch = Scratch::new(name);
        std::fs::write(&scratch.key, format!("{KEY_ID}\n{SECRET}\n")).expect("the key file");
        Self { scratch }
    }

    /// The directory that is the node's upstream.
    pub(super) fn upstream(&self) -> PathBuf {
        self.scratch.dir.path().join("upstream")
    }

    /// The text of the file of a cache node whose front is at `at` and whose outbox has
    /// `state_prefix` (none: the key is left out).
    pub(super) fn text(&self, at: SocketAddr, state_prefix: Option<&str>) -> String {
        let dir = self.scratch.dir.path().display();
        let key = self.scratch.key.display();
        let upstream = self.upstream();
        let prefix = state_prefix.map_or_else(String::new, |p| format!("state_prefix = {p:?}\n"));
        format!(
            r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["{at}"] }}

[server]
proxy_id        = "n1"
bucket          = "tier-bucket"
access_key_file = "{key}"

[local_cache]
path          = "{dir}/cache"
budget        = "1GiB"
write_through = true

[local_cache.outbox]
path   = "{dir}/outbox"
budget = "1GiB"
{prefix}
[cold_store]
kind = "dir"
path = "{upstream}"

[[policy]]
prefix = "cas/"
cache  = true
"#,
            upstream = upstream.display()
        )
    }

    /// Writes the node file, and gives its path.
    pub(super) fn write(&self, at: SocketAddr, state_prefix: Option<&str>) -> PathBuf {
        let file = self.scratch.dir.path().join("node.toml");
        std::fs::write(&file, self.text(at, state_prefix)).expect("the node file");
        file
    }
}
