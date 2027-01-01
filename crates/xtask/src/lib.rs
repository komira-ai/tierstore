//! `cargo xtask <verb>`: the CI and release steps of this repository, as Rust with tests, so a
//! workflow step is one command.
//!
//! - [`fetch`]: download a pinned tool, check its SHA-256, install it.
//! - [`farm`]: the farm lane's Buck2 build, which must run every action on the build farm.
//! - [`mac_farm`]: one Cargo command on a Mac of the build farm, as one remote action, and the
//!   files it makes brought back.
//! - [`package`]: one binary and its SBOM as release assets, with their `SHA256SUMS` lines.
//! - [`licenses`]: the third-party licence notice of a binary, which `package` puts in its tarball.
//! - [`sums`]: assemble `SHA256SUMS` and check the files and their attestations against it.
//! - [`build_commit`]: a built binary names the commit it was built from.
//! - [`release`]: find the successful build of a commit, check its files, publish them; the
//!   hostkeeper packages of a build, their release index and the checks a host makes of them; the
//!   tap-named tarballs, the Debian packages and the RPM packages of a build;
//!   and the version and digest a published release is set as on the hostkeeper coordinator.
//! - [`channels`]: a published release reaching tierstore.dev and the Homebrew tap; the settings
//!   gate of those jobs.
//! - [`advisories`]: keep the security advisories in one issue.
//!
//! The workflows that call them are in `.github/workflows`; `tests/workflows.rs` holds each
//! of them to the rules of this repository.

pub mod advisories;
pub mod build_commit;
pub mod bundles;
pub mod channels;
pub mod farm;
pub mod fetch;
pub mod licenses;
pub mod mac_farm;
pub mod package;
pub mod release;
pub mod sums;

#[cfg(test)]
mod install_claims_tests;
#[cfg(test)]
mod install_pages;
#[cfg(test)]
mod testdir;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::{Parser, Subcommand};

/// Why a verb failed.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("not a commit: {0:?} (expected 12 to 40 lowercase hex digits)")]
    NotACommit(String),
    #[error("--version is {version:?}; expected it to end +{}", &commit[..12])]
    WrongCommit { version: String, commit: String },
    #[error("control: {version:?} also passed for {}", &other[..12])]
    ControlPassed { version: String, other: String },
    #[error("{what}: {why}")]
    Spawn { what: String, why: String },
    #[error("{0}")]
    Failed(String),
    #[error("{}", .0.join("\n"))]
    Refused(Vec<String>),
    #[error(transparent)]
    Fetch(#[from] fetch::Error),
    #[error(transparent)]
    Farm(#[from] farm::Error),
    /// Flags that do not fit together (exit status 2, like a clap error).
    #[error("{0}")]
    Usage(String),
}

impl Error {
    /// The error for a program that could not be started, or a file not read: `what`
    /// and the system's reason.
    pub(crate) fn spawn(what: String) -> impl FnOnce(std::io::Error) -> Error {
        move |e| Error::Spawn {
            what,
            why: e.to_string(),
        }
    }
}

#[derive(Parser)]
#[command(
    name = "cargo xtask",
    about = "The CI and release steps of this repository"
)]
struct Cli {
    /// The repository root (default: the workspace this xtask was built from).
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    verb: Verb,
}

#[derive(Subcommand)]
enum Verb {
    /// A binary's `--version` names the commit it was built from.
    BuildCommit {
        /// The built binary (run on the machine that built it).
        binary: PathBuf,
        /// The commit, 12 to 40 lowercase hex digits.
        commit: String,
        /// Also require the binary to say this version, `<major>.<minor>.<patch>`.
        #[arg(long)]
        version: Option<String>,
    },
    /// Keep the advisories `cargo deny` reports in one GitHub issue.
    Advisories(advisories::Args),
    /// Download a pinned file, check its SHA-256 and install it (mode 0755); with `--cache`,
    /// from the actions cache's copy when it is the pinned file, else from each `--url` in turn.
    Fetch(fetch::Args),
    /// Check, before the farm lane's build, that buck2 has the farm's worker property set
    /// (docs/farm.md).
    FarmCheck {
        /// The buck2 binary.
        #[arg(long)]
        buck2: PathBuf,
    },
    /// Run one Cargo command of this workspace on a Mac of the build farm, as one remote action,
    /// and write the files it makes (`--output`) below the checkout.
    MacFarm(mac_farm::Args),
    /// The third-party licence notice of the crates a binary is built from, from the output of
    /// `cargo metadata`.
    Licenses {
        /// The output of `cargo metadata --format-version 1` for the binary's build.
        #[arg(long)]
        metadata: PathBuf,
        /// The workspace package the binary is built from.
        #[arg(long)]
        package: String,
        /// The notice file to write; it may not exist.
        #[arg(long)]
        out: PathBuf,
    },
    /// Package one binary (and the programs of `--also` beside it), and its SBOM when given, as
    /// release assets in `--out`.
    Package {
        /// The binary; its file name is the asset's name.
        #[arg(long)]
        binary: PathBuf,
        /// Another program to put in the tarball after the binary, under its file name.
        #[arg(long)]
        also: Vec<PathBuf>,
        /// Its CycloneDX SBOM; without it only the tarball is written.
        #[arg(long)]
        sbom: Option<PathBuf>,
        /// The third-party licence notice (`licenses`) to put in the tarball beside the binary.
        #[arg(long)]
        licenses: Option<PathBuf>,
        /// The one directory the tarball's entries are below (`<dir>/<binary>`).
        #[arg(long)]
        dir: Option<String>,
        /// The platform it was built for.
        #[arg(long, value_enum)]
        platform: package::Platform,
        /// The commit it was built from (on Actions, `GITHUB_SHA`).
        #[arg(long)]
        commit: String,
        /// The directory the assets and `SHA256SUMS.<platform>` are written to.
        #[arg(long)]
        out: PathBuf,
    },
    /// `SHA256SUMS`: assemble it from the platforms' parts.
    #[command(subcommand)]
    Sums(SumsVerb),
    /// Check a directory of assets against `SHA256SUMS`, or their attestations.
    #[command(subcommand)]
    VerifyAssets(VerifyAssets),
    /// A GitHub release of the exact files a push to main built and signed.
    #[command(subcommand)]
    Release(ReleaseVerb),
    /// A published release reaching the public channels.
    #[command(subcommand)]
    Channels(channels::Verb),
}

#[derive(Subcommand)]
enum SumsVerb {
    /// Merge the `SHA256SUMS.<platform>` files of `dir` into `dir/SHA256SUMS`.
    Assemble {
        dir: PathBuf,
        /// Refuse a result that is not byte for byte this file (the published sums).
        #[arg(long)]
        expect: Option<PathBuf>,
        /// Append the result to this file (the job summary).
        #[arg(long)]
        summary: Option<PathBuf>,
        /// Append `sha256=<hex>` of the sums to this file (`GITHUB_OUTPUT`).
        #[arg(long)]
        digest_output: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum VerifyAssets {
    /// `dir/SHA256SUMS` lists every file of `dir`, and each matches.
    Sums { dir: PathBuf },
    /// Every listed file has the attestations a deployment checks.
    Attestations {
        dir: PathBuf,
        /// The repository, `<owner>/<repo>`.
        #[arg(long)]
        repo: String,
        /// The workflow that signed them, `<owner>/<repo>/<path>[@<ref>]`.
        #[arg(long)]
        workflow_ref: String,
        /// The branch they were signed on, `refs/heads/<branch>`.
        #[arg(long, default_value = "refs/heads/main")]
        source_ref: String,
        /// The commit the files were built from, a full SHA.
        #[arg(long)]
        commit: String,
        /// A `trusted_root.jsonl` (`gh attestation trusted-root`) to verify the bundles with.
        #[arg(long)]
        trusted_root: Option<PathBuf>,
        /// The `gh` program.
        #[arg(long, default_value = "gh")]
        gh: PathBuf,
    },
    /// `dir/tierstore-<version>-<platform>.tar.zst` unpacks as a host unpacks it.
    HostkeeperPackage {
        dir: PathBuf,
        /// `<major>.<minor>.<patch>+<12 hex digits>`, the version of the package.
        #[arg(long)]
        version: String,
        /// The platform of the package.
        #[arg(long, value_enum)]
        platform: package::Platform,
        /// Where the package is unpacked, below `packages/`; created when missing.
        #[arg(long)]
        scratch: PathBuf,
    },
    /// `dir/index.json` lists the hostkeeper package of every platform, each as its file is, and
    /// each unpacks as a host unpacks it.
    HostkeeperIndex {
        dir: PathBuf,
        /// The commit the packages were built from, a full SHA.
        #[arg(long)]
        commit: String,
        /// Where the packages are unpacked, one directory per platform; created when missing.
        #[arg(long)]
        scratch: PathBuf,
    },
}

#[derive(Subcommand)]
enum ReleaseVerb {
    /// Keep one open issue per slow stage (`beta`, `release`) whose jobs failed; closes it when green.
    Red(release::red::Args),
    /// The successful build run of a commit on main; refuses a commit whose tests failed.
    Locate {
        #[arg(long)]
        repo: String,
        #[arg(long)]
        commit: String,
        /// Append `run-id=<id>` to this file (`GITHUB_OUTPUT`).
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long, default_value = "gh")]
        gh: PathBuf,
    },
    /// The version the next release has (`X.Y.Z`): what the build is given and the plan tags by.
    Version {
        #[arg(long)]
        repo: String,
        /// The `VERSION` file: a version above the highest release tag is the next version.
        #[arg(long)]
        version_file: Option<PathBuf>,
        /// Append `version=<X.Y.Z>` to this file (`GITHUB_OUTPUT`).
        #[arg(long)]
        output: Option<PathBuf>,
        /// Write `<X.Y.Z>` to this file, which the build uploads as the artifact
        /// `version-<X.Y.Z>`: the release plan reads the version the binary says from its name.
        #[arg(long)]
        record: Option<PathBuf>,
        #[arg(long, default_value = "gh")]
        gh: PathBuf,
    },
    /// Gives the `tierstore` crate (its manifest and `Cargo.lock`) the version of a release, which
    /// the build then embeds.
    SetVersion {
        /// `<major>.<minor>.<patch>`, as `release version` prints it.
        #[arg(long)]
        version: String,
    },
    /// The linux-x86_64 binary in `dir` says the tag and the commit it is released under.
    CheckBinary {
        dir: PathBuf,
        /// `v<major>.<minor>.<patch>`.
        #[arg(long)]
        tag: String,
        #[arg(long)]
        commit: String,
        /// Where the binary is unpacked.
        #[arg(long)]
        scratch: PathBuf,
    },
    /// Which commit of main is released and as which tag; appends the answer to `--output`.
    Plan {
        #[arg(long)]
        repo: String,
        /// The tip of main: the plan walks its first-parent history down to the highest tag.
        #[arg(long)]
        commit: String,
        /// The `VERSION` file: a version above the highest release tag is the next tag.
        #[arg(long)]
        version_file: Option<PathBuf>,
        /// The value of the repository variable `RELEASE_FREEZE`; `true` stops the release.
        #[arg(long, default_value = "")]
        freeze: String,
        /// Append `release=`, `tag=`, `commit=` and `note=` (or `reason=`) to this file
        /// (`GITHUB_OUTPUT`).
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long, default_value = "gh")]
        gh: PathBuf,
    },
    /// The same answer for a run started by hand, with its own tag and commit.
    Manual {
        #[arg(long)]
        repo: String,
        /// `v<major>.<minor>.<patch>`.
        #[arg(long)]
        tag: String,
        #[arg(long)]
        commit: String,
        /// The commit of `main` whose workflows the run follows (`github.sha`): a commit whose
        /// `.github/` differs from it is refused.
        #[arg(long)]
        workflow_commit: String,
        /// A paragraph for the release notes.
        #[arg(long, default_value = "")]
        note: String,
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long, default_value = "gh")]
        gh: PathBuf,
    },
    /// The hostkeeper package of a built binary, `<out>/tierstore-<version>-<platform>.tar.zst`.
    HostkeeperPackage {
        /// The built binary; it is not run, so it may be of any platform.
        #[arg(long)]
        binary: PathBuf,
        /// `<major>.<minor>.<patch>+<12 hex digits>`, what the binary's `--version` prints after
        /// its name; the binary must hold this text.
        #[arg(long)]
        version: String,
        /// The oldest hostkeeper that runs the package, `<major>.<minor>.<patch>`.
        #[arg(long)]
        min_hostkeeper: String,
        /// The platform the binary was built for.
        #[arg(long, value_enum)]
        platform: package::Platform,
        /// The directory the package is written to; created when missing.
        #[arg(long)]
        out: PathBuf,
    },
    /// The tarball of a platform's binary named as the Homebrew tap's formula downloads it,
    /// `dir/tierstore-<version>-<target>.tar.gz`, a copy of the commit-named tarball.
    TapTarball {
        /// The directory holding the commit-named tarball; the copy and its sums line go here.
        dir: PathBuf,
        /// The commit the tarball was built from, a full SHA.
        #[arg(long)]
        commit: String,
        /// `<major>.<minor>.<patch>`, the release's version.
        #[arg(long)]
        version: String,
        /// The platform of the tarball.
        #[arg(long, value_enum)]
        platform: package::Platform,
    },
    /// The Debian package of a Linux platform's binary, `<out>/tierstore_<version>_<arch>.deb`.
    Deb {
        /// The built binary; it is not run, so it may be of any platform.
        #[arg(long)]
        binary: PathBuf,
        /// `<major>.<minor>.<patch>`, the release's version.
        #[arg(long)]
        version: String,
        /// The platform the binary was built for (`linux-x86_64` or `linux-arm64`).
        #[arg(long, value_enum)]
        platform: package::Platform,
        /// The third-party licence notice (`licenses`) to install under `/usr/share/doc/tierstore`.
        #[arg(long)]
        licenses: PathBuf,
        /// The directory the package and its sums line are written to; created when missing.
        #[arg(long)]
        out: PathBuf,
    },
    /// The Debian package of a program that runs from a directory of its own (the binary and its
    /// `lib/`), `<out>/tierstore_<version>_<arch>.deb` (`release::deb::runnable`).
    DebRunnable {
        /// The program's directory: `tierstore` and `lib/`, copied whole.
        #[arg(long)]
        dir: PathBuf,
        /// `<major>.<minor>.<patch>`, the release's version.
        #[arg(long)]
        version: String,
        /// The platform the program was built for (`linux-x86_64` or `linux-arm64`).
        #[arg(long, value_enum)]
        platform: package::Platform,
        /// The third-party licence notice to install under `/usr/share/doc/tierstore`.
        #[arg(long)]
        licenses: PathBuf,
        /// The directory the package and its sums line are written to; created when missing.
        #[arg(long)]
        out: PathBuf,
    },
    /// The RPM package of a Linux platform's binary, `<out>/tierstore-<version>-1.<arch>.rpm`.
    Rpm {
        /// The built binary; it is not run, so it may be of any platform.
        #[arg(long)]
        binary: PathBuf,
        /// `<major>.<minor>.<patch>`, the release's version.
        #[arg(long)]
        version: String,
        /// The platform the binary was built for (`linux-x86_64` or `linux-arm64`).
        #[arg(long, value_enum)]
        platform: package::Platform,
        /// The third-party licence notice (`licenses`) to install under
        /// `/usr/share/licenses/tierstore`.
        #[arg(long)]
        licenses: PathBuf,
        /// The directory the package and its sums line are written to; created when missing.
        #[arg(long)]
        out: PathBuf,
    },
    /// Build, package and check the macOS release files of a commit into `dist/` and `pkg/`, as
    /// artifacts.yml's macOS job does, in one command (run on a farm Mac by `mac-farm`).
    MacosAssets(release::macos_assets::Args),
    /// The arguments of the black-box test of a release's macOS build on a farm Mac, from the
    /// release's files and the farm's properties, for `mac-check.yml`.
    MacCheckArgs(release::mac_check_args::Args),
    /// The installer pkg of the macOS binary, `<out>/tierstore-<version>-macos-arm64.pkg`
    /// (unsigned; run on macOS, where `pkgbuild` and `productbuild` are).
    MacosPkg {
        /// `<major>.<minor>.<patch>`, the release's version.
        #[arg(long)]
        version: String,
        /// The macOS tierstore binary; it is not run.
        #[arg(long)]
        binary: PathBuf,
        /// An empty scratch directory (it must not exist) to lay the payload out in.
        #[arg(long)]
        stage: PathBuf,
        /// The directory the pkg is written to; created when missing.
        #[arg(long)]
        out: PathBuf,
    },
    /// Refuse an expanded installer pkg (`pkgutil --expand`) that is not exactly what
    /// `macos-pkg` writes for the version and binary.
    CheckMacosPkg {
        /// The directory `pkgutil --expand` made of the pkg.
        expanded: PathBuf,
        /// `<major>.<minor>.<patch>`, the release's version.
        #[arg(long)]
        version: String,
        /// The macOS tierstore binary the pkg must hold, byte for byte.
        #[arg(long)]
        binary: PathBuf,
    },
    /// Refuse an installer pkg unless `pkgutil --check-signature` says it is trusted, timestamped
    /// and signed by exactly `--identity` under Apple's Developer ID chain.
    CheckPkgSignature {
        /// The signed pkg.
        pkg: PathBuf,
        /// The signer, `Developer ID Installer: <name> (<team>)`.
        #[arg(long)]
        identity: String,
    },
    /// Refuse a Linux binary that needs a glibc symbol version above `--max`.
    CheckGlibc {
        /// The built binary; it is read, not run, so it may be of any platform.
        binary: PathBuf,
        /// The highest glibc version allowed, `<major>.<minor>`.
        #[arg(long)]
        max: String,
    },
    /// What `rpm -qip` and `rpm -qlv` show of an RPM package, read by this tool's own reader,
    /// after the check of its digests.
    RpmInfo {
        /// The package file.
        file: PathBuf,
    },
    /// The release index of the hostkeeper packages in `dir`, `dir/index.json`, and its sums
    /// line in `dir/SHA256SUMS.index`.
    HostkeeperIndex {
        dir: PathBuf,
        /// The commit the packages were built from, a full SHA.
        #[arg(long)]
        commit: String,
        /// The event of the run (`GITHUB_EVENT_NAME`): for `pull_request` only the linux-x86_64
        /// package is built and no index is written.
        #[arg(long)]
        event: String,
        /// Append `package-version=<version>` to this file (`GITHUB_OUTPUT`).
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// The version and `targets` (the apt installer's entry per architecture, as `desired-apt`
    /// gives them) of a published release to set as tierstore's desired version on the hostkeeper
    /// coordinator, chosen by `--version` or as the newest after a run that published one.
    Desired {
        #[arg(long)]
        repo: String,
        /// `<major>.<minor>.<patch>`: the release `v<major>.<minor>.<patch>`. Empty, or not given,
        /// with `--after-run`.
        #[arg(long, default_value = "")]
        version: String,
        /// The id of a run of `release.yml`: the newest release, when its job `publish`
        /// succeeded; nothing (`set=false`) otherwise. Empty, or not given, with `--version`.
        #[arg(long, default_value = "")]
        after_run: String,
        /// Set nothing when a published release is newer than the one chosen.
        #[arg(long)]
        skip_superseded: bool,
        /// `<major>.<minor>.<patch>`: the first hostkeeper release whose daemon runs the hook
        /// command of an `apt` entry, the `minHostkeeper` of every entry.
        #[arg(long)]
        min_hostkeeper: String,
        /// Where `SHA256SUMS` of the release and the `Packages` files read are put; created when
        /// missing.
        #[arg(long)]
        dir: PathBuf,
        /// The apt repository.
        #[arg(long, default_value = "https://packages.komira.ai/apt")]
        apt_url: String,
        /// Add to `targets` the `macos-arm64` list: one `macos-pkg` entry of the release's signed `.pkg`,
        /// downloaded from the release and held to the digest of its `SHA256SUMS`.
        #[arg(long)]
        macos_pkg: bool,
        /// Append `set=`, and with `set=true` `package-version=` and `targets=`, to this file
        /// (`GITHUB_OUTPUT`).
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long, default_value = "gh")]
        gh: PathBuf,
        #[arg(long, default_value = "curl")]
        curl: PathBuf,
    },
    /// The version and `targets` (the apt installer's entry per architecture) of a release in the
    /// suite `testing` to set as tierstore's desired version on the hostkeeper coordinator;
    /// refuses a release testing does not list with the digests of its `SHA256SUMS`.
    DesiredApt {
        #[arg(long)]
        repo: String,
        /// `<major>.<minor>.<patch>`: the release `v<major>.<minor>.<patch>`.
        #[arg(long)]
        version: String,
        /// `<major>.<minor>.<patch>`: the first hostkeeper release whose daemon announces `apt`,
        /// the `minHostkeeper` of every entry.
        #[arg(long)]
        min_hostkeeper: String,
        /// Where `SHA256SUMS` of the release and the `Packages` files read are put; created when
        /// missing.
        #[arg(long)]
        dir: PathBuf,
        /// The apt repository.
        #[arg(long, default_value = "https://packages.komira.ai/apt")]
        apt_url: String,
        /// Append `package-version=` and `targets=` to this file (`GITHUB_OUTPUT`).
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long, default_value = "gh")]
        gh: PathBuf,
        #[arg(long, default_value = "curl")]
        curl: PathBuf,
    },
    /// `dir` holds exactly the assets of the commit, each tarball and package with its bundle.
    Check {
        dir: PathBuf,
        #[arg(long)]
        commit: String,
    },
    /// Create the release and publish it.
    Publish {
        dir: PathBuf,
        #[arg(long)]
        repo: String,
        /// `v<major>.<minor>.<patch>`.
        #[arg(long)]
        tag: String,
        #[arg(long)]
        commit: String,
        /// The build run the files came from.
        #[arg(long)]
        run_id: u64,
        /// Where the notes are written (must be outside `dir`).
        #[arg(long)]
        notes_file: PathBuf,
        /// A paragraph added to the notes; repeat for more.
        #[arg(long)]
        note: Vec<String>,
        #[arg(long, default_value = "gh")]
        gh: PathBuf,
    },
}

/// The directory this crate is in: `crates/xtask`'s grandparent, the repository root.
fn default_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// `git -C root args`: its stdout.
pub(crate) fn git_stdout(root: &Path, args: &[&str]) -> Result<Vec<u8>, Error> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(Error::spawn("git".to_owned()))?;
    if !out.status.success() {
        return Err(Error::Failed(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim_end()
        )));
    }
    Ok(out.stdout)
}

/// The `cargo` program: the one that ran this xtask.
#[expect(
    clippy::disallowed_methods,
    reason = "`CARGO` is set by cargo itself for the process it runs, not configuration"
)]
fn cargo_program() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

fn run(cli: Cli) -> Result<Vec<String>, Error> {
    let root = cli.root.unwrap_or_else(default_root);
    match cli.verb {
        Verb::BuildCommit {
            binary,
            commit,
            version,
        } => {
            let mut printed = vec![build_commit::check(&binary, &commit)?];
            if let Some(version) = version {
                printed.push(release::check_built(
                    &binary,
                    &version,
                    &commit,
                    build_commit::run_version,
                )?);
            }
            Ok(printed)
        }
        Verb::Advisories(args) => advisories::run(&args, &root, &cargo_program()),
        Verb::Fetch(args) => {
            let unpack = args.unpack().map_err(Error::Usage)?;
            Ok(vec![fetch::run(&args, &unpack)?])
        }
        Verb::FarmCheck { buck2 } => Ok(vec![farm::check(&buck2)?]),
        Verb::MacFarm(args) => mac_farm::run(&args, &root),
        Verb::Licenses {
            metadata,
            package,
            out,
        } => licenses::licenses(&metadata, &package, &out),
        Verb::Package {
            binary,
            also,
            sbom,
            licenses,
            dir,
            platform,
            commit,
            out,
        } => package::package_programs(
            package::Programs {
                binary: &binary,
                also: &also,
            },
            sbom.as_deref(),
            licenses.as_deref(),
            dir.as_deref(),
            platform,
            &commit,
            &out,
        ),
        Verb::Sums(SumsVerb::Assemble {
            dir,
            expect,
            summary,
            digest_output,
        }) => sums::assemble(
            &dir,
            expect.as_deref(),
            summary.as_deref(),
            digest_output.as_deref(),
        ),
        Verb::VerifyAssets(VerifyAssets::Sums { dir }) => {
            Ok(vec![sums::verify_sums(&dir, fetch::Sha256::of)?])
        }
        Verb::VerifyAssets(VerifyAssets::Attestations {
            dir,
            repo,
            workflow_ref,
            source_ref,
            commit,
            trusted_root,
            gh,
        }) => {
            let scratch = root.join("target").join("verify-assets-scratch");
            std::fs::create_dir_all(&scratch)
                .map_err(Error::spawn(format!("create {}", scratch.display())))?;
            let attestations = sums::Attestations {
                repo: &repo,
                workflow_ref: &workflow_ref,
                source_ref: &source_ref,
                commit: &commit,
                trusted_root: trusted_root.as_deref(),
                gh: &gh,
                scratch: &scratch,
            };
            sums::verify_attestations(&dir, &attestations)
        }
        Verb::VerifyAssets(VerifyAssets::HostkeeperPackage {
            dir,
            version,
            platform,
            scratch,
        }) => release::hostkeeper_verify::verify_package(&dir, &version, platform, &scratch),
        Verb::VerifyAssets(VerifyAssets::HostkeeperIndex {
            dir,
            commit,
            scratch,
        }) => release::hostkeeper_verify::verify_index(&dir, &commit, &scratch),
        Verb::Release(ReleaseVerb::Locate {
            repo,
            commit,
            output,
            gh,
        }) => release::locate(&release::RealGh(gh), &repo, &commit, output.as_deref()),
        Verb::Release(ReleaseVerb::Plan {
            repo,
            commit,
            version_file,
            freeze,
            output,
            gh,
        }) => {
            let version = version_file
                .as_deref()
                .map(release::read_version)
                .transpose()?
                .flatten();
            release::plan(
                &release::RealGh(gh),
                &release::Request {
                    repo: &repo,
                    commit: &commit,
                    version: version.as_deref(),
                    freeze: &freeze,
                    output: output.as_deref(),
                },
            )
        }
        Verb::Release(ReleaseVerb::Version {
            repo,
            version_file,
            output,
            record,
            gh,
        }) => {
            let text = version_file
                .as_deref()
                .map(release::read_version)
                .transpose()?
                .flatten();
            release::version(
                &release::RealGh(gh),
                &repo,
                text.as_deref(),
                output.as_deref(),
                record.as_deref(),
            )
        }
        Verb::Release(ReleaseVerb::Red(args)) => release::red::run(&args),
        Verb::Release(ReleaseVerb::SetVersion { version }) => release::set_version(&root, &version),
        Verb::Release(ReleaseVerb::CheckBinary {
            dir,
            tag,
            commit,
            scratch,
        }) => release::check_binary(&dir, &tag, &commit, &scratch, build_commit::run_version),
        Verb::Release(ReleaseVerb::Manual {
            repo,
            tag,
            commit,
            workflow_commit,
            note,
            output,
            gh,
        }) => release::manual(
            &release::RealGh(gh),
            &release::ManualRequest {
                repo: &repo,
                tag: &tag,
                commit: &commit,
                workflow_commit: &workflow_commit,
                note: &note,
                output: output.as_deref(),
            },
        ),
        Verb::Release(ReleaseVerb::HostkeeperPackage {
            binary,
            version,
            min_hostkeeper,
            platform,
            out,
        }) => release::hostkeeper_package::hostkeeper_package(
            &binary,
            &version,
            &min_hostkeeper,
            platform,
            &out,
        ),
        Verb::Release(ReleaseVerb::TapTarball {
            dir,
            commit,
            version,
            platform,
        }) => release::tap_tarball::tap_tarball(&dir, &commit, &version, platform),
        Verb::Release(ReleaseVerb::Deb {
            binary,
            version,
            platform,
            licenses,
            out,
        }) => release::deb::deb(&binary, &version, platform, &licenses, &out),
        Verb::Release(ReleaseVerb::DebRunnable {
            dir,
            version,
            platform,
            licenses,
            out,
        }) => release::deb::runnable::deb_runnable(&dir, &version, platform, &licenses, &out),
        Verb::Release(ReleaseVerb::Rpm {
            binary,
            version,
            platform,
            licenses,
            out,
        }) => release::rpm::rpm(&binary, &version, platform, &licenses, &out),
        Verb::Release(ReleaseVerb::MacosPkg {
            version,
            binary,
            stage,
            out,
        }) => release::macos_pkg::build(
            &release::macos_pkg::PkgTools::system(),
            &release::macos_pkg::Request {
                version: &version,
                binary: &binary,
                stage: &stage,
                out: &out,
            },
        ),
        Verb::Release(ReleaseVerb::MacCheckArgs(args)) => {
            release::mac_check_args::mac_check_args(&args)
        }
        Verb::Release(ReleaseVerb::MacosAssets(args)) => {
            release::macos_assets::macos_assets(&args, &root, Path::new(&cargo_program()))
        }
        Verb::Release(ReleaseVerb::CheckMacosPkg {
            expanded,
            version,
            binary,
        }) => release::macos_pkg::check(&expanded, &version, &binary),
        Verb::Release(ReleaseVerb::CheckPkgSignature { pkg, identity }) => {
            release::pkg_signature::check(&release::macos_pkg::PkgTools::system(), &pkg, &identity)
        }
        Verb::Release(ReleaseVerb::CheckGlibc { binary, max }) => {
            release::glibc::check_glibc(&binary, &max)
        }
        Verb::Release(ReleaseVerb::RpmInfo { file }) => release::rpm::rpm_info(&file),
        Verb::Release(ReleaseVerb::HostkeeperIndex {
            dir,
            commit,
            event,
            output,
        }) => release::hostkeeper_index::hostkeeper_index(&dir, &commit, &event, output.as_deref()),
        Verb::Release(ReleaseVerb::Desired {
            repo,
            version,
            after_run,
            skip_superseded,
            min_hostkeeper,
            dir,
            apt_url,
            macos_pkg,
            output,
            gh,
            curl,
        }) => release::desired::desired(
            &release::RealGh(gh),
            &channels::check::RealHost,
            &release::desired::Request {
                repo: &repo,
                version: &version,
                after_run: &after_run,
                skip_superseded,
                min_hostkeeper: &min_hostkeeper,
                dir: &dir,
                apt_url: &apt_url,
                macos_pkg,
                curl: &curl,
                output: output.as_deref(),
            },
        ),
        Verb::Release(ReleaseVerb::DesiredApt {
            repo,
            version,
            min_hostkeeper,
            dir,
            apt_url,
            output,
            gh,
            curl,
        }) => release::desired_apt::desired_apt(
            &release::RealGh(gh),
            &channels::check::RealHost,
            &release::desired_apt::Request {
                curl: &curl,
                repo: &repo,
                version: &version,
                min_hostkeeper: &min_hostkeeper,
                dir: &dir,
                apt_url: &apt_url,
            },
            output.as_deref(),
        ),
        Verb::Channels(verb) => channels::run(verb),
        Verb::Release(ReleaseVerb::Check { dir, commit }) => release::check(&dir, &commit),
        Verb::Release(ReleaseVerb::Publish {
            dir,
            repo,
            tag,
            commit,
            run_id,
            notes_file,
            note,
            gh,
        }) => release::publish(
            &release::RealGh(gh),
            &std::thread::sleep,
            &dir,
            &repo,
            &tag,
            &commit,
            run_id,
            &notes_file,
            &note
                .into_iter()
                .filter(|n| !n.trim().is_empty())
                .collect::<Vec<_>>(),
        ),
    }
}

/// The entry point of the `xtask` binary.
#[expect(
    clippy::disallowed_macros,
    reason = "a command-line tool: the lines of a verb go to standard output and its error to standard error"
)]
pub fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("xtask: {e}");
            match e {
                Error::Usage(_) => ExitCode::from(2),
                _ => ExitCode::FAILURE,
            }
        }
    }
}
