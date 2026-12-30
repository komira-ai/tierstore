//! The verbs of `tierstore` that are not a start: each is answered before the server's flags are
//! parsed, as a short-lived process of an operator or of the host updater.
//!
//! ```text
//! tierstore update-hook <prepare|cutover|verify|rollback|cleanup> [<artifact>] --params <file>
//! tierstore config-hook <prepare|cutover|verify|rollback|cleanup|uninstall> [<artifact>] --params <file>
//! tierstore format-epoch (--check|--drain|--cancel|--activate|--activate-marks|--restore-entries) --hot <tier> [flags]
//! tierstore entries (ls|show --key <key>) --hot <tier> [flags]
//! tierstore attachments --config <node file>
//! tierstore fs [...]
//! tierstore gc legacy --config <file> [--apply]
//! tierstore stub-backfill --hot <tier> [--marks-bucket <name>] --cold <tier> [--apply]
//! tierstore tree put [--config <node file>] [--key-file <key file>] [--ttl <duration>] <dir>
//! tierstore tree delete [--config <node file>] [--key-file <key file>] <id>
//! tierstore tree gc [--config <node file>] [--key-file <key file>] [--apply]
//! tierstore mount [--config <node file>] <id> <path>
//! tierstore unmount [--config <node file>] <path>
//! tierstore outbox list [--conflicts | --fenced] [--config <node file>]
//! tierstore outbox drop <seq> [--config <node file>]
//! tierstore command-helper
//! tierstore cache-volume --config <file>
//! ```
//!
//! `command-helper` is the node's own, not an operator's: the process that runs the commands of
//! the mount of the `fs` interface for a node on macOS (`treefs/nfs/helper.rs`), reading requests
//! on its standard input until it ends. `cache-volume` ([`cache_volume`], Linux) is the node's too:
//! the root unit of the Debian and RPM packages that makes or takes the file system of the cache
//! directory (`[local_cache.volume]`) before an instance starts.
//!
//! `attachments` ([`attachments`]) lists the attachments of the virtual build file system, asking
//! the control socket of the `fs` interface of the node's file; it serves nothing. `fs` ([`fs`]) is
//! the verb of the two-process layout, gone: it exits 2 and names the interface. `gc legacy` ([`gc_legacy`]) removes the `digest-v1` layout of a cache node's cache directory and never `packs-v2/`; it is held too. `stub-backfill` ([`stub_backfill`]) gives every key held only in the cold tier its stub in the hot tier; it is held too, and is the one verb that also opens the cold tier (`--cold` and its companions, as the hot tier's). `tree put` ([`tree`]) puts a folder into the node's store as a tree, through the node's own S3 front, and prints its id; `tree delete` makes a tree expired, and `tree gc` deletes the objects that only expired trees name, held like `gc legacy`. `mount` ([`mount`]) shows a tree of the node's store at a path by its id, through the node's mount service and a bind mount, and stays in the foreground; `unmount` removes that mount and releases the tree. `outbox` ([`outbox`]) is the operator's view of the outbox of a node that writes behind: `list` and `drop` call the running node, over its own S3 front, for the records it keeps for the operator and the drop of one. `update-hook` is [`update_hook`], and `config-hook`, the hook of a package of the node's configuration files, is [`update_hook::config_hook`]. `format-epoch` ([`format_epoch`]) and `entries`
//! ([`entries`]) are the operator's: they read and write only tierstore's own objects in the hot
//! tier (`_tiering/format`, `_tiering/proxies/`, `_entries/`) and never ask a store how it behaves.
//! Both take the hot tier by the flags of the server that name it (`--hot`, `--hot-endpoint`,
//! `--hot-region`, `--hot-credentials-file`, `--s3-request-timeout`). The verbs that write are held:
//! without `--apply` they check and print what they would write, and write nothing.

mod attachments;
#[cfg(target_os = "linux")]
mod cache_volume;
mod entries;
mod format_epoch;
mod fs;
mod gc_legacy;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod mount;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod mount_service;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod mount_system;
mod outbox;
mod registrations;
mod stub_backfill;
mod tree;
mod tree_delete;
mod tree_gc;
mod tree_lock;
mod tree_put;

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, CommandFactory, Parser};

use super::cli::{S3Flags, open_tier, parse_duration};
use super::config_tier::{SourceName, SourceSetting};
use super::config_tuning::S3Client;
use super::treefs::command_helper;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::update_hook;
use crate::{Backend, SystemClock, TokioSleeper};

/// The naming of a tree's roots, which the mount provider writes too (`provider/roots.rs`).
pub(super) use tree_put::{Expiry, root_expiry};

/// The name of the verb that pauses and resumes writes for a change of the stored format.
pub(super) const FORMAT_EPOCH: &str = "format-epoch";
/// The name of the verb that lists and shows the journal entries of keys.
pub(super) const ENTRIES: &str = "entries";
/// The name of the verb that lists what is attached to the virtual build file system.
pub(super) const ATTACHMENTS: &str = "attachments";
/// The name of the verb that was the virtual build file system's process, and now says it is gone.
pub(super) const FS: &str = "fs";
/// The verb of the cache volume's unit (Linux alone; the pages' check of the commands names it on
/// every platform).
#[cfg(any(test, target_os = "linux"))]
pub(super) const CACHE_VOLUME: &str = "cache-volume";

/// Why a verb did not do what it was asked.
#[derive(Debug, thiserror::Error)]
pub(super) enum VerbError {
    /// A check the verb makes of what it found refused the request; nothing was written.
    #[error("{0}")]
    Refused(String),
    /// The hot tier failed a call.
    #[error("the hot tier: {0}")]
    Store(#[from] crate::Error),
    /// The output could not be written.
    #[error("writing the output: {0}")]
    Output(#[from] std::io::Error),
    /// The runtime of the process could not be made.
    #[error("starting the runtime: {0}")]
    Runtime(std::io::Error),
}

/// The flags that name the hot tier, the same as the server's.
#[derive(Args, Debug)]
pub(super) struct Hot {
    /// The hot tier: `memory`, `dir:<path>` or `s3:<bucket>`.
    #[arg(long)]
    hot: String,
    /// The endpoint of the hot tier when it is `s3:<bucket>`.
    #[arg(long)]
    hot_endpoint: Option<String>,
    /// The signing region of the hot tier when it is `s3:<bucket>`.
    #[arg(long)]
    hot_region: Option<String>,
    /// The file that holds the access key of the hot tier when it is `s3:<bucket>`.
    #[arg(long)]
    hot_credentials_file: Option<PathBuf>,
    /// Where the credentials of an `s3:<bucket>` hot tier come from: `file` (the default, the key
    /// of `--hot-credentials-file`), or a source of AWS credentials: `auto`, `environment`,
    /// `profile`, `web-identity`, `container` or `instance-metadata`.
    #[arg(long, value_enum)]
    hot_credential_source: Option<SourceName>,
    /// The profile of the shared AWS files, in place of the one `AWS_PROFILE` names, for
    /// `--hot-credential-source profile` or `auto`.
    #[arg(long)]
    hot_credential_profile: Option<String>,
    /// The limit on a request to an `s3:<bucket>` tier: a number and `ms`, `s`, `m` or `h`.
    #[arg(long, default_value = "60s", value_parser = parse_duration)]
    s3_request_timeout: Duration,
}

impl Hot {
    /// The credential source the flags name, if it is not the file: what [`Hot::open`] and
    /// [`Hot::open_marks`] are given.
    ///
    /// # Errors
    /// [`VerbError::Refused`] for a profile given with a source that reads none.
    fn source(&self) -> Result<Option<SourceSetting>, VerbError> {
        let name = self.hot_credential_source.unwrap_or(SourceName::File);
        SourceSetting::of(name, self.hot_credential_profile.as_deref())
            .map_err(|why| VerbError::Refused(format!("--hot-credential-profile: {why}")))
    }

    /// The hot tier the flags name, with the credentials of `source` for an `s3:<bucket>` tier
    /// (or of the key file, for none).
    fn open(&self, source: Option<&SourceSetting>) -> Result<Arc<dyn Backend>, VerbError> {
        let s3 = S3Flags {
            endpoint: self.hot_endpoint.as_deref(),
            more_endpoints: &[],
            region: self.hot_region.as_deref(),
            credentials: self.hot_credentials_file.as_deref(),
            source,
            conditional_delete: None,
        };
        // The verbs take no configuration file, so the S3 client has its defaults.
        open_tier(
            "--hot",
            &self.hot,
            &s3,
            self.s3_request_timeout,
            &S3Client::default(),
        )
        .map_err(VerbError::Refused)
    }
}

/// The marks bucket of the hot store: the name the format record gives it, and the tier.
type MarksTier = (String, Arc<dyn Backend>);

impl Hot {
    /// The marks bucket of the hot store, with the name the format record gives it: for an
    /// `s3:<bucket>` hot tier the bucket `named` or `<bucket>-marks`, with the endpoint, region and
    /// credentials of the hot tier (those of `source`, as for [`Hot::open`]); for `memory` a map of its own. A `dir:<path>` tier has none
    /// (`None`) in this release.
    ///
    /// # Errors
    /// [`VerbError::Refused`] for a name that is empty or is the hot bucket, for a name given to a
    /// hot tier that is not an `s3` one, and as [`Hot::open`].
    fn open_marks(
        &self,
        source: Option<&SourceSetting>,
        named: Option<&str>,
    ) -> Result<Option<MarksTier>, VerbError> {
        let (name, spec) = match (self.hot.strip_prefix("s3:"), named) {
            (Some(bucket), named) => {
                let marks = named.map_or_else(|| format!("{bucket}-marks"), str::to_owned);
                if marks.is_empty() || marks == bucket {
                    return Err(VerbError::Refused(format!(
                        "--marks-bucket {marks:?}: the markers need a bucket of their own, not \
                         empty and not the hot bucket"
                    )));
                }
                let spec = format!("s3:{marks}");
                (marks, spec)
            }
            (None, Some(named)) => {
                return Err(VerbError::Refused(format!(
                    "--marks-bucket {named:?} is only for an `s3:<bucket>` hot tier"
                )));
            }
            (None, None) if self.hot.starts_with("dir:") => return Ok(None),
            (None, None) => ("memory".to_owned(), "memory".to_owned()),
        };
        let s3 = S3Flags {
            endpoint: self.hot_endpoint.as_deref(),
            more_endpoints: &[],
            region: self.hot_region.as_deref(),
            credentials: self.hot_credentials_file.as_deref(),
            source,
            conditional_delete: None,
        };
        let tier = open_tier(
            "--hot",
            &spec,
            &s3,
            self.s3_request_timeout,
            &S3Client::default(),
        )
        .map_err(VerbError::Refused)?;
        Ok(Some((name, tier)))
    }
}

/// The arguments of the verb `verb`: the program name and the verb are skipped, and the usage
/// names both. A usage error, or a
/// request for help, is printed (to `err` for the first and `out` for the second) and its exit
/// status is the `Err`.
fn parsed<A: Parser>(
    verb: &str,
    args: &[OsString],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<A, ExitCode> {
    let program = OsString::from(format!("tierstore {verb}"));
    let flags = std::iter::once(program).chain(args.iter().skip(2).cloned());
    A::try_parse_from(flags).map_err(|usage| {
        let text = usage.to_string();
        if usage.use_stderr() {
            let _ = err.write_all(text.as_bytes());
            ExitCode::from(2)
        } else {
            let _ = out.write_all(text.as_bytes());
            ExitCode::SUCCESS
        }
    })
}

/// The verbs that clap parses, in the order of the usage above, each with the program name it is
/// parsed under (`tierstore <verb>`, as [`parsed`] gives it) as its bin name: what
/// [`super::cli::commands`] lists after the flags of a start.
pub(super) fn commands() -> Vec<clap::Command> {
    [
        (FORMAT_EPOCH, format_epoch::Cli::command()),
        (ENTRIES, entries::Cli::command()),
        (ATTACHMENTS, attachments::Args::command()),
        (gc_legacy::VERB, gc_legacy::Args::command()),
        (stub_backfill::VERB, stub_backfill::Args::command()),
        (tree::VERB, tree::Args::command()),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (mount::MOUNT, mount::MountArgs::command()),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (mount::UNMOUNT, mount::UnmountArgs::command()),
        (outbox::VERB, outbox::Args::command()),
    ]
    .into_iter()
    .map(|(verb, command)| command.bin_name(format!("tierstore {verb}")))
    .collect()
}

/// Runs `work` to its end on a runtime of its own.
fn block_on(work: impl Future<Output = Result<(), VerbError>>) -> Result<(), VerbError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(VerbError::Runtime)?;
    runtime.block_on(work)
}

/// The exit status of a verb whose result is `result`: 0, or 1 with the reason on `err`.
fn finished(verb: &str, result: Result<(), VerbError>, err: &mut dyn Write) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            let _ = writeln!(err, "tierstore {verb}: {why}");
            ExitCode::from(1)
        }
    }
}

/// The exit status of the verb that `args` (the program name first) name, or `None` if the first
/// argument is not a verb: the caller then parses the flags of a start.
pub(super) fn answer(args: &[OsString]) -> Option<ExitCode> {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    match args.get(1).and_then(|verb| verb.to_str()) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Some(update_hook::VERB) => Some(update_hook::main(args)),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Some(update_hook::config_hook::VERB) => Some(update_hook::config_hook::main(args)),
        Some(FORMAT_EPOCH) => Some(format_epoch::run(
            args,
            &mut out,
            &mut err,
            &SystemClock,
            &TokioSleeper,
        )),
        Some(ENTRIES) => Some(entries::run(args, &mut out, &mut err, &SystemClock)),
        Some(ATTACHMENTS) => Some(attachments::run(args, &mut out, &mut err)),
        Some(FS) => Some(fs::run(args, &mut out, &mut err)),
        Some(command_helper::VERB) => Some(command_helper::main()),
        #[cfg(target_os = "linux")]
        Some(cache_volume::VERB) => Some(cache_volume::run(args, &mut out, &mut err)),
        Some(gc_legacy::VERB) => Some(gc_legacy::run(args, &mut out, &mut err)),
        Some(stub_backfill::VERB) => Some(stub_backfill::run(args, &mut out, &mut err)),
        Some(tree::VERB) => Some(tree::run(args, &mut out, &mut err)),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Some(mount::MOUNT) => Some(mount::run_mount(args, &mut out, &mut err)),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Some(mount::UNMOUNT) => Some(mount::run_unmount(args, &mut out, &mut err)),
        Some(outbox::VERB) => Some(outbox::run(args, &mut out, &mut err)),
        _ => None,
    }
}

#[cfg(test)]
mod credentials_tests;
#[cfg(test)]
mod outbox_testing;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod reference_tests;
#[cfg(test)]
mod testing;
#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
#[cfg(test)]
mod tree_testing;
