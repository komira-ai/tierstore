//! The verb `tierstore outbox`: the operator's view of the outbox of a node that writes behind
//! (`docs/design/ack-levels.md` 5.2, 7.2, 7.4 and 9).
//!
//! ```text
//! tierstore outbox list [--conflicts | --fenced] [--config <node file>]
//! tierstore outbox drop <seq> [--config <node file>]
//! tierstore outbox claim <prefix> <generation | next> --valid-for-ms <ms> [--config <node file>]
//! tierstore outbox renew <prefix> <generation> --valid-for-ms <ms> [--config <node file>]
//! tierstore outbox release <prefix> <generation> [--config <node file>]
//! tierstore outbox lost <node> [--config <node file>]
//! ```
//!
//! `list` and `drop` call the running node, on the first address of the `s3` interface of its file
//! (a wildcard address is reached on loopback), over plain HTTP, signed for `server.region` with
//! the node's own key, `server.access_key_file`: the calls of `server::outbox_calls`. A front that
//! serves HTTPS is refused. The node file is `--config`, by default the package's:
//! `/etc/tierstore/config.toml` on Linux, `/usr/local/tierstore/etc/tierstore.toml` on macOS.
//!
//! `list` prints the records the node keeps for the operator, each a line of tab-separated
//! fields on standard output, `kept`, the sequence number, why (`conflict`, `refused`,
//! `read_back` or `fenced`), the key and the words that say why; then the losses the node has
//! named, each `lost`, the sequence number, why (`sync_failed`, `read_back`, `missing_at_start`,
//! `dropped` or `fenced`) and the key. `--conflicts` prints only the kept records that are
//! conflicts (a create-only copy that found other bytes under its key upstream), and `--fenced`
//! only those that are fenced (an overwrite or a delete that a `HEAD` showed an object of a higher
//! generation for, which the node never copies); neither prints the losses, and the two are not
//! given together. One line on standard error says how many records have not passed, how many are
//! kept and how many lost are named, and how many more the node cut from its lists.
//!
//! `drop <seq>` drops the record the node keeps for the operator, as `list` numbers it: it is
//! never copied, it is counted and named lost (a fenced record was counted when it was fenced),
//! and the records of its key and the barriers of its group go on. It says so on standard output.
//!
//! `claim`, `renew` and `release` make the claim calls of the node
//! (`docs/design/write-behind-ownership.md` 4.2), and `lost` takes a node that is gone out of the
//! earlier claimants of the claim objects (4.4): see `outbox_claims`.
//!
//! The exit status is 0 when the verb did what it says, 2 for a command line or a node file it
//! cannot use, and 1 for every other failure, with one line on standard error: a node that cannot
//! be reached, or that answers something else than the call's answer, the answer's own words
//! among them.

use std::ffi::OsString;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use bytes::Bytes;
use clap::{Parser, Subcommand};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::net::TcpStream;

use super::tree::{config_path, front_settings, loopback};
use super::{VerbError, block_on, finished, parsed};
use crate::server::auth::Signer;
use crate::server::config::{Host, PerRun};
use crate::server::config_load::load;
use crate::server::keys::read_credentials;
use crate::server::ops::outbox_calls::{DROP, LIST};
use crate::{Clock, SystemClock};
use claims::{ClaimArgs, LostArgs, ReleaseArgs, RenewArgs};

/// The name of the verb.
pub(super) const VERB: &str = "outbox";

/// How long a call may take, from the connection to the whole answer.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// The most bytes of an answer the verb reads: a list is cut at the node's `report_keys`, which
/// is at most a million keys.
const ANSWER_LIMIT: usize = 256 << 20;

/// The arguments of the verb.
#[derive(Debug, Parser)]
#[command(
    about = "The outbox of a node that writes behind: the records it keeps for the operator, the drop of one, and the node's claims"
)]
pub(super) struct Args {
    #[command(subcommand)]
    command: Command,
}

/// What is done with the outbox.
#[derive(Debug, Subcommand)]
enum Command {
    /// List the records the node keeps for the operator (a conflict, a refusal of the upstream) and the records it has lost.
    List(ListArgs),
    /// Drop a record the node keeps for the operator: it is never copied, it is counted lost, and the records behind it go on.
    Drop(DropArgs),
    /// Claim a claimable prefix for the node at a generation: from then until the claim's deadline the node answers writes under it at page or disk.
    Claim(ClaimArgs),
    /// Move the deadline of the node's live claim of a prefix, with no request to the upstream.
    Renew(RenewArgs),
    /// End the node's claim of a prefix at once, and say how many of its records under it have not passed.
    Release(ReleaseArgs),
    /// Take a node that is gone for good out of the earlier claimants of every claim object, so that no claim waits for it.
    Lost(LostArgs),
}

// The arguments of `outbox list` (a plain comment: the variant's doc is the subcommand's help).
#[derive(Debug, clap::Args)]
struct ListArgs {
    /// The node's configuration file, whose `s3` interface and key the call uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// Only the kept records that are conflicts: a create-only copy found other bytes under its key upstream.
    #[arg(long)]
    conflicts: bool,
    /// Only the kept records that are fenced: an overwrite or a delete of a generation below the one a HEAD showed under its key, which the node never copies.
    #[arg(long, conflicts_with = "conflicts")]
    fenced: bool,
}

/// Which kept records `outbox list` prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Only {
    /// Every kept record, and the losses.
    All,
    /// The conflicts, and no losses.
    Conflicts,
    /// The fenced records, and no losses.
    Fenced,
}

impl Only {
    /// The records the flags of `list` ask for.
    fn of(args: &ListArgs) -> Self {
        match (args.conflicts, args.fenced) {
            (true, _) => Self::Conflicts,
            (false, true) => Self::Fenced,
            (false, false) => Self::All,
        }
    }

    /// Whether a kept record that is kept as `why` is printed.
    fn prints(self, why: &str) -> bool {
        match self {
            Self::All => true,
            Self::Conflicts => why == "conflict",
            Self::Fenced => why == "fenced",
        }
    }
}

// The arguments of `outbox drop`.
#[derive(Debug, clap::Args)]
struct DropArgs {
    /// The node's configuration file, whose `s3` interface and key the call uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// The sequence number of the record, as `outbox list` shows it.
    #[arg(value_name = "SEQ")]
    seq: u64,
}

/// What a run of the verb is made with besides its arguments.
pub(super) struct Knobs<'k> {
    /// The clock the requests are stamped with: the node refuses a request more than 15 minutes
    /// from its own time.
    pub clock: &'k dyn Clock,
    /// How long a call to the node may take.
    pub timeout: Duration,
}

/// The records of the answer of the list call. A field the answer lacks is empty, and a field this
/// verb does not know is ignored.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Listing {
    unpassed: u64,
    kept: Vec<KeptEntry>,
    more_kept: u64,
    lost: Vec<LostEntry>,
    more_lost: u64,
}

/// A record the node keeps for the operator.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct KeptEntry {
    seq: u64,
    key: String,
    why: String,
    detail: String,
}

/// A record the node has lost.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LostEntry {
    seq: u64,
    key: String,
    why: String,
}

/// The answer of the drop call.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Dropped {
    dropped: KeptEntry,
}

/// What a verb reads of a node file to call the node.
#[derive(Debug, PartialEq, Eq)]
struct Front {
    /// Where the front listens, a wildcard address as loopback.
    at: SocketAddr,
    /// `server.region`.
    region: String,
    /// `server.access_key_file`.
    key_file: PathBuf,
}

/// The address the verb calls: the first of `listen`, a wildcard as loopback.
///
/// # Errors
/// There is no address.
fn address(listen: &[SocketAddr], path: &Path) -> Result<SocketAddr, String> {
    listen
        .first()
        .copied()
        .map(loopback)
        .ok_or_else(|| format!("{}: the file has no s3 interface", path.display()))
}

impl Front {
    /// What the node file at `path` says of its front.
    ///
    /// # Errors
    /// The file does not load, its front serves HTTPS, or it has no address.
    fn read(path: &Path) -> Result<Self, String> {
        let per_run = PerRun {
            drain_lb_wait: None,
            drain_deadline: None,
            state_dir: None,
            host: Host::SYSTEM,
        };
        let loaded = load(path, per_run).map_err(|why| why.to_string())?;
        Self::of(front_settings(loaded), path)
    }

    /// The same, of the front a file's settings made.
    fn of(front: crate::server::front::FrontSettings, path: &Path) -> Result<Self, String> {
        if front.tls.tls_cert.is_some() {
            return Err(format!(
                "{}: the s3 interface serves HTTPS (server.tls_cert_file), and tierstore outbox sends plain HTTP to the local node",
                path.display()
            ));
        }
        Ok(Self {
            at: address(&front.listen, path)?,
            region: front.region,
            key_file: front.access_key_file,
        })
    }

    /// The call `method path` with `body`, signed with the node's own key, and what the node
    /// answered: its status and its body.
    async fn call(
        &self,
        knobs: &Knobs<'_>,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> Result<(StatusCode, Bytes), VerbError> {
        let (id, secret) = read_credentials("server.access_key_file", &self.key_file)
            .map_err(VerbError::Refused)?;
        let host = self.at.to_string();
        let signer = Signer {
            host: &host,
            region: &self.region,
            key: (&id, &secret),
        };
        let payload = hex::encode(Sha256::digest(body));
        let request = signer
            .request(knobs.clock.now(), (method, path), &[], &payload, body)
            .map_err(|why| VerbError::Refused(why.to_string()))?;
        let sent = exchange(self.at, request);
        let timeout = knobs.timeout;
        let at = self.at;
        tokio::time::timeout(timeout, sent)
            .await
            .unwrap_or_else(|_| Err(format!("no answer from {at} within {timeout:?}")))
            .map_err(VerbError::Refused)
    }

    /// The JSON of the node's answer to `method path` with `body`, when it is a 200.
    ///
    /// # Errors
    /// The node cannot be called, or does not answer 200 JSON: its words are the error's.
    async fn ask<A: for<'de> Deserialize<'de>>(
        &self,
        knobs: &Knobs<'_>,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> Result<A, VerbError> {
        let (status, bytes) = self.call(knobs, method, path, body).await?;
        if status != StatusCode::OK {
            return Err(VerbError::Refused(refusal(status, &bytes)));
        }
        serde_json::from_slice(&bytes).map_err(|why| {
            VerbError::Refused(format!(
                "the node's answer is not what this call answers: {why}"
            ))
        })
    }
}

/// Sends `request` to `at` over a connection of its own and reads the answer whole.
async fn exchange(
    at: SocketAddr,
    request: Request<Full<Bytes>>,
) -> Result<(StatusCode, Bytes), String> {
    let stream = TcpStream::connect(at)
        .await
        .map_err(|why| format!("connecting to {at}: {why}"))?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|why| format!("the call to {at}: {why}"))?;
    tokio::spawn(async move {
        // How the connection ended is what the answer said: a failure shows in it.
        let _ = connection.await;
    });
    let response = sender
        .send_request(request)
        .await
        .map_err(|why| format!("the call to {at}: {why}"))?;
    let (parts, body) = response.into_parts();
    let body = Limited::new(body, ANSWER_LIMIT)
        .collect()
        .await
        .map_err(|why| format!("the answer of {at}: {why}"))?;
    Ok((parts.status, body.to_bytes()))
}

/// `text` with the characters that would forge a line or a field written as they are: a backslash,
/// a tab, a newline, a carriage return and every other control character, as `\\`, `\t`, `\n`,
/// `\r` and `\u{..}`. The key of a record and the text of a node are the node's, and may hold any.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            ch if ch.is_control() => out.extend(ch.escape_default()),
            ch => out.push(ch),
        }
    }
    out
}

/// The words of a refusal: the status and, when the body is an S3 error document, its code and
/// message.
fn refusal(status: StatusCode, body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let parsed = roxmltree::Document::parse(&text);
    let field = |name: &str| {
        let doc = parsed.as_ref().ok()?;
        let found = doc.descendants().find(|node| node.has_tag_name(name))?;
        found.text().map(str::to_owned)
    };
    match (field("Code"), field("Message")) {
        (Some(code), Some(message)) => {
            let (code, message) = (escaped(&code), escaped(&message));
            format!("the node answered {status}: {code}: {message}")
        }
        _ => format!("the node answered {status}"),
    }
}

/// Writes `line` and a newline to `out`.
fn say(out: &mut dyn Write, line: &str) -> Result<(), VerbError> {
    writeln!(out, "{line}").map_err(VerbError::Output)
}

/// What the list call answers, as the verb prints it: the lines of standard output (the kept
/// records, only the conflicts or only the fenced ones as `only` says, then the lost ones unless
/// it does) and the line of standard error.
fn lines(listing: &Listing, only: Only) -> (Vec<String>, String) {
    let kept = listing.kept.iter().filter(|entry| only.prints(&entry.why));
    let mut out: Vec<String> = kept
        .map(|entry| {
            let KeptEntry {
                seq,
                key,
                why,
                detail,
            } = entry;
            let (key, detail) = (escaped(key), escaped(detail));
            format!("kept\t{seq}\t{why}\t{key}\t{detail}")
        })
        .collect();
    if only == Only::All {
        let lost = listing.lost.iter();
        out.extend(lost.map(|entry| {
            let LostEntry { seq, key, why } = entry;
            let key = escaped(key);
            format!("lost\t{seq}\t{why}\t{key}")
        }));
    }
    let mut summary = format!(
        "outbox: {} records not passed, {} kept, {} lost named",
        listing.unpassed,
        listing.kept.len(),
        listing.lost.len()
    );
    if listing.more_kept > 0 {
        summary.push_str(&format!(", {} more kept not named", listing.more_kept));
    }
    if listing.more_lost > 0 {
        summary.push_str(&format!(", {} more lost not named", listing.more_lost));
    }
    (out, summary)
}

/// The list the arguments ask for: what it says on `out` and `err`, or why it failed.
async fn list(
    front: &Front,
    only: Only,
    out: &mut dyn Write,
    err: &mut dyn Write,
    knobs: &Knobs<'_>,
) -> Result<(), VerbError> {
    let listing: Listing = front.ask(knobs, "GET", LIST, b"").await?;
    let (stdout, summary) = lines(&listing, only);
    for line in &stdout {
        say(out, line)?;
    }
    say(err, &summary)
}

/// The drop the arguments ask for: what it says on `out`, or why it failed.
async fn drop_record(
    front: &Front,
    seq: u64,
    out: &mut dyn Write,
    knobs: &Knobs<'_>,
) -> Result<(), VerbError> {
    let body = format!("{{\"seq\": {seq}}}");
    let answer: Dropped = front.ask(knobs, "POST", DROP, body.as_bytes()).await?;
    let KeptEntry { seq, key, why, .. } = answer.dropped;
    let key = escaped(&key);
    let counted = if why == "fenced" {
        "it was counted lost when it was fenced"
    } else {
        "it is counted lost"
    };
    let line = format!("dropped record {seq} of {key} (kept as {why}); {counted}");
    say(out, &line)
}

/// Calls the node of the file `config` names (the package's by default) as `work` says, and gives
/// the exit status of the verb `name`: 2 for a node file it cannot use.
fn with_front(
    name: &str,
    config: Option<PathBuf>,
    err: &mut dyn Write,
    work: impl FnOnce(&Front, &mut dyn Write) -> Result<(), VerbError>,
) -> ExitCode {
    let front = match Front::read(&config_path(config)) {
        Ok(front) => front,
        Err(why) => {
            let _ = writeln!(err, "tierstore {name}: {why}");
            return ExitCode::from(2);
        }
    };
    let done = work(&front, &mut *err);
    finished(name, done, err)
}

/// The exit status of `tierstore outbox <args>`, run with `knobs`.
pub(super) fn run_with(
    args: &[OsString],
    out: &mut dyn Write,
    err: &mut dyn Write,
    knobs: &Knobs<'_>,
) -> ExitCode {
    let args = match parsed::<Args>(VERB, args, out, err) {
        Ok(args) => args,
        Err(status) => return status,
    };
    match args.command {
        Command::List(list_args) => {
            let (only, config) = (Only::of(&list_args), list_args.config);
            with_front("outbox list", config, err, |front, err| {
                block_on(list(front, only, out, err, knobs))
            })
        }
        Command::Drop(DropArgs { config, seq }) => {
            with_front("outbox drop", config, err, |front, _| {
                block_on(drop_record(front, seq, out, knobs))
            })
        }
        Command::Claim(args) => with_front("outbox claim", args.config.clone(), err, |front, _| {
            block_on(claims::claim(front, &args, out, knobs))
        }),
        Command::Renew(args) => with_front("outbox renew", args.config.clone(), err, |front, _| {
            block_on(claims::renew(front, &args, out, knobs))
        }),
        Command::Release(args) => {
            with_front("outbox release", args.config.clone(), err, |front, _| {
                block_on(claims::release(front, &args, out, knobs))
            })
        }
        Command::Lost(args) => with_front("outbox lost", args.config.clone(), err, |front, _| {
            block_on(claims::lost(front, &args, out, knobs))
        }),
    }
}

/// The exit status of `tierstore outbox <args>`: the machine's clock, and calls cut at a minute.
pub(super) fn run(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    let knobs = Knobs {
        clock: &SystemClock,
        timeout: CALL_TIMEOUT,
    };
    run_with(args, out, err, &knobs)
}

#[path = "outbox_claims.rs"]
mod claims;

#[cfg(test)]
#[path = "outbox_tests.rs"]
mod tests;
