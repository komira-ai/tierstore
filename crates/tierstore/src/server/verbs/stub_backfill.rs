//! The verb `tierstore stub-backfill`: gives every key the cold tier holds and the hot tier does
//! not its stub in the hot tier (`docs/design/hot-tier-at-store-speed.md`, section 5), so that a
//! create-only put of such a key is refused by the hot store's own write, as it is for a key the
//! leader evicted (which leaves a stub). A key evicted before the stubs, or one that lives in the
//! cold tier alone for another reason, has none until this verb gives it one.
//!
//! ```text
//! tierstore stub-backfill --hot <tier> [--marks-bucket <name>] --cold <tier> [--apply]
//! ```
//!
//! The hot tier, and its marks bucket, are named by the flags of the other verbs of the markers
//! (`format-epoch`); the cold tier by the same flags with `cold` in place of `hot`. The verb reads
//! the format object first and refuses, writing nothing, unless it says `active-marks` and names
//! that marks bucket: the stubs are a hot object of the protocol on markers alone.
//!
//! It lists the cold tier a page at a time, and for each key outside the reserved prefixes:
//!
//! 1. A hot HEAD: an object or a stub there already, nothing to do.
//! 2. Create-only `LOCK(EVICT)` on the key's marker, as an eviction takes: any marker at all
//!    (a put, a delete, a copy under way) and the key is left; the leader settles it.
//! 3. Under the lock, a cold HEAD: the key is gone from cold (a delete finished since the page),
//!    nothing to stub.
//! 4. Under the lock, the stub, create-only ([`Backend::put_stub`]): it names the cold object's
//!    tag. A hot object that landed since step 1 refuses it, and is left.
//! 5. The lock is released (`CLEARING`, then removed). A stub write whose outcome is not known
//!    keeps the lock, which the leader's reap ends, so that no delete runs before a late stub.
//!
//! Without `--apply` the verb lists the cold tier and asks the hot tier for each key (step 1
//! alone), says how many keys it would stub, and writes nothing. The exit status is 0 when every
//! key was done, 1 when the format refused the verb or a key failed (each named on standard
//! output, the run can be made again: a key already stubbed is step 1's), 2 for a usage error.
//!
//! Run it over a hot tier whose nodes set `hot_store.conditional_delete = true` and keep write
//! tokens: the nodes of any other hot tier write no stubs and do not read them on a get.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Args as ClapArgs, Parser};

use super::super::cli::{S3Flags, open_tier};
use super::super::config_tier::{SourceName, SourceSetting};
use super::super::config_tuning::S3Client;
use super::{Hot, VerbError, block_on, finished, parsed};
use crate::entry::{ambiguous, found};
use crate::format::marks_run_in;
use crate::journal::is_reserved;
use crate::marks_leader::release;
use crate::{
    Backend, Creation, Error, ListCursor, MarkBirth, MarkerWhy, Markers, MarkersConfig,
    MonotonicClock, Stub, TokioSleeper,
};

/// The name of the verb.
pub(super) const VERB: &str = "stub-backfill";

/// The keys asked of the cold tier in one page of its listing.
const PAGE: usize = 1000;

/// The arguments of the verb.
#[derive(Debug, Parser)]
#[command(
    about = "Give every key held only in the cold tier its stub in the hot tier, so that a \
             create-only put of it is refused by the hot store's own write"
)]
pub(super) struct Args {
    #[command(flatten)]
    hot: Hot,
    /// The marks bucket of the hot store, `hot_store.marks_bucket`, for an `s3:<bucket>` hot tier:
    /// `<hot bucket>-marks` unless named.
    #[arg(long, value_name = "NAME")]
    marks_bucket: Option<String>,
    #[command(flatten)]
    cold: Cold,
    /// Write the stubs; without it the verb says how many keys it would stub and writes nothing.
    #[arg(long)]
    apply: bool,
}

/// The flags that name the cold tier, as the hot tier's name it.
#[derive(ClapArgs, Debug)]
struct Cold {
    /// The cold tier: `memory`, `dir:<path>` or `s3:<bucket>`.
    #[arg(long)]
    cold: String,
    /// The endpoint of the cold tier when it is `s3:<bucket>`.
    #[arg(long)]
    cold_endpoint: Option<String>,
    /// The signing region of the cold tier when it is `s3:<bucket>`.
    #[arg(long)]
    cold_region: Option<String>,
    /// The file that holds the access key of the cold tier when it is `s3:<bucket>`.
    #[arg(long)]
    cold_credentials_file: Option<PathBuf>,
    /// Where the credentials of an `s3:<bucket>` cold tier come from: `file` (the default, the
    /// key of `--cold-credentials-file`), or a source of AWS credentials: `auto`, `environment`,
    /// `profile`, `web-identity`, `container` or `instance-metadata`.
    #[arg(long, value_enum)]
    cold_credential_source: Option<SourceName>,
    /// The profile of the shared AWS files, in place of the one `AWS_PROFILE` names, for
    /// `--cold-credential-source profile` or `auto`.
    #[arg(long)]
    cold_credential_profile: Option<String>,
}

impl Cold {
    /// The cold tier the flags name, with the request limit of the hot tier's flags.
    fn open(&self, hot: &Hot) -> Result<Arc<dyn Backend>, VerbError> {
        let name = self.cold_credential_source.unwrap_or(SourceName::File);
        let source = SourceSetting::of(name, self.cold_credential_profile.as_deref())
            .map_err(|why| VerbError::Refused(format!("--cold-credential-profile: {why}")))?;
        let s3 = S3Flags {
            endpoint: self.cold_endpoint.as_deref(),
            more_endpoints: &[],
            region: self.cold_region.as_deref(),
            credentials: self.cold_credentials_file.as_deref(),
            source: source.as_ref(),
            conditional_delete: None,
        };
        // The verbs take no configuration file, so the S3 client has its defaults.
        open_tier(
            "--cold",
            &self.cold,
            &s3,
            hot.s3_request_timeout,
            &S3Client::default(),
        )
        .map_err(VerbError::Refused)
    }
}

/// What became of one key the cold tier lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Backfilled {
    /// The stub was written.
    Stubbed,
    /// The hot tier has an object or a stub at the key.
    Present,
    /// The key has a marker, and is left to the leader.
    Marked,
    /// The cold tier no longer has the key.
    Vanished,
}

/// The counts of one run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tally {
    stubbed: u64,
    present: u64,
    marked: u64,
    vanished: u64,
    failed: u64,
}

/// The verb: `args` are the program name, `stub-backfill` and the rest. Returns the exit status.
pub(super) fn run(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    let cli: Args = match parsed(VERB, args, out, err) {
        Ok(cli) => cli,
        Err(status) => return status,
    };
    let result = open(&cli).and_then(|(hot, (bucket, marks), cold)| {
        let markers = Markers::new(
            marks,
            VERB,
            MarkersConfig::default(),
            Arc::new(MonotonicClock::new()),
            Arc::new(TokioSleeper),
        )
        .map_err(|why| VerbError::Refused(why.to_string()))?;
        let work = backfill(
            hot.as_ref(),
            cold.as_ref(),
            &markers,
            &bucket,
            cli.apply,
            out,
        );
        block_on(work)
    });
    finished(VERB, result, err)
}

/// The hot tier, its marks bucket (with the name the format must give it) and the cold tier.
type Opened = (
    Arc<dyn Backend>,
    (String, Arc<dyn Backend>),
    Arc<dyn Backend>,
);

/// The tiers the flags of `cli` name.
fn open(cli: &Args) -> Result<Opened, VerbError> {
    let source = cli.hot.source()?;
    let hot = cli.hot.open(source.as_ref())?;
    let Some(marks) = cli
        .hot
        .open_marks(source.as_ref(), cli.marks_bucket.as_deref())?
    else {
        let why = "a `dir:<path>` hot tier has no marks bucket in this release, and no stubs";
        return Err(VerbError::Refused(why.to_owned()));
    };
    let cold = cli.cold.open(&cli.hot)?;
    Ok((hot, marks, cold))
}

/// The run over `hot` and `cold` with the `markers` of the marks bucket named `bucket`: with
/// `apply` the stubs are written, without it they are counted. What it did is printed on `out`.
async fn backfill(
    hot: &dyn Backend,
    cold: &dyn Backend,
    markers: &Markers,
    bucket: &str,
    apply: bool,
    out: &mut dyn Write,
) -> Result<(), VerbError> {
    if !marks_run_in(hot, bucket).await? {
        return Err(VerbError::Refused(format!(
            "the format object does not say `active-marks` with the marks bucket {bucket:?}: \
             stubs are written only where writes are made on markers; nothing was written"
        )));
    }
    let mut tally = Tally::default();
    let mut from: Option<ListCursor> = None;
    loop {
        let page = cold.list_from("", from.as_ref(), PAGE).await?;
        for object in page
            .objects
            .iter()
            .filter(|object| !is_reserved(&object.key))
        {
            let key = object.key.as_str();
            let done = if apply {
                stub_one(hot, cold, markers, key).await
            } else {
                found(hot.head(key).await).map(|hot| match hot {
                    Some(_) => Backfilled::Present,
                    None => Backfilled::Stubbed,
                })
            };
            match done {
                Ok(Backfilled::Stubbed) => tally.stubbed += 1,
                Ok(Backfilled::Present) => tally.present += 1,
                Ok(Backfilled::Marked) => tally.marked += 1,
                Ok(Backfilled::Vanished) => tally.vanished += 1,
                Err(error) => {
                    tally.failed += 1;
                    writeln!(out, "{key:?}: {error}")?;
                }
            }
        }
        match page.next {
            Some(next) => from = Some(next),
            None => break,
        }
    }
    report(&tally, apply, out)
}

/// The last lines of a run: the counts, and a failure if a key failed.
fn report(tally: &Tally, apply: bool, out: &mut dyn Write) -> Result<(), VerbError> {
    let Tally {
        stubbed,
        present,
        marked,
        vanished,
        failed,
    } = *tally;
    if apply {
        writeln!(
            out,
            "{stubbed} stubbed, {present} already in hot, {marked} left to their marker, \
             {vanished} gone from cold, {failed} failed"
        )?;
    } else {
        writeln!(
            out,
            "dry run: {stubbed} keys held only in cold would be stubbed, {present} are in hot, \
             {failed} failed; nothing was written; add --apply to write the stubs"
        )?;
    }
    if failed > 0 {
        return Err(VerbError::Refused(format!(
            "{failed} keys failed (named above); the run can be made again"
        )));
    }
    Ok(())
}

/// Steps 1 to 5 of the module for `key`.
async fn stub_one(
    hot: &dyn Backend,
    cold: &dyn Backend,
    markers: &Markers,
    key: &str,
) -> Result<Backfilled, Error> {
    if found(hot.head(key).await)?.is_some() {
        return Ok(Backfilled::Present);
    }
    let held = match markers
        .create(key, MarkBirth::Lock(MarkerWhy::Evict))
        .await?
    {
        Creation::Made(held) => held,
        Creation::Exists => return Ok(Backfilled::Marked),
    };
    let done = under_lock(hot, cold, key).await;
    if let Err(error) = &done
        && ambiguous(error)
    {
        // The stub may still land: the lock stays until the leader's reap.
        return done;
    }
    let released = release(markers, &held, false).await;
    let done = done?;
    released?;
    Ok(done)
}

/// Steps 3 and 4 of the module, under the lock of `key`.
async fn under_lock(hot: &dyn Backend, cold: &dyn Backend, key: &str) -> Result<Backfilled, Error> {
    let Some(object) = found(cold.head(key).await)? else {
        return Ok(Backfilled::Vanished);
    };
    match hot.put_stub(key, &Stub::of(&object.tag, None), None).await {
        Ok(_) => Ok(Backfilled::Stubbed),
        Err(Error::AlreadyExists(_)) => Ok(Backfilled::Present),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "stub_backfill_tests.rs"]
mod tests;
