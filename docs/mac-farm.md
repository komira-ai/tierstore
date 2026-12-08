# The macOS release files on a Mac of the build farm

The macOS release files of a commit (artifacts.yml's `macos-arm64`: the binary's tarball and
SBOM, its hostkeeper package, the tap tarball, `SHA256SUMS.macos-arm64` and the unsigned
installer) can be built on a Mac of the build farm instead of a GitHub-hosted macOS runner, by
the same steps. This page says how, what it needs, and what stays on hosted runners. The
mechanism is one Remote Execution (REAPI) action sent from a Linux runner by `cargo xtask
mac-farm`, which the farm runs as a job on one of its Macs, and whose outputs are brought back.

## Turning it on

It is off until the variable `MACOS_PACKAGE_ON_FARM` (of the repository or the organisation) is
`true`, exactly. Then, on a push to `main`:

- `macos-arm64-farm` runs (it calls `.github/workflows/macos-farm.yml`), and the hosted
  `macos-arm64` is skipped: their conditions are each other's negation for a push to `main`, so
  exactly one of them runs (the workflow lint holds both conditions);
- `sign-pkg` takes the unsigned installer of whichever ran (`pkg-unsigned-macos-arm64`, the same
  artifact), and `sums` takes `assets-macos-arm64` from it, as before.

Since one of the two is skipped on every push to `main`, the farm on or off, every job after them
(`sign-pkg`, `check-pkg`, `sums`, `attest`) starts its `if:` with `!cancelled()` and then names the
result of each job it needs: GitHub skips a job whose `if:` names no status function when any job
it waits for, at any depth, was skipped. A failed job still stops every job after it. The
workflow lint holds every job that waits for a macOS job to that (`after_macos_problems` in
`crates/xtask/tests/workflows/macos_farm.rs`).

A run by hand (`workflow_dispatch`, how a branch's macOS build is tried before it merges) and a
pull request are unchanged: a run by hand builds on the hosted runner, and a pull request builds
no macOS file. Unset the variable to go back.

It also needs the organisation variables the farm's other workflows read: `TS_CLIENT_ID` and
`TS_AUDIENCE` (the tailnet's federated identity, which must trust a token of this repository for
`refs/heads/main`, issued in `macos-farm.yml`), and `FARM_ADDRESS`, `FARM_INSTANCE`, `FARM_TLS`
and `FARM_DARWIN_ARM64_PROPERTIES` (the farm and its Mac platform). This repository holds no
endpoint and no property set.

## The job

`macos-farm.yml`'s one job runs on `ubuntu-24.04`:

1. it builds xtask, before the join, so no build script runs on the farm's network;
2. it joins the farm's Tailscale network with the run's OIDC token (`tag:ci`; no stored secret);
3. it runs one command, `cargo xtask mac-farm` (crates/xtask/src/mac_farm.rs), which gathers the
   action's inputs, runs it on a farm Mac, and writes its outputs into the checkout;
4. it uploads `pkg/` as `pkg-unsigned-macos-arm64` and `dist/` as `assets-macos-arm64`, each
   refused when empty, as the hosted job does.

The inputs of the action, since a farm Mac has the Command Line Tools and no Rust, and an action
has no network:

- the checkout's tracked files, as they are on disk, and a git directory that names the
  checkout's commit (`.git/HEAD`, the commit's object and one ref), since git tracks no `.git`
  and `tierstore`'s build script asks git for the commit its `--version` names;
- the crates of `Cargo.lock` for every platform (`cargo fetch` on the runner): `cargo metadata`,
  which the SBOM and the licence notice run, reads the manifest of every package of the lock,
  even with `--filter-platform`, so the Mac's crates alone are not enough. The crates are sent as
  their `.crate` files (`registry/cache`) and the index; Cargo unpacks them again on the Mac,
  offline, so the unpacked copies (`registry/src`, four times the size) are not sent;
- the Rust toolchain for `aarch64-apple-darwin`, pinned in crates/xtask/src/mac_farm/toolchain.toml
  by URL and SHA-256 (the release `rust-toolchain.toml` names; a test holds the two equal);
- cargo-cyclonedx for `aarch64-apple-darwin` (`--tool-url`, `--tool-sha256`, `--tool-member`:
  artifacts.yml's pin, which the lint holds equal), in the Cargo home's `bin/`, where `cargo
  cyclonedx` finds it.

The Command is `cargo xtask release macos-assets --version <X.Y.Z> --commit <sha> --scratch
target/macos-assets` (crates/xtask/src/release/macos_assets.rs), with the toolchain's Cargo,
offline, and the Mac's `/usr/bin` on the `PATH` (its linker, `tar`, `codesign`, `pkgbuild`,
`productbuild`, `pkgutil`). An action is one command, so the steps of the hosted job are one
verb: the version, the build, the binary's commit and version, the SBOM and the check that it left
`Cargo.lock` as it was, the licence notice, the package, the binary unpacked from it, the
hostkeeper package and its unpack by hostkeeper's rules, the tap tarball, the code signature of
the unpacked binary, the installer, and its read back. They are the hosted job's commands in the
same order with the same arguments (`$RUNNER_TEMP` is the scratch directory): the workflow lint
holds the two lists equal (crates/xtask/tests/workflows/macos_farm.rs), so a change to one that
is not made to the other is named before it merges. The first step that fails ends the run.

## The outputs

The Command declares `dist` and `pkg` as its `output_paths`, and the farm returns each as an
output directory (a `Tree`). `mac-farm` writes them into the checkout only when the command
exited 0, and fails instead when:

- a path of the result is not a plain relative path, or is neither a declared output nor below
  one;
- a declared output is not in the result (the command did not make it);
- an output is a symlink, or a tree names a directory it lacks or a name that is not one plain
  component;
- a file's bytes, read from the farm's CAS or sent inline, are not its digest (the file is
  removed, not left for the upload);
- something is at an output's path already.

So the files the upload publishes, and that `sign-pkg` and `attest` sign, are exactly the bytes
the action made.

## The token and the signer identity

The job holds `id-token: write`, for the tailnet join, while it runs repository code (xtask, and
the build scripts of its crates). A release's attestations are verified as signed by
`artifacts.yml` (`gh attestation verify --signer-workflow .../artifacts.yml`: the certificate's
`job_workflow_ref`). A token issued in a called workflow names the called file as its
`job_workflow_ref`, so a token this job could ask for names `macos-farm.yml` and cannot make an
attestation that passes as `artifacts.yml`'s; `attest` stays the one job that can. That is why the
job is a workflow of its own and not a job of artifacts.yml. The workflow lint lets
`id-token: write` be held by the calling job and by this job only, each under its exact
condition (a push to `main`; the calling job also needs the variable), and lets artifacts.yml call
this one local workflow by its path.

What the split does not change: with the switch on, the farm is inside the trust of the signed
macOS files. The files `attest` signs are the ones the farm returned, held to the digests of the
farm's own result, so whoever controls the farm's Macs or its action cache (an earlier result of the
same action is used) could have a macOS binary of their making signed and released as this
commit's. The hosted job puts the same trust in GitHub's runner. `sign-pkg` and `check-pkg` still
run on hosted runners, and the hostkeeper package's unpack, the binary's commit and version and its
code signature are checked on the Mac that built it, not again here.

## Failures and limits

- No Mac free: the action waits in the farm's queue, and the log says it is queued. No Mac able to
  run it: the farm refuses the Execute at once, and the job fails naming the refusal.
- The farm cannot finish the job (lost, killed, over its time): the job fails with the farm's
  status and the end of the job's output, if the farm attached it.
- The action's timeout is 40 minutes (`mac-farm`'s default, under the farm's limit); the step's
  `timeout-minutes` (75) also bounds the time in the queue.
- A cut stream is followed with WaitExecution, and executed again when the farm has forgotten the
  operation. A result the farm has cached is used for the same action (the same commit, version
  and inputs), and the log says it was cached.
- `FARM_ADDRESS` unset: `mac-farm` runs nothing, and the uploads of the files it did not make fail
  the job, so a release never goes on without its macOS files.

## What stays on hosted runners

- `sign-pkg` and `check-pkg` (the installer signed with the Developer ID Installer identity and its
  signature checked): signing is not done on the farm.
- `beta.yml`'s `beta-macos-arm64`, the tests of the workspace on macOS: they bind loopback sockets and
  serve NFS on loopback, which a farm Mac's action may not (its sandbox denies every network
  operation), and the tests that need `sudo` skip without it, so on a farm Mac that coverage would
  be lost unseen.
- `release.yml`'s `check-brew` and the macOS leg of `check-install-sh`: they install the released
  files over the network from a clean machine, which is their purpose.

## The check before the Macs are sent a release

A release's macOS build is also tested on a farm Mac before `deploy-mac` of `release.yml` gives the
release to the Macs of the host group `mac-build`. This is not the build above: it is a Buck2 test
(`//crates/tierstore-blackbox:released_macos_arm64`) that `mac-check.yml` runs through komira's
buck2-farm action, from a hosted Linux runner joined to the farm's network, with the release's own
`tierstore` tarball and the tarball of the check program
(`tierstore-mac-check-<commit>-macos-arm64.tar.gz`, a release file `artifacts.yml` builds with the
macOS files, in both of the two paths on this page). `release.yml`'s `check-mac` calls it once
`publish` ran, so the files are on the release at the URLs the test is given; `deploy-mac` waits for
`check-mac` and runs only when it succeeded. docs/ci-and-release.md, "The Mac check", says what is
built, what the arguments are and what the verb refuses. The same workflow, called by
`check-examples` with `check: examples`, runs the examples on a clean install of the release on a
farm Mac and in a bare Linux image (docs/ci-and-release.md, "The examples on a clean install"); the
tarball of the check program also holds its driver, `tierstore-examples-check`, and that test reads
the loopback properties and not the mount properties.

It needs, beside the variables above (`TS_CLIENT_ID`, `TS_AUDIENCE`, `FARM_ADDRESS`, `FARM_INSTANCE`,
`FARM_TLS`; `farm-connect` is given `FARM_LINUX_X86_64_PROPERTIES` as in `farm.yml`, and no Mac
properties, which are `-c` keys of the test), three variables of `key=value` pairs, comma
separated, set at the organisation level beside the other `FARM_*` variables (a workflow reads an
organisation variable and a repository variable alike, as `vars.<NAME>`):

- `FARM_DARWIN_ARM64_PROPERTIES`: the Mac workers' set (`buildrules_re.macos_aarch64_properties`);
- `FARM_MACOS_LOOPBACK_PROPERTIES`: the platform properties that let a Mac job bind and connect
  Unix sockets below its own directory (`buildrules_re.macos_loopback_properties`), which the build
  above does not need and a farm Mac's default sandbox denies (TCP and UDP on 127.0.0.1 every Mac
  job has);
- `FARM_MACOS_MOUNT_PROPERTIES`: the platform properties that let a Mac job mount a file system at
  a directory below its own directory (`buildrules_re.macos_mount_properties`).

Which property asks for each is the farm's, and the farm's own documentation of a Mac action's
platform properties names them. buildrules adds each set to the test's executor beside the workers' set
(its rules/blackbox/README.md, "Loopback and a mount on a Mac"), and the farm's job service places the
job only on a Mac whose agent reports it can give them. Nothing in this repository holds their values.

While either of the two last is unset, `check-mac` fails (an empty property is refused, never passed on
to Buck2), `deploy-mac` is skipped and the build nodes' `deploy` is not held: the run is red, and the
failure is in the issue `RELEASE-RED: tierstore release`, whose text, like the run's summary, says
that the Macs were not sent the release and keep the version they have. Every step of the job has a
time limit of its own (docs/farm.md, "Time limits"), and the workflow lint holds the file, its call
and its pins to `farm.yml`'s (crates/xtask/tests/workflows/mac_check.rs).
