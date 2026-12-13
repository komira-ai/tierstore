//! `tierstore outbox claim`, `renew`, `release` and `lost`: the claim calls of the node
//! (`server::ops::outbox_calls::claim_calls`; `docs/design/write-behind-ownership.md` 4.2), and
//! the call that takes a node that is gone out of the earlier claimants of the claim objects
//! (`server::ops::outbox_calls`, 4.4), made on the node's own front as `list` and `drop` are.
//!
//! ```text
//! tierstore outbox claim <prefix> <generation | next> --valid-for-ms <ms> [--config <node file>]
//! tierstore outbox renew <prefix> <generation> --valid-for-ms <ms> [--config <node file>]
//! tierstore outbox release <prefix> <generation> [--config <node file>]
//! tierstore outbox lost <node> [--config <node file>]
//! ```
//!
//! Each says on standard output what the node did: the generation it holds the claim of `prefix`
//! at, and, for a release, how many of its records under `prefix` have not passed; for `lost`, how
//! many claim objects listed the node, and how many it left as they were because they do not read.

use std::io::Write;
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::json;

use super::{Front, Knobs, VerbError, escaped, say};
use crate::server::ops::outbox_calls::LOST;
use crate::server::ops::outbox_calls::claim_calls::{CLAIM, RELEASE, RENEW};

// The arguments of `outbox claim` (a plain comment: the variant's doc is the subcommand's help).
#[derive(Debug, clap::Args)]
pub(super) struct ClaimArgs {
    /// The node's configuration file, whose `s3` interface and key the call uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory).
    #[arg(long, value_name = "PATH")]
    pub(super) config: Option<PathBuf>,
    /// The claimable prefix: a policy's prefix and exactly its claim_segments more segments, each ended by a slash.
    #[arg(value_name = "PREFIX")]
    pub(super) prefix: String,
    /// The generation to claim, at least 1, or `next` for one more than the stored generation.
    #[arg(value_name = "GENERATION")]
    pub(super) generation: Generation,
    /// How long the claim holds from now unless it is renewed, in milliseconds.
    #[arg(long, value_name = "MS")]
    pub(super) valid_for_ms: u64,
}

// The arguments of `outbox renew`.
#[derive(Debug, clap::Args)]
pub(super) struct RenewArgs {
    /// The node's configuration file, whose `s3` interface and key the call uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory).
    #[arg(long, value_name = "PATH")]
    pub(super) config: Option<PathBuf>,
    /// The claimable prefix.
    #[arg(value_name = "PREFIX")]
    pub(super) prefix: String,
    /// The generation the node holds.
    #[arg(value_name = "GENERATION")]
    pub(super) generation: u64,
    /// How long the claim holds from now unless it is renewed again, in milliseconds.
    #[arg(long, value_name = "MS")]
    pub(super) valid_for_ms: u64,
}

// The arguments of `outbox release`.
#[derive(Debug, clap::Args)]
pub(super) struct ReleaseArgs {
    /// The node's configuration file, whose `s3` interface and key the call uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory).
    #[arg(long, value_name = "PATH")]
    pub(super) config: Option<PathBuf>,
    /// The claimable prefix.
    #[arg(value_name = "PREFIX")]
    pub(super) prefix: String,
    /// The generation the node holds.
    #[arg(value_name = "GENERATION")]
    pub(super) generation: u64,
}

// The arguments of `outbox lost`.
#[derive(Debug, clap::Args)]
pub(super) struct LostArgs {
    /// The node's configuration file, whose `s3` interface and key the call uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory).
    #[arg(long, value_name = "PATH")]
    pub(super) config: Option<PathBuf>,
    /// The id of the node that is gone for good, as its file `node` in its outbox directory and the claim objects name it.
    #[arg(value_name = "NODE")]
    pub(super) node: String,
}

/// The generation a claim asks for: a number, or `next`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Generation {
    /// This one.
    At(u64),
    /// One more than the stored generation.
    Next,
}

impl std::str::FromStr for Generation {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text == "next" {
            return Ok(Self::Next);
        }
        text.parse()
            .map(Self::At)
            .map_err(|_| format!("{text:?} is neither a generation (a number) nor next"))
    }
}

/// The answer of a claim, a renewal or a release. A field the verb does not know is ignored.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Claimed {
    prefix: String,
    generation: u64,
    unpassed: u64,
}

/// The claim the arguments ask for: what it says on `out`, or why it failed.
pub(super) async fn claim(
    front: &Front,
    args: &ClaimArgs,
    out: &mut dyn Write,
    knobs: &Knobs<'_>,
) -> Result<(), VerbError> {
    let generation = match args.generation {
        Generation::At(generation) => json!(generation),
        Generation::Next => json!("next"),
    };
    let body = json!({
        "prefix": args.prefix,
        "generation": generation,
        "valid_for_ms": args.valid_for_ms,
    });
    let body = body.to_string();
    let answer: Claimed = front.ask(knobs, "POST", CLAIM, body.as_bytes()).await?;
    let prefix = escaped(&answer.prefix);
    say(
        out,
        &format!("claimed {prefix} at generation {}", answer.generation),
    )
}

/// The renewal the arguments ask for: what it says on `out`, or why it failed.
pub(super) async fn renew(
    front: &Front,
    args: &RenewArgs,
    out: &mut dyn Write,
    knobs: &Knobs<'_>,
) -> Result<(), VerbError> {
    let body = json!({
        "prefix": args.prefix,
        "generation": args.generation,
        "valid_for_ms": args.valid_for_ms,
    });
    let body = body.to_string();
    let answer: Claimed = front.ask(knobs, "POST", RENEW, body.as_bytes()).await?;
    let prefix = escaped(&answer.prefix);
    say(
        out,
        &format!("renewed {prefix} at generation {}", answer.generation),
    )
}

/// The release the arguments ask for: what it says on `out`, or why it failed.
pub(super) async fn release(
    front: &Front,
    args: &ReleaseArgs,
    out: &mut dyn Write,
    knobs: &Knobs<'_>,
) -> Result<(), VerbError> {
    let body = json!({"prefix": args.prefix, "generation": args.generation});
    let body = body.to_string();
    let answer: Claimed = front.ask(knobs, "POST", RELEASE, body.as_bytes()).await?;
    let Claimed {
        prefix,
        generation,
        unpassed,
    } = answer;
    let prefix = escaped(&prefix);
    let line = format!(
        "released {prefix} at generation {generation}; {unpassed} records of this node under it have not passed"
    );
    say(out, &line)
}

/// The answer of `outbox lost`. A field the verb does not know is ignored.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Lost {
    node: String,
    claims: u64,
    unreadable: u64,
}

/// The `outbox lost` the arguments ask for: what it says on `out`, or why it failed.
pub(super) async fn lost(
    front: &Front,
    args: &LostArgs,
    out: &mut dyn Write,
    knobs: &Knobs<'_>,
) -> Result<(), VerbError> {
    let body = json!({"node": args.node}).to_string();
    let answer: Lost = front.ask(knobs, "POST", LOST, body.as_bytes()).await?;
    let Lost {
        node,
        claims,
        unreadable,
    } = answer;
    let node = escaped(&node);
    let line = format!(
        "{node} is no longer an earlier claimant in {claims} claim objects; {unreadable} claim objects do not read and were left as they are"
    );
    say(out, &line)
}

#[cfg(test)]
#[path = "outbox_claims_tests.rs"]
mod tests;
