//! `release mac-check-args --check <mac|examples> --dist <dir> --repository <owner/repo> --tag
//! <vX.Y.Z> --commit <sha> --macos-properties <p> --loopback-properties <p> --mount-properties <p>
//! --output <file>`: the arguments of a black-box test of a release on the farm, for
//! `mac-check.yml`.
//!
//! `--check` is the test ([`Check`]):
//!
//! - `mac`: the Buck2 target [`TARGET`], the release's macOS build on a farm Mac, with the
//!   release's tarball of `tierstore` and the tarball of the Mac check
//!   ([`super::mac_check_asset`]), and the Macs' worker, loopback and mount properties;
//! - `examples`: the targets [`EXAMPLES_TARGETS`], the examples of `examples/` on a clean install
//!   of the release on Linux and on a farm Mac, with the release's Debian package for x86_64
//!   ([`super::deb::file_name`]), the same two tarballs (the Mac check's holds
//!   `tierstore-examples-check`), and the Macs' worker and loopback properties (no mount).
//!
//! Each file is given by a `-c` key, the URL it has on the published release, its SHA-256 and
//! its size, as are the properties. A target is incompatible without them, so an empty value would
//! make Buck2 skip the test, not fail it; this verb refuses one instead. `--mount-properties` is
//! read by `mac` alone, so an unset one does not hold the examples.
//!
//! It reads the files in `--dist` (the `release-assets` artifact of the run) and refuses a file
//! that is missing, that `SHA256SUMS` there does not list, or whose bytes differ from the digest
//! it lists. It writes one line, `args=<the arguments>`, to `--output` (on Actions,
//! `GITHUB_OUTPUT`) and prints it. The `buck2-farm` action splits `args` on spaces, so a value
//! that holds whitespace, `$` or a quote, or a property that is not `key=value`, is refused
//! (exit status 2, naming the flag), as is a tag that is not `vX.Y.Z`, a commit that is not 40
//! lowercase hex digits and a repository that is not `<owner>/<repo>`.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use clap::Args as ClapArgs;

use super::publish::is_release_tag;
use super::{BINARY, append_output, deb, mac_check_asset};
use crate::Error;
use crate::build_commit::full_commit;
use crate::fetch::Sha256;
use crate::package::{Platform, asset_stem};
use crate::sums::{self, SUMS};

/// The Buck2 target of the black-box test of the macOS build.
pub const TARGET: &str = "//crates/tierstore-blackbox:released_macos_arm64";

/// The Buck2 targets of the examples on a clean install, on Linux and on a farm Mac.
pub const EXAMPLES_TARGETS: [&str; 2] = [
    "//crates/tierstore-blackbox:examples_linux_x86_64",
    "//crates/tierstore-blackbox:examples_macos_arm64",
];

/// The black-box test of a release whose arguments the verb makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Check {
    /// The release's macOS build on a farm Mac ([`TARGET`]).
    Mac,
    /// The examples on a clean install, on Linux and on a farm Mac ([`EXAMPLES_TARGETS`]).
    Examples,
}

/// The flags of the verb.
#[derive(Debug, ClapArgs)]
pub struct Args {
    /// The test whose arguments are made.
    #[arg(long, value_enum)]
    pub check: Check,
    /// The directory of the release's files and their `SHA256SUMS`.
    #[arg(long)]
    pub dist: PathBuf,
    /// `<owner>/<repo>`: the repository the release is published in (on Actions,
    /// `GITHUB_REPOSITORY`).
    #[arg(long)]
    pub repository: String,
    /// `v<major>.<minor>.<patch>`: the release the files are published under.
    #[arg(long)]
    pub tag: String,
    /// The commit the files were built from, a full SHA.
    #[arg(long)]
    pub commit: String,
    /// The worker properties of the farm's Macs: `key=value` pairs, comma separated.
    #[arg(long)]
    pub macos_properties: String,
    /// The platform properties that ask the farm to let a Mac job bind and connect Unix sockets
    /// below its own directory: `key=value` pairs, comma separated.
    #[arg(long)]
    pub loopback_properties: String,
    /// The platform properties that ask the farm to let a Mac job mount a file system below its
    /// own directory: `key=value` pairs, comma separated.
    #[arg(long)]
    pub mount_properties: String,
    /// Append `args=<the arguments>` to this file (`GITHUB_OUTPUT`).
    #[arg(long)]
    pub output: PathBuf,
}

/// `value` of the flag `flag` as one word of `args`: refused when it is empty, or has a
/// character the action's splitting of `args` or the shell would change.
fn word(flag: &str, value: &str) -> Result<(), Error> {
    if value.is_empty() {
        return Err(Error::Usage(format!("{flag} is empty")));
    }
    if value
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '$' | '"' | '\'' | '`' | '\\'))
    {
        return Err(Error::Usage(format!(
            "{flag} {value:?} holds whitespace, `$`, a quote or a backslash"
        )));
    }
    Ok(())
}

/// `value` of the flag `flag` as worker properties: a word of `key=value` pairs, each side not
/// empty, separated by commas.
fn properties(flag: &str, value: &str) -> Result<(), Error> {
    word(flag, value)?;
    for pair in value.split(',') {
        let whole = pair
            .split_once('=')
            .is_some_and(|(key, held)| !key.is_empty() && !held.is_empty());
        if !whole {
            return Err(Error::Usage(format!(
                "{flag} {value:?}: {pair:?} is not key=value"
            )));
        }
    }
    Ok(())
}

/// `repository` as `<owner>/<repo>`: two names of letters, digits, `-`, `_` and `.`.
fn repository(repository: &str) -> Result<(), Error> {
    let name = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let whole = repository
        .split_once('/')
        .is_some_and(|(owner, repo)| name(owner) && name(repo));
    if !whole {
        return Err(Error::Usage(format!(
            "--repository {repository:?} is not <owner>/<repo>"
        )));
    }
    Ok(())
}

/// The three `-c` words of the file `name` of `dist`, `<key>_url`, `<key>_sha256` and
/// `<key>_size`, after checking it against `lines`, the sums.
fn file_words(
    dist: &Path,
    lines: &[sums::Line],
    base: &str,
    key: &str,
    name: &str,
) -> Result<[String; 6], Error> {
    let path = dist.join(name);
    let bytes = std::fs::read(&path).map_err(Error::spawn(format!("read {}", path.display())))?;
    let Some(listed) = lines.iter().find(|l| l.name == name) else {
        return Err(Error::Failed(format!("{SUMS} does not list {name}")));
    };
    let digest = Sha256::of(&bytes);
    if digest != listed.sha256 {
        return Err(Error::Failed(format!(
            "{name}: its SHA-256 is {digest}, not the {} that {SUMS} lists",
            listed.sha256
        )));
    }
    Ok([
        "-c".to_owned(),
        format!("blackbox.{key}_url={base}/{name}"),
        "-c".to_owned(),
        format!("blackbox.{key}_sha256={digest}"),
        "-c".to_owned(),
        format!("blackbox.{key}_size={}", bytes.len()),
    ])
}

/// The verb: the lines to print.
///
/// # Errors
/// [`Error::Usage`] for a flag that is wrong, [`Error::Failed`] and [`Error::Spawn`] for a file
/// that is missing, not listed in the sums or not what they list.
pub fn mac_check_args(args: &Args) -> Result<Vec<String>, Error> {
    if !is_release_tag(&args.tag) {
        return Err(Error::Usage(format!(
            "--tag {:?} is not v<major>.<minor>.<patch>",
            args.tag
        )));
    }
    full_commit("--commit", &args.commit)?;
    repository(&args.repository)?;
    let macos = (
        "macos_aarch64_properties",
        "--macos-properties",
        &args.macos_properties,
    );
    let loopback = (
        "macos_loopback_properties",
        "--loopback-properties",
        &args.loopback_properties,
    );
    let mount = (
        "macos_mount_properties",
        "--mount-properties",
        &args.mount_properties,
    );
    let targets: &[&str] = match args.check {
        Check::Mac => &[TARGET],
        Check::Examples => &EXAMPLES_TARGETS,
    };
    let properties_of = match args.check {
        Check::Mac => vec![macos, loopback, mount],
        Check::Examples => vec![macos, loopback],
    };
    for (_, flag, value) in &properties_of {
        properties(flag, value)?;
    }
    let lines = sums::read_sums(&args.dist.join(SUMS))?;
    let base = format!(
        "https://github.com/{}/releases/download/{}",
        args.repository, args.tag
    );
    let tierstore = format!(
        "{}.tar.gz",
        asset_stem(BINARY, &args.commit, Platform::MacosArm64)
    );
    let mut files = Vec::new();
    if args.check == Check::Examples {
        let version = args.tag.strip_prefix('v').unwrap_or(&args.tag);
        files.push(("tierstore_deb", deb::file_name(version, "amd64")));
    }
    files.push(("tierstore_macos", tierstore));
    files.push(("tierstore_mac_check_macos", mac_check_asset(&args.commit)));
    let mut words = vec!["test".to_owned()];
    words.extend(targets.iter().map(|t| (*t).to_owned()));
    for (key, name) in &files {
        words.extend(file_words(&args.dist, &lines, &base, key, name)?);
    }
    for (key, _, value) in &properties_of {
        words.extend(["-c".to_owned(), format!("buildrules_re.{key}={value}")]);
    }
    let line = format!("args={}", words.join(" "));
    append_output(&args.output, std::slice::from_ref(&line))?;
    Ok(vec![line])
}
