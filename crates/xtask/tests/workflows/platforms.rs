//! The release platforms in the workflows: every platform a release is built for
//! (`xtask::package::Platform::ALL`) has its build job in `artifacts.yml` on a GitHub-hosted
//! runner of its own platform, and every later job, here and in `release.yml`, reads, signs and
//! checks its files. The tests of the workspace on the other platforms are `beta.yml`'s: no job of
//! `artifacts.yml`, which every release waits for, runs them.
//!
//! The commands of a build job and of the signing job are pinned whole ([`build_commands`],
//! [`attest_commands`]): a check that looks for a word in a command passes a command that names a
//! wrong target, binary, commit or test selection, so these compare the command lines exactly.
//!
//! [`artifacts_platform_problems`] refuses `artifacts.yml` when:
//! - a platform has no job of its name, or that job runs on another runner than [`BUILDS`] gives,
//!   its `TARGET` is not the platform's Rust target, its `env` holds anything but `TARGET` and
//!   the version, a step of it sets an `env` of its own (which would change the target, the
//!   version or a pin of the commands below without changing their text), its `run:` steps are not exactly
//!   [`build_commands`] in that order (the build, the SBOM, the check of the built binary, the
//!   resolution of the build's crates, the third-party licence notice, the package, the unpack of
//!   the tarball with the runner's own `tar` and the check of the binary unpacked from it, the
//!   hostkeeper package of the binary and its unpack with hostkeeper's rules, the copy of the
//!   tarball under the name the Homebrew tap downloads it by, on Linux the Debian package and the
//!   reads of it by `dpkg-deb`, the RPM package and the read of it by `release rpm-info`, and on macOS the check of the unpacked binary's code signature), it uses an action other than checkout, a cache restore that restores
//!   nothing on a push (`lookup-only`), a cache save and the upload, or it uploads another
//!   artifact than `assets-<platform>` from `dist/`;
//! - the cargo-cyclonedx checksum a build job names is not 64 lowercase hex digits in the file's
//!   `env`, or any job or step sets a `CYCLONEDX_` variable of its own (which would shadow the pin);
//! - a Linux build job is not built and checked against glibc 2.28 as [`super::glibc_floor`] says;
//! - a job other than `attest` has an `if:`, `attest` has another than the
//!   signing condition ([`macos_farm::ATTEST_IF`]), any job or step has `continue-on-error`, or a step that is not a cache
//!   save has an `if:` (a required step that can be skipped or fail unseen is no gate); the macOS
//!   jobs have the conditions [`super::macos_farm`] gives them (the hosted job, the farm job,
//!   `sign-pkg`, which takes whichever of the two ran, and `check-pkg`), and every job after them
//!   is held to [`macos_farm::after_macos_problems`];
//! - `sums` does not need every build job; a download of `sums` or `attest` does not
//!   take every platform's `assets-<platform>` into `dist` merged, or takes `sha256sums` or
//!   `bundles` with them; `attest` does not take the sums into `dist`;
//! - a job is named `verify` (the checks of a deployment are `release.yml`'s `verify` job, before
//!   anything is tagged), or any job has a step that runs `cargo test` (the tests of the workspace
//!   are `beta.yml`'s);
//! - `attest` lacks, for any platform, the SBOM attestation of its tarball, the provenance
//!   attestation of its tarball alone, or the copy of that attestation's bundle under the
//!   tarball's name, or the same two for its hostkeeper package (named by the sums job's
//!   `package-version` output), for its tap tarball and, on Linux, for its Debian package (both
//!   named by the `version` job's output), and on macOS the provenance of the Mac check's tarball
//!   ([`super::mac_check`], which has no SBOM); uses an action other than the download, the two attest actions and the
//!   upload; runs a command other than [`attest_commands`] (nothing built in this repository runs
//!   while it holds `id-token: write`); runs on another runner than ubuntu; or does not upload the
//!   bundles as `bundles`;
//! - any job but `attest` and `macos-arm64-farm` holds `id-token: write` (the farm job grants it to
//!   the workflow it calls, macos-farm.yml, whose tokens name that file; [`super::macos_farm`]
//!   holds the call and that workflow to their shape), or `sums` does not need the farm job;
//! - the artifacts the jobs upload are not exactly `xtask::release::ARTIFACTS`.
//!
//! [`release_platform_problems`] refuses `release.yml` when its `verify` job does not download
//! every platform's assets merged into `dist`, the sums into `published` and `bundles` into
//! `dist`. [`pull_request_runner_problems`] refuses any workflow a pull request starts that has a
//! job on a runner other than a GitHub-hosted Linux x86_64 one (macOS, Windows, `-arm`) without
//! [`NOT_FOR_A_PULL_REQUEST`]. The builds and tests of the other platforms (linux-arm64 and
//! macos-arm64) are the beta stage of the release: they run in `artifacts.yml` on a push and by
//! hand (`workflow_dispatch`), whose triggers [`TRIGGERS`] pins, and no pull request starts them.

use super::glibc_floor::{self, Zig};
use super::lint::{entries, entry, names, runs};
use super::macos_farm;
use super::pkg::{
    MACOS_PKG_COMMANDS, PKG_SIGNED, PKG_UNSIGNED, assets_of, pkg_attest_problems, pkg_copy,
    pkg_jobs_problems,
};
pub use super::pr_runners::pull_request_runner_problems;
use super::yaml::{self, Node, Value};

/// A platform's build job: its runner (GitHub-hosted, of the platform's own OS and architecture,
/// so the binary runs where it is built), its Rust target, the variable of the file's `env` that
/// pins the SHA-256 of its cargo-cyclonedx, the `if:` of the job (none: it runs for every event),
/// the target the Homebrew tap's formula names the platform's tarball by (`tap`, the last part of
/// `tierstore-<version>-<tap>.tar.gz`), and the Debian and RPM architectures of its packages, if it
/// has them.
pub struct Build {
    pub platform: &'static str,
    pub runner: &'static str,
    pub target: &'static str,
    pub pin: &'static str,
    pub job_if: Option<&'static str>,
    pub tap: &'static str,
    pub deb: Option<&'static str>,
    pub rpm: Option<&'static str>,
    /// How a Linux binary is linked against glibc 2.28 (`cargo zigbuild`): none for macOS.
    pub zig: Option<Zig>,
}

/// The `if:` of a job on a runner other than Linux x86_64 in a workflow a pull request starts:
/// never for a pull request (those platforms are the beta stage of the release).
pub const NOT_FOR_A_PULL_REQUEST: &str = "${{ github.event_name != 'pull_request' }}";

/// The `if:` of `beta.yml`'s `beta-macos-arm64`, the tests of the workspace on macOS: only a push
/// to main or a run by hand, never a pull request or a merge queue run (no check of a pull request
/// or of the queue runs on macOS; the macOS tests run after the merge, on main).
pub const PUSH_OR_BY_HAND: &str =
    "${{ github.event_name == 'push' || github.event_name == 'workflow_dispatch' }}";

/// The `if:` of `sums`: for a pull request the beta jobs (linux-arm64, macos-arm64 and its farm
/// build, macos-arm64-farm) are skipped and the linux-x86_64 files are summed; for a push or a run
/// by hand every build job must have succeeded, the macOS files being the hosted job's or the farm
/// job's (one of the two runs). The signed macOS installer is a file of every release a push
/// builds: `sums` waits for `check-pkg`, which runs on a push alone, so it must have succeeded on a
/// push and be skipped on a pull request and on a run by hand, which sign nothing.
pub const SUMS_IF: &str = "${{ !cancelled() && needs.linux-x86_64.result == 'success' && ((needs.linux-arm64.result == 'success' && (needs.macos-arm64.result == 'success' || needs.macos-arm64-farm.result == 'success')) || (github.event_name == 'pull_request' && needs.linux-arm64.result == 'skipped' && needs.macos-arm64.result == 'skipped' && needs.macos-arm64-farm.result == 'skipped')) && (needs.check-pkg.result == 'success' || (github.event_name != 'push' && needs.check-pkg.result == 'skipped')) }}";

/// The triggers of `artifacts.yml`: a pull request, a push to main, and by hand (the macOS build
/// of a branch, tried before it merges).
pub const TRIGGERS: [&str; 3] = ["pull_request", "push", "workflow_dispatch"];

/// The tests `beta.yml` runs on linux-arm64 and macos-arm64: every test of every crate of the
/// workspace, none left out (no `--no-run`, no filter). No build job of `artifacts.yml` runs it.
pub const BETA_TESTS: &str =
    "cargo test --locked --workspace --features tierstore/s3 --no-fail-fast";

/// The build job of every release platform.
pub const BUILDS: &[Build] = &[
    Build {
        platform: "linux-x86_64",
        runner: "ubuntu-24.04",
        target: "x86_64-unknown-linux-gnu",
        pin: "CYCLONEDX_SHA256_X86_64_LINUX",
        job_if: None,
        tap: "linux-x86_64",
        deb: Some("amd64"),
        rpm: Some("x86_64"),
        zig: Some(Zig {
            arch: "x86_64",
            zig_pin: "ZIG_SHA256_X86_64_LINUX",
            zigbuild_pin: "ZIGBUILD_SHA256_X86_64_LINUX",
        }),
    },
    Build {
        platform: "linux-arm64",
        runner: "ubuntu-24.04-arm",
        target: "aarch64-unknown-linux-gnu",
        pin: "CYCLONEDX_SHA256_AARCH64_LINUX",
        job_if: Some(NOT_FOR_A_PULL_REQUEST),
        tap: "linux-aarch64",
        deb: Some("arm64"),
        rpm: Some("aarch64"),
        zig: Some(Zig {
            arch: "aarch64",
            zig_pin: "ZIG_SHA256_AARCH64_LINUX",
            zigbuild_pin: "ZIGBUILD_SHA256_AARCH64_LINUX",
        }),
    },
    Build {
        platform: "macos-arm64",
        runner: "macos-15",
        target: "aarch64-apple-darwin",
        pin: "CYCLONEDX_SHA256_AARCH64_MACOS",
        job_if: Some(macos_farm::HOSTED_IF),
        tap: "macos-arm64",
        deb: None,
        rpm: None,
        zig: None,
    },
];

/// The artifact that holds the provenance bundles of every platform's tarball.
const BUNDLES: &str = "bundles";

/// The artifact that holds `SHA256SUMS`.
const SUMS: &str = "sha256sums";

/// The hostkeeper package version a build job names its package by: the release version and the
/// first 12 digits of the commit, what the binary's `--version` prints.
pub const PACKAGE_VERSION: &str = "$RELEASE_VERSION+${GITHUB_SHA::12}";

/// The hostkeeper version the packages need: the first whose loader reads `platform`.
pub const MIN_HOSTKEEPER: &str = "0.1.0";

/// The check of the macOS package's binary: its code signature, where hostkeeper's unpack of the
/// build job put it.
pub const CODESIGN: &str = "codesign --verify --strict \"$RUNNER_TEMP/hostkeeper/packages/tierstore/$RELEASE_VERSION+${GITHUB_SHA::12}/bin/tierstore\"";

/// The build of a platform that is not linked by zig.
pub const BUILD: &str = "cargo build --locked --release --target \"$TARGET\" -p tierstore --features server --bin tierstore";

/// The `run:` commands of the build job of `b`, in order.
pub fn build_commands(b: &Build) -> Vec<String> {
    let platform = b.platform;
    let pin = b.pin;
    let mut commands = vec![
        "rustup toolchain install".to_owned(),
        format!(
            "cargo xtask fetch --url \"https://github.com/CycloneDX/cyclonedx-rust-cargo/releases/download/cargo-cyclonedx-$CYCLONEDX_VERSION/cargo-cyclonedx-$TARGET.tar.xz\" --sha256 \"${pin}\" --out \"$HOME/.cargo/bin/cargo-cyclonedx\" --extract tar.xz --member \"cargo-cyclonedx-$TARGET/cargo-cyclonedx\""
        ),
        "cargo cyclonedx --version".to_owned(),
        "cargo xtask release set-version --version \"$RELEASE_VERSION\"".to_owned(),
        "cp Cargo.lock \"$RUNNER_TEMP/Cargo.lock.release\"".to_owned(),
        BUILD.to_owned(),
        "cargo xtask build-commit \"target/$TARGET/release/tierstore\" \"$GITHUB_SHA\" --version \"$RELEASE_VERSION\"".to_owned(),
        "cargo cyclonedx --format json --spec-version 1.5 --describe binaries --target \"$TARGET\"".to_owned(),
        "cmp Cargo.lock \"$RUNNER_TEMP/Cargo.lock.release\"".to_owned(),
        "cargo metadata --locked --format-version 1 --manifest-path crates/tierstore/Cargo.toml --features server --filter-platform \"$TARGET\" > \"$RUNNER_TEMP/metadata.json\"".to_owned(),
        "cargo xtask licenses --metadata \"$RUNNER_TEMP/metadata.json\" --package tierstore --out \"$RUNNER_TEMP/THIRD-PARTY-LICENSES.txt\"".to_owned(),
        format!(
            "cargo xtask package --binary \"target/$TARGET/release/tierstore\" --sbom crates/tierstore/tierstore_bin.cdx.json --licenses \"$RUNNER_TEMP/THIRD-PARTY-LICENSES.txt\" --platform {platform} --commit \"$GITHUB_SHA\" --out dist"
        ),
        "mkdir \"$RUNNER_TEMP/unpacked\"".to_owned(),
        format!(
            "tar -xzf \"dist/tierstore-${{GITHUB_SHA}}-{platform}.tar.gz\" -C \"$RUNNER_TEMP/unpacked\" tierstore"
        ),
        "cargo xtask build-commit \"$RUNNER_TEMP/unpacked/tierstore\" \"$GITHUB_SHA\" --version \"$RELEASE_VERSION\"".to_owned(),
        format!(
            "cargo xtask release hostkeeper-package --binary \"target/$TARGET/release/tierstore\" --version \"{PACKAGE_VERSION}\" --min-hostkeeper {MIN_HOSTKEEPER} --platform {platform} --out dist"
        ),
        format!(
            "cargo xtask verify-assets hostkeeper-package dist --version \"{PACKAGE_VERSION}\" --platform {platform} --scratch \"$RUNNER_TEMP/hostkeeper\""
        ),
        format!(
            "cargo xtask release tap-tarball dist --commit \"$GITHUB_SHA\" --version \"$RELEASE_VERSION\" --platform {platform}"
        ),
    ];
    glibc_floor::splice_zig_commands(b, &mut commands);
    if let Some(architecture) = b.deb {
        let file = deb_file("${RELEASE_VERSION}", architecture);
        commands.push(format!(
            "cargo xtask release deb --binary \"target/$TARGET/release/tierstore\" --version \"$RELEASE_VERSION\" --platform {platform} --licenses \"$RUNNER_TEMP/THIRD-PARTY-LICENSES.txt\" --out dist"
        ));
        commands.push(format!("dpkg-deb --info \"dist/{file}\""));
        commands.push(format!("dpkg-deb --contents \"dist/{file}\""));
    }
    if let Some(architecture) = b.rpm {
        let file = rpm_file("${RELEASE_VERSION}", architecture);
        commands.push(format!(
            "cargo xtask release rpm --binary \"target/$TARGET/release/tierstore\" --version \"$RELEASE_VERSION\" --platform {platform} --licenses \"$RUNNER_TEMP/THIRD-PARTY-LICENSES.txt\" --out dist"
        ));
        commands.push(format!("cargo xtask release rpm-info \"dist/{file}\""));
    }
    if b.platform == "macos-arm64" {
        commands.push(CODESIGN.to_owned());
        commands.extend(MACOS_PKG_COMMANDS.map(str::to_owned));
        commands.extend(super::mac_check::COMMANDS.map(str::to_owned));
    }
    commands
}

/// The file name of the Debian package of `version` (a literal, or a variable as a shell or an
/// expression writes it) for `architecture`.
pub fn deb_file(version: &str, architecture: &str) -> String {
    format!("tierstore_{version}_{architecture}.deb")
}

/// The file name of the RPM package of `version` (a literal, or a variable as a shell or an
/// expression writes it) for `architecture`.
pub fn rpm_file(version: &str, architecture: &str) -> String {
    format!("tierstore-{version}-1.{architecture}.rpm")
}

/// The copy of the bundle of the RPM package of `architecture` under the package's name.
pub fn rpm_copy(architecture: &str) -> String {
    format!(
        "cp \"$BUNDLE\" \"dist/{}.sigstore.json\"",
        rpm_file("${RELEASE_VERSION}", architecture)
    )
}

/// The copy of the bundle of the tap tarball of the platform whose tap target is `tap` under the
/// tarball's name.
pub fn tap_copy(tap: &str) -> String {
    format!("cp \"$BUNDLE\" \"dist/tierstore-${{RELEASE_VERSION}}-{tap}.tar.gz.sigstore.json\"")
}

/// The copy of the bundle of the Debian package of `architecture` under the package's name.
pub fn deb_copy(architecture: &str) -> String {
    format!(
        "cp \"$BUNDLE\" \"dist/{}.sigstore.json\"",
        deb_file("${RELEASE_VERSION}", architecture)
    )
}

/// The build of `platform`, if it is one of [`BUILDS`].
fn build_of(platform: &str) -> Option<&'static Build> {
    BUILDS.iter().find(|b| b.platform == platform)
}

/// The `run:` commands of `attest` for `platforms`, in order: the two checks of the sums, then
/// the copy of each platform's bundle, then (with macos-arm64) the copy of the bundle of the tarball
/// of the Mac check, then the copy of each platform's hostkeeper package's
/// bundle, then the copy of each platform's tap tarball's bundle, then the copy of each Linux
/// platform's Debian package's bundle, then that of its RPM package's.
pub fn attest_commands(platforms: &[&str]) -> Vec<String> {
    let mut commands = vec![
        "/usr/bin/sha256sum --check --strict <<< \"$SUMS_SHA256  dist/SHA256SUMS\"".to_owned(),
        "/usr/bin/sha256sum --check --strict SHA256SUMS".to_owned(),
    ];
    for platform in platforms {
        commands.push(format!(
            "cp \"$BUNDLE\" \"dist/tierstore-${{GITHUB_SHA}}-{platform}.tar.gz.sigstore.json\""
        ));
    }
    if platforms.contains(&"macos-arm64") {
        commands.push(super::mac_check::mac_check_copy());
    }
    for platform in platforms {
        commands.push(package_copy(platform));
    }
    for build in platforms.iter().filter_map(|p| build_of(p)) {
        commands.push(tap_copy(build.tap));
    }
    for build in platforms.iter().filter_map(|p| build_of(p)) {
        commands.extend(build.deb.map(deb_copy));
    }
    for build in platforms.iter().filter_map(|p| build_of(p)) {
        commands.extend(build.rpm.map(rpm_copy));
    }
    if platforms.contains(&"macos-arm64") {
        commands.push(pkg_copy());
    }
    commands
}

/// The copy of the bundle of the hostkeeper package of `platform` under the package's name.
pub fn package_copy(platform: &str) -> String {
    format!(
        "cp \"$BUNDLE\" \"dist/tierstore-${{PACKAGE_VERSION}}-{platform}.tar.zst.sigstore.json\""
    )
}

/// The version of the hostkeeper packages, as the attest job reads it: the sums job's output.
pub const PACKAGE_VERSION_OUTPUT: &str = "${{ needs.sums.outputs.package-version }}";

/// Whether the artifact `name` is taken by the download `pattern`, where `*` stands for any run
/// of characters (the only wildcard these workflows use).
pub fn matches(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let tail: Vec<&str> = parts.collect();
    let Some((last, middle)) = tail.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// The steps of `job`.
pub fn steps(job: Option<&Node>) -> &[Node] {
    match job.and_then(|j| entry(j, "steps")).map(|s| &s.value) {
        Some(Value::Seq(items)) => items,
        _ => &[],
    }
}

/// The text at `path` (keys, one level each) under `node`.
pub fn at<'a>(node: &'a Node, path: &[&str]) -> Option<&'a str> {
    let mut here = node;
    for key in path {
        here = entry(here, key)?;
    }
    here.as_str()
}

/// The steps of `job` that use the action `action` (`<owner>/<name>@`).
pub fn using<'a>(job: Option<&'a Node>, action: &str) -> Vec<&'a Node> {
    steps(job)
        .iter()
        .filter(|s| at(s, &["uses"]).is_some_and(|u| u.starts_with(action)))
        .collect()
}

/// The `run:` commands of `job`, each without its trailing newline.
pub fn commands(job: Option<&Node>) -> Vec<&str> {
    runs(job).into_iter().map(str::trim_end).collect()
}

/// One line per difference of the commands `got` of `name` from `want`: each one missing, each
/// one that is not wanted, and an order other than `want`'s.
pub fn command_problems(name: &str, got: &[&str], want: &[String]) -> Vec<String> {
    let mut problems = Vec::new();
    for w in want {
        if !got.contains(&w.as_str()) {
            problems.push(format!("{name}: does not run `{w}`"));
        }
    }
    for g in got {
        if !want.iter().any(|w| w == g) {
            problems.push(format!(
                "{name}: runs `{g}`, which is not one of its commands"
            ));
        }
    }
    if problems.is_empty() && got.len() == want.len() && got.iter().zip(want).any(|(g, w)| g != w) {
        problems.push(format!("{name}: runs its commands out of order"));
    }
    if problems.is_empty() && got.len() != want.len() {
        problems.push(format!("{name}: runs a command twice"));
    }
    problems
}

/// One line per action of `job` (named `name`) that is not one of `allowed` (`<owner>/<name>@`).
pub fn action_problems(name: &str, job: Option<&Node>, allowed: &[&str]) -> Vec<String> {
    steps(job)
        .iter()
        .filter_map(|s| at(s, &["uses"]))
        .filter(|u| !allowed.iter().any(|a| u.starts_with(a)))
        .map(|u| format!("{name}: uses {u}, which is not one of its actions"))
        .collect()
}

/// One line per way `job` (named `name`) can be skipped or fail unseen: a job `if:` other than
/// `job_if`, `continue-on-error` on it or a step, or an `if:` on a step that is not a cache save.
pub fn execution_problems(name: &str, job: &Node, job_if: Option<&str>) -> Vec<String> {
    let mut problems = Vec::new();
    let condition = at(job, &["if"]);
    if condition != job_if {
        problems.push(format!(
            "{name}: runs under `if: {condition:?}`, not {job_if:?}"
        ));
    }
    if entry(job, "continue-on-error").is_some() {
        problems.push(format!("{name}: has continue-on-error"));
    }
    for step in steps(Some(job)) {
        let label = at(step, &["name"])
            .or_else(|| at(step, &["uses"]))
            .or_else(|| at(step, &["run"]))
            .unwrap_or_default();
        if entry(step, "continue-on-error").is_some() {
            problems.push(format!("{name}: the step `{label}` has continue-on-error"));
        }
        let saves = at(step, &["uses"]).is_some_and(|u| u.starts_with("actions/cache/save@"));
        if entry(step, "if").is_some() && !saves {
            problems.push(format!("{name}: the step `{label}` has an `if:`"));
        }
    }
    problems
}

pub const DOWNLOAD: &str = "actions/download-artifact@";
pub const UPLOAD: &str = "actions/upload-artifact@";

/// One line per way the downloads of the job `name` do not take every platform's assets into
/// `dist`, merged, alone; and do not take each artifact of `named` (`(artifact, directory)`)
/// into its directory.
fn download_problems(
    name: &str,
    job: Option<&Node>,
    platforms: &[&str],
    named: &[(&str, &str)],
) -> Vec<String> {
    let downloads = using(job, DOWNLOAD);
    let by_pattern: Vec<&&Node> = downloads
        .iter()
        .filter(|s| at(s, &["with", "pattern"]).is_some())
        .collect();
    let mut problems = Vec::new();
    for platform in platforms {
        let assets = format!("assets-{platform}");
        if !by_pattern
            .iter()
            .any(|s| at(s, &["with", "pattern"]).is_some_and(|p| matches(p, &assets)))
        {
            problems.push(format!("{name}: no download takes {assets}"));
        }
    }
    for step in &by_pattern {
        let pattern = at(step, &["with", "pattern"]).unwrap_or_default();
        for other in [SUMS, BUNDLES] {
            if matches(pattern, other) {
                problems.push(format!(
                    "{name}: the assets download `{pattern}` also takes {other}"
                ));
            }
        }
        if at(step, &["with", "path"]) != Some("dist") {
            problems.push(format!("{name}: the assets download is not into dist"));
        }
        if at(step, &["with", "merge-multiple"]) != Some("true") {
            problems.push(format!(
                "{name}: the assets download does not merge the platforms into one directory"
            ));
        }
    }
    for (artifact, directory) in named {
        let into = downloads
            .iter()
            .find(|s| at(s, &["with", "name"]) == Some(*artifact))
            .and_then(|s| at(s, &["with", "path"]));
        if into != Some(*directory) {
            problems.push(format!(
                "{name}: does not download {artifact} into {directory} (into {into:?})"
            ));
        }
    }
    problems
}

/// Whether `value` is 64 lowercase hex digits.
pub fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// One line per way the build job of `b` (`build`) in `doc` is not the build of its platform.
fn build_problems(doc: &Node, b: &Build, build: &Node) -> Vec<String> {
    let platform = b.platform;
    let mut problems = Vec::new();
    let runner = at(build, &["runs-on"]);
    if runner != Some(b.runner) {
        problems.push(format!(
            "{platform}: runs on {runner:?}, not {:?}, the runner of its platform",
            b.runner
        ));
    }
    let target = at(build, &["env", "TARGET"]);
    if target != Some(b.target) {
        problems.push(format!(
            "{platform}: TARGET is {target:?}, not {:?}, the Rust target of its platform",
            b.target
        ));
    }
    let mut keys: Vec<&str> = entry(build, "env")
        .map_or(&[][..], entries)
        .iter()
        .filter_map(|(k, _)| k.as_str())
        .collect();
    keys.sort_unstable();
    if keys != ["RELEASE_VERSION", "TARGET"] {
        problems.push(format!(
            "{platform}: its env sets {keys:?}, not RELEASE_VERSION and TARGET alone"
        ));
    }
    for step in steps(Some(build)) {
        if let Some(env) = entry(step, "env") {
            let label = at(step, &["name"])
                .or_else(|| at(step, &["run"]))
                .or_else(|| at(step, &["uses"]))
                .unwrap_or_default();
            let set: Vec<&str> = entries(env)
                .iter()
                .filter_map(|(k, _)| k.as_str())
                .collect();
            problems.push(format!(
                "{platform}: the step `{label}` sets its own env {set:?}; a build step takes the job's"
            ));
        }
    }
    problems.extend(command_problems(
        platform,
        &commands(Some(build)),
        &build_commands(b),
    ));
    problems.extend(action_problems(
        platform,
        Some(build),
        &[
            "actions/checkout@",
            "actions/cache/restore@",
            "actions/cache/save@",
            UPLOAD,
        ],
    ));
    let clean = using(Some(build), "actions/cache/restore@")
        .iter()
        .all(|s| at(s, &["with", "lookup-only"]) == Some("${{ github.event_name == 'push' }}"));
    if !clean {
        problems.push(format!(
            "{platform}: restores a cache on a push; the signed binary is built from a clean target"
        ));
    }
    if !at(doc, &["env", b.pin]).is_some_and(is_sha256) {
        problems.push(format!(
            "{platform}: the cargo-cyclonedx pin {} is not 64 lowercase hex digits in the file's env",
            b.pin
        ));
    }
    problems.extend(glibc_floor::pin_problems(doc, b));
    problems.extend(glibc_floor::cache_problems(b, build));
    let uploads: Vec<(Option<&str>, Option<&str>)> = using(Some(build), UPLOAD)
        .iter()
        .map(|s| (at(s, &["with", "name"]), at(s, &["with", "path"])))
        .collect();
    let want = format!("assets-{platform}");
    let mut wanted = Vec::new();
    if platform == "macos-arm64" {
        wanted.push((Some(PKG_UNSIGNED), Some("pkg/")));
    }
    wanted.push((Some(want.as_str()), Some("dist/")));
    if uploads != wanted {
        problems.push(format!(
            "{platform}: uploads {uploads:?}, not {wanted:?} (the unsigned installer from pkg/ on macOS, then the files from dist/)"
        ));
    }
    problems
}

/// One line per way `jobs` of `artifacts.yml` puts onto the release path what is not its own: a
/// job named `verify` (release.yml's `verify` makes the checks of a deployment before anything is
/// tagged) and a step that runs `cargo test` (the tests of the workspace are beta.yml's and never
/// hold a release).
fn release_path_problems(jobs: &[(Node, Node)]) -> Vec<String> {
    let mut problems = Vec::new();
    for (name, body) in jobs {
        let name = name.as_str().unwrap_or_default();
        if name == "verify" {
            problems.push(
                "artifacts.yml: job `verify` is release.yml's: the checks of a deployment are made there before anything is tagged"
                    .to_owned(),
            );
        }
        if runs(Some(body)).iter().any(|r| r.contains("cargo test")) {
            problems.push(format!(
                "artifacts.yml: job {name} runs `cargo test`: the workspace tests are beta.yml's, not a step of a build job"
            ));
        }
    }
    problems
}

/// One line per `CYCLONEDX_` variable a job or a step of `jobs` sets for itself: it would shadow
/// the pin of the file's `env` that the check above reads.
fn shadow_problems(jobs: &[(Node, Node)]) -> Vec<String> {
    let mut problems = Vec::new();
    for (name, job) in jobs {
        let name = name.as_str().unwrap_or_default();
        let mut scopes = vec![(name.to_owned(), entry(job, "env"))];
        for step in steps(Some(job)) {
            let label = at(step, &["name"])
                .or_else(|| at(step, &["run"]))
                .unwrap_or_default();
            scopes.push((format!("{name}: the step `{label}`"), entry(step, "env")));
        }
        for (scope, env) in scopes {
            for (key, _) in env.map_or(&[][..], entries) {
                let key = key.as_str().unwrap_or_default();
                if glibc_floor::shadows(key) {
                    problems.push(format!(
                        "{scope}: sets {key}, which shadows the file's cargo-cyclonedx, zig and glibc pins"
                    ));
                }
            }
        }
    }
    problems
}

/// One line per way `artifacts.yml` (`text`) does not build, sum, sign and check every one of
/// `platforms`, with `artifacts` the artifacts a release waits for.
pub fn artifacts_platform_problems(
    text: &str,
    platforms: &[&str],
    artifacts: &[&str],
) -> Vec<String> {
    let doc = match yaml::load(text) {
        Ok(doc) => doc,
        Err(e) => return vec![e],
    };
    let jobs = entry(&doc, "jobs").map_or(&[][..], entries);
    let job = |name: &str| {
        jobs.iter()
            .find(|(k, _)| k.as_str() == Some(name))
            .map(|(_, v)| v)
    };
    let mut problems = Vec::new();
    let triggers = names(entry(&doc, "on"));
    if triggers != TRIGGERS {
        problems.push(format!(
            "artifacts.yml: triggers are {triggers:?}, not {TRIGGERS:?}"
        ));
    }
    for platform in platforms {
        let Some(b) = BUILDS.iter().find(|b| b.platform == *platform) else {
            problems.push(format!(
                "{platform}: no runner, target or pin for its build"
            ));
            continue;
        };
        match job(platform) {
            Some(build) => problems.extend(build_problems(&doc, b, build)),
            None => problems.push(format!("{platform}: no build job")),
        }
    }
    problems.extend(shadow_problems(jobs));
    for (name, body) in jobs {
        let name = name.as_str().unwrap_or_default();
        let job_if = match name {
            "attest" => Some(macos_farm::ATTEST_IF),
            "sign-pkg" => Some(macos_farm::SIGN_PKG_IF),
            "check-pkg" => Some(macos_farm::CHECK_PKG_IF),
            macos_farm::CALLER => Some(macos_farm::FARM_IF),
            "sums" => Some(SUMS_IF),
            _ => BUILDS
                .iter()
                .find(|b| b.platform == name)
                .and_then(|b| b.job_if),
        };
        let mut found = execution_problems(name, body, job_if);
        if name == "sign-pkg" {
            // The two cleanup steps run under `if: ${{ always() }}`; `sign_pkg_problems` pins them.
            found.retain(|p| !p.contains("has an `if:`"));
        }
        problems.extend(found);
    }
    let needs = names(job("sums").and_then(|j| entry(j, "needs")));
    for platform in platforms {
        if !needs.iter().any(|n| n == platform) {
            problems.push(format!("sums: does not need {platform}"));
        }
    }
    if platforms.contains(&"macos-arm64") {
        if !needs.iter().any(|n| n == macos_farm::CALLER) {
            problems.push(format!("sums: does not need {}", macos_farm::CALLER));
        }
        problems.extend(macos_farm::caller_problems(jobs));
        problems.extend(macos_farm::after_macos_problems(jobs));
    }
    problems.extend(pkg_jobs_problems(platforms, jobs, &needs));
    let with_pkg = assets_of(platforms);
    problems.extend(download_problems("sums", job("sums"), &with_pkg, &[]));
    problems.extend(download_problems(
        "attest",
        job("attest"),
        &with_pkg,
        &[(SUMS, "dist")],
    ));
    problems.extend(release_path_problems(jobs));
    problems.extend(attest_problems(job("attest"), platforms));

    // `attest` holds `id-token: write`, and the call of the farm build grants it to the workflow it
    // calls, whose tokens name that file (macos_farm.rs); no other job of this file holds it.
    for (name, body) in jobs {
        let name = name.as_str().unwrap_or_default();
        let signs = at(body, &["permissions", "id-token"]) == Some("write");
        let holder = name == "attest" || name == macos_farm::CALLER;
        if signs != holder {
            problems.push(format!(
                "{name}: id-token: write is {}; attest alone holds it, and {} for the workflow it calls",
                if signs { "held" } else { "not held" },
                macos_farm::CALLER
            ));
        }
    }

    // The version record of the `version` job is read by its name alone, by the release plan,
    // and never downloaded: it is not one of the files a release waits for. `artifacts_problems`
    // (lint.rs) pins that step.
    let record = format!(
        "{}${{{{ steps.version.outputs.version }}}}",
        xtask::release::VERSION_ARTIFACT
    );
    let mut uploaded: Vec<&str> = jobs
        .iter()
        .flat_map(|(_, body)| using(Some(body), UPLOAD))
        .filter_map(|s| at(s, &["with", "name"]))
        .filter(|name| *name != record)
        .collect();
    uploaded.sort_unstable();
    let mut wanted = artifacts.to_vec();
    if platforms.contains(&"macos-arm64") {
        wanted.extend([PKG_UNSIGNED, PKG_SIGNED]);
    }
    wanted.sort_unstable();
    if uploaded != wanted {
        problems.push(format!(
            "the jobs upload {uploaded:?}, not the artifacts a release waits for and the unsigned and signed installer, {wanted:?}"
        ));
    }
    problems
}

/// One line per way `attest` does not sign every one of `platforms`, or does more than sign.
fn attest_problems(attest: Option<&Node>, platforms: &[&str]) -> Vec<String> {
    let mut problems = Vec::new();
    // The tap tarballs and Debian and RPM packages are named by the `version` job's output.
    if !names(attest.and_then(|j| entry(j, "needs"))).contains(&"version".to_owned()) {
        problems.push("attest: does not need version".to_owned());
    }
    let sbom_steps = using(attest, "actions/attest-sbom@");
    let provenance_steps = using(attest, "actions/attest-build-provenance@");
    for platform in platforms {
        let stem = format!("tierstore-${{{{ github.sha }}}}-{platform}");
        let tarball = format!("dist/{stem}.tar.gz");
        let sbom = format!("dist/{stem}.cdx.json");
        let attested = sbom_steps.iter().any(|s| {
            at(s, &["with", "subject-path"]) == Some(tarball.as_str())
                && at(s, &["with", "sbom-path"]) == Some(sbom.as_str())
        });
        if !attested {
            problems.push(format!(
                "attest: no SBOM attestation of {tarball} with {sbom}"
            ));
        }
        let id = format!("provenance-tierstore-{platform}");
        let own = provenance_steps.iter().any(|s| {
            at(s, &["id"]) == Some(id.as_str())
                && at(s, &["with", "subject-path"]) == Some(tarball.as_str())
        });
        if !own {
            problems.push(format!(
                "attest: no provenance attestation `{id}` of {tarball} alone"
            ));
        }
        let output = format!("${{{{ steps.{id}.outputs.bundle-path }}}}");
        let copy = format!(
            "cp \"$BUNDLE\" \"dist/tierstore-${{GITHUB_SHA}}-{platform}.tar.gz.sigstore.json\""
        );
        let copied = steps(attest).iter().any(|s| {
            at(s, &["env", "BUNDLE"]) == Some(output.as_str())
                && at(s, &["run"]).is_some_and(|r| r.trim_end() == copy)
        });
        if !copied {
            problems.push(format!(
                "attest: the bundle of {platform} is not copied as `{copy}` from {output}"
            ));
        }
        problems.extend(package_attest_problems(attest, &provenance_steps, platform));
        problems.extend(distribution_attest_problems(
            attest,
            &provenance_steps,
            platform,
        ));
    }
    if platforms.contains(&"macos-arm64") {
        problems.extend(pkg_attest_problems(attest, &provenance_steps));
        problems.extend(super::mac_check::attest_problems(attest, &provenance_steps));
    }
    problems.extend(action_problems(
        "attest",
        attest,
        &[
            DOWNLOAD,
            "actions/attest-build-provenance@",
            "actions/attest-sbom@",
            UPLOAD,
        ],
    ));
    problems.extend(command_problems(
        "attest",
        &commands(attest),
        &attest_commands(platforms),
    ));
    if !attest
        .and_then(|j| at(j, &["runs-on"]))
        .is_some_and(|r| r.starts_with("ubuntu-"))
    {
        problems.push("attest: does not run on an ubuntu runner".to_owned());
    }
    let bundle_uploads: Vec<(Option<&str>, Option<&str>)> = using(attest, UPLOAD)
        .iter()
        .map(|s| (at(s, &["with", "name"]), at(s, &["with", "path"])))
        .collect();
    if bundle_uploads != [(Some(BUNDLES), Some("dist/*.sigstore.json"))] {
        problems.push(format!(
            "attest: uploads {bundle_uploads:?}, not [\"{BUNDLES}\"] from dist/*.sigstore.json"
        ));
    }
    problems
}

/// One line per way `attest` does not sign the hostkeeper package of `platform` as its own
/// subject, by the name the sums job's `package-version` output gives it, and copy that
/// attestation's bundle under the package's name.
fn package_attest_problems(
    attest: Option<&Node>,
    provenance_steps: &[&Node],
    platform: &str,
) -> Vec<String> {
    let mut problems = Vec::new();
    let package = format!("dist/tierstore-{PACKAGE_VERSION_OUTPUT}-{platform}.tar.zst");
    let id = format!("provenance-hostkeeper-{platform}");
    let own = provenance_steps.iter().any(|s| {
        at(s, &["id"]) == Some(id.as_str())
            && at(s, &["with", "subject-path"]) == Some(package.as_str())
    });
    if !own {
        problems.push(format!(
            "attest: no provenance attestation `{id}` of {package} alone"
        ));
    }
    let output = format!("${{{{ steps.{id}.outputs.bundle-path }}}}");
    let copy = package_copy(platform);
    let copied = steps(attest).iter().any(|s| {
        at(s, &["env", "BUNDLE"]) == Some(output.as_str())
            && at(s, &["env", "PACKAGE_VERSION"]) == Some(PACKAGE_VERSION_OUTPUT)
            && at(s, &["run"]).is_some_and(|r| r.trim_end() == copy)
    });
    if !copied {
        problems.push(format!(
            "attest: the bundle of the hostkeeper package of {platform} is not copied as `{copy}` from {output} with PACKAGE_VERSION {PACKAGE_VERSION_OUTPUT}"
        ));
    }
    problems
}

/// The version of the release as the attest job reads it: the `version` job's output, which the
/// build jobs gave the binary and named the tap tarballs and Debian and RPM packages by.
pub const VERSION_OUTPUT: &str = "${{ needs.version.outputs.version }}";

/// One line per way `attest` does not sign the tap tarball of `platform` and, on Linux, its Debian
/// package, each as its own subject, by the name the `version` job's output gives it, and copy
/// that attestation's bundle under the file's name.
fn distribution_attest_problems(
    attest: Option<&Node>,
    provenance_steps: &[&Node],
    platform: &str,
) -> Vec<String> {
    let Some(build) = build_of(platform) else {
        return Vec::new();
    };
    // (the kind in the step's id, the id's last part, the subject, the copy of the bundle)
    let mut files = vec![(
        "tap",
        build.tap.to_owned(),
        format!("dist/tierstore-{VERSION_OUTPUT}-{}.tar.gz", build.tap),
        tap_copy(build.tap),
    )];
    if let Some(architecture) = build.deb {
        files.push((
            "deb",
            architecture.to_owned(),
            format!("dist/{}", deb_file(VERSION_OUTPUT, architecture)),
            deb_copy(architecture),
        ));
    }
    if let Some(architecture) = build.rpm {
        files.push((
            "rpm",
            architecture.to_owned(),
            format!("dist/{}", rpm_file(VERSION_OUTPUT, architecture)),
            rpm_copy(architecture),
        ));
    }
    let mut problems = Vec::new();
    for (kind, name, subject, copy) in files {
        let id = format!("provenance-{kind}-{name}");
        let own = provenance_steps.iter().any(|s| {
            at(s, &["id"]) == Some(id.as_str())
                && at(s, &["with", "subject-path"]) == Some(subject.as_str())
        });
        if !own {
            problems.push(format!(
                "attest: no provenance attestation `{id}` of {subject} alone"
            ));
        }
        let output = format!("${{{{ steps.{id}.outputs.bundle-path }}}}");
        let copied = steps(attest).iter().any(|s| {
            at(s, &["env", "BUNDLE"]) == Some(output.as_str())
                && at(s, &["env", "RELEASE_VERSION"]) == Some(VERSION_OUTPUT)
                && at(s, &["run"]).is_some_and(|r| r.trim_end() == copy)
        });
        if !copied {
            problems.push(format!(
                "attest: the bundle of `{id}` is not copied as `{copy}` from {output} with RELEASE_VERSION {VERSION_OUTPUT}"
            ));
        }
    }
    problems
}

/// One line per way the `verify` job of `release.yml` (`text`) does not take every one of
/// `platforms`' assets into `dist` merged, the sums into `published` and the bundles into `dist`.
pub fn release_platform_problems(text: &str, platforms: &[&str]) -> Vec<String> {
    let doc = match yaml::load(text) {
        Ok(doc) => doc,
        Err(e) => return vec![e],
    };
    let verify = entry(&doc, "jobs").and_then(|j| entry(j, "verify"));
    download_problems(
        "release.yml verify",
        verify,
        &assets_of(platforms),
        &[(SUMS, "published"), (BUNDLES, "dist")],
    )
}
