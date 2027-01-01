# CI and releases

## The workflows

| file | when | what |
|---|---|---|
| `ci.yml` | pull request, merge queue (`merge_group`), push to `main` | `lint`: format, cargo-deny (licences, bans, sources), clippy, the workflow lint, and the check that the Buck2 build's generated table (`buildrules.lock.bzl`) records the SHA-256 every `Cargo.toml`, `Cargo.lock` and `rust-toolchain.toml` has and has a unit for every target Cargo has and no other (`crates/xtask/tests/buildrules_table.rs`). `test`: every test under cargo-llvm-cov with branch coverage, and the 99% gate on lines and branches of every crate (`crates/coverage-gate`). |
| `farm.yml` | pull request from a branch of this repository (not Dependabot's), push to `main` | the farm lane, advisory: `buck2 build //:ci //:mojo //:docs`, the workspace through buildrules and the Mojo packages of `src/` through komira's rules, every action on the build farm or from its cache, through komira's buck2-farm action, which runs it again after a run cut or hung on a dead connection to the farm (at most three runs) and refuses it unless the summary line says `local: 0`; every step has its own time limit (docs/farm.md). `//:ci` is every member's rustfmt check, clippy and, but for the members and tests that stay here, its tests; `//:mojo` is every Mojo package, each with its tests. When the build fails, it also runs `buildrules sync` on the farm and offers what that would change as the artifact `sync-patch`, with the commands that apply it in the job's summary. It is not a gate: `ci.yml` is. See [docs/farm.md](farm.md). |
| `advisories.yml` | daily, push to `main` | `cargo deny check advisories`; the result is kept in one issue, and the run is green whatever it finds. |
| `artifacts.yml` | pull request (linux-x86_64 only), push to `main`; by hand | builds `tierstore` (`--features server`) for linux-x86_64, linux-arm64 and macos-arm64, each on a GitHub-hosted runner of its platform, packages it with its SBOM and as a hostkeeper package (and, for the Homebrew tap and apt, as a tap-named tarball and, on Linux, a Debian package and an RPM package), builds the macOS program of the release's black-box test as a tarball of its own (see "The Mac check"), writes the release index of the hostkeeper packages, makes `SHA256SUMS`. A pull request runs on Linux x86_64 alone: for it only the linux-x86_64 job runs, and the sums cover its files. The other platforms are built on a push to `main` and by hand: the linux-arm64 and macos-arm64 jobs build, package, run the binary, unpack the hostkeeper package and, on macOS, check the code signature; they run no test of the workspace (`beta.yml` does, below). `sums` waits for them, so their files are summed, signed and released only when they pass. A push to `main` builds every platform, and a run by hand (`gh workflow run artifacts.yml --ref <branch>`) builds and sums every platform of a branch and signs nothing. On a push to `main` it also builds the macOS installer unsigned and signs it with the Developer ID Installer identity (`sign-pkg`, then `check-pkg`; see "The macOS installer"), and signs (build provenance and SBOM attestations); the checks of what it signed are made by `release.yml`'s `verify`, before anything is tagged. The Linux binaries are linked against glibc 2.28 by `cargo zigbuild`, not against the runner's glibc, and each Linux job fails when the binary asks for a newer `GLIBC_` symbol version (see "The glibc floor of the Linux binaries"). On a push to `main` once the variable `MACOS_PACKAGE_ON_FARM` is `true`, the macOS files are made on a Mac of the build farm instead (`macos-arm64-farm`, which calls `macos-farm.yml`), and the hosted macOS job is skipped. |
| `macos-farm.yml` | called by `artifacts.yml` alone (`workflow_call`) | the macOS job of `artifacts.yml` on a farm Mac: from a hosted Linux runner joined to the farm's network, `cargo xtask mac-farm` runs `cargo xtask release macos-assets` (the hosted job's steps, in order) as one remote action and brings back `dist/` and `pkg/`, which it uploads as the hosted job does. See [docs/mac-farm.md](mac-farm.md). |
| `mac-check.yml` | called by `release.yml` alone (`workflow_call`, inputs `check`, `tag` and `commit`) | a black-box test of the release on the farm, by `check`: `mac`, the test of the release's macOS build on a farm Mac (the Buck2 target `//crates/tierstore-blackbox:released_macos_arm64`, which `deploy-mac` waits for; see [docs/mac-farm.md](mac-farm.md)), or `examples`, the examples of `examples/` on a clean install of the release (`//crates/tierstore-blackbox:examples_linux_x86_64` and `:examples_macos_arm64`, which `promote-check` waits for; see The examples on a clean install), or `linux`, the black-box suite of the release's `.deb` on the farm's Linux workers (the tests of `crates/tierstore-blackbox` that take the release's package, which `deploy` waits for; see "The release's gate" in [crates/tierstore-blackbox/README.md](../crates/tierstore-blackbox/README.md)). Through komira's buck2-farm action it runs the targets with the release's own files, given by their URLs on the published release, their SHA-256 and sizes (`cargo xtask release mac-check-args`), and the farm's Mac worker properties. |
| `release.yml` | when `ci`, `artifacts` or `beta` finishes on a push to `main` (automatic, see Releases); by hand | `plan` decides which commit of `main` is released and as which tag (the newest whose build recorded that version); `verify` and `publish` attach the files that commit's push built and signed to a GitHub release, after checking them again; the release then goes through four stages (see The order of a release): `testing-upload`, `formula` and the `testing-apt-*` jobs publish it to testing, `check-apt`, `check-brew` and `check-install-sh` install it from there, `check-examples` runs the examples on a clean install of it on the farm (`mac-check.yml`), `farm-check`, `farm` and `soak` put it on the lab through hostkeeper when the lab is switched on (`TIERSTORE_LAB_INSTALL`) and configured, and `promote-check` then lets `promote-latest`, `tap` and the `stable-apt-*` jobs make it public. The deploy is not among these stages: `deploy-check`, then `deploy` (host group `all-in-one`), `deploy-linux-build` (host group `linux-build`, after `deploy`) and `deploy-mac` (host group `mac-build`), set the release on the hostkeeper coordinator as soon as the suite `testing` lists it, beside the install checks and the lab, and none of them holds it, but that `deploy` also waits for `check-linux`, the black-box suite of the release's `.deb` on the farm, and sets the build nodes only when it passed (and `deploy-linux-build` runs only once `deploy` succeeded), and `deploy-mac` for `check-mac`, the black-box test of the macOS build on a farm Mac (both `mac-check.yml`), and sets the Macs only when it passed (see The order of a release). Its last job, `red`, keeps the issue `RELEASE-RED: tierstore release` (see RELEASE-RED issues). Builds nothing of tierstore. |
| `beta.yml` | push to `main`; by hand; main's merge queue (`beta-linux-arm64` alone); a pull request skips both jobs | runs every test of the workspace (`cargo test --locked --workspace --features tierstore/s3 --no-fail-fast`) on linux-arm64 (`ubuntu-24.04-arm`, job `beta-linux-arm64`) and macos-arm64 (`macos-15`, job `beta-macos-arm64`; the update hook's launchd steps and the macOS packaging are among the tests). `beta-linux-arm64` is a required check of the merge queue (see Merging into main), so a pull request lands only when it passed on the commit the queue built; a pull request starts the workflow only so that it reports it, as skipped. `beta-macos-arm64` runs after the merge alone, on a push to `main` and by hand: no check of a pull request or of the merge queue runs on macOS, so a macOS failure is first seen in the push run of the commit that merged, where it holds that commit's release and opens the issue below. A release waits for it: the release plan reads `ci.yml`, `artifacts.yml` and the push run of this workflow, so a commit whose run failed is passed over (see Releases); a run by hand is not a push run and counts for nothing. Its last job, `red` (on `main` only), keeps the issue `RELEASE-RED: tierstore beta` (see RELEASE-RED issues). One concurrency group per commit, never cancelled. |
| `hostkeeper-desired.yml` | by hand from `main` only (input `version`) | sets the desired version of tierstore on the hostkeeper coordinator to the published release given, a rollback or a set again, by its apt targets (the testing `.deb` of each Linux platform) for the Linux build nodes (host groups `all-in-one`, then `linux-build`) and by its apt targets plus the signed macOS installer for the Macs (host group `mac-build`), and waits for each fleet to converge on it. No run of `release.yml` starts it: `release.yml` sets each new release itself (the deploy). Skipped while the repository variable `TIERSTORE_SETS_DESIRED` is not `true`. See [Setting the desired version on the hostkeeper coordinator](#setting-the-desired-version-on-the-hostkeeper-coordinator). |

Every workflow is held to the same rules by `crates/xtask/tests/workflows`: every `uses:` is a
40-digit commit SHA with a version comment, `permissions: {}` at the top, no
`pull_request_target`, and `id-token`, `attestations`, `contents` and `issues` written only by the
one job that needs each, under the exact `if:` the lint lists for it (`attestations`, and the
`id-token` of the signing job, only on a push to `main`; the `id-token` of `farm.yml`'s `build`,
the one write scope a pull request's job holds, for the farm's network join alone; and the
`id-token` of `artifacts.yml`'s `macos-arm64-farm` and the job of `macos-farm.yml` it calls, on a
push to `main`, for the same join, in a workflow of its own so that its tokens cannot sign as
`artifacts.yml`; and the `id-token` of `release.yml`'s `check-mac` and `check-examples` and the job
of `mac-check.yml` they call, for the same join).

### Merging into main

A pull request is merged only when every check of its head commit has passed, but `farm.yml`'s
`build`, which is advisory (a farm outage turns it red and holds nothing). `main` can take pull
requests through GitHub's merge queue: a ruleset on `main` with a merge queue rule (squash merges,
up to five pull requests built and merged at once, each group landing only when all of its checks
are green) and a required status checks rule naming `ci.yml`'s `lint` and `test` and `beta.yml`'s
`beta-linux-arm64`, the checks of the GitHub Actions app. The queue builds
each queued pull request merged with the ones ahead of it on a branch of its own
(`gh-readonly-queue/main/...`) and lands it once those three pass on that commit. So the tests of the
workspace on linux-arm64 pass on a commit before it reaches `main`. The tests on macOS
(`beta-macos-arm64`) are no check of the queue: they run after the merge, in the push run of
`beta.yml` on `main`, and a failure there holds the release of that commit until a later commit
passes (see Releases). `ci.yml` and `beta.yml` are the workflows with the
`merge_group` trigger; no other workflow runs for the queue, so the queue builds no release file,
publishes nothing and starts no release (`release.yml` acts on a finished run of a push to `main`
alone, and a queue's branch is never `main`); `beta.yml`'s `red` runs on `main` alone, so a queue
run opens no issue. A queue run of `ci.yml` has a concurrency group of its own, and one of
`beta.yml` the group of its commit, which no other queue run has; neither is cancelled. A queue run
of `beta.yml` is not a push run: the push of the commit the queue landed runs `beta.yml` again, and
the release reads that run. The workflow lint holds this
(`crates/xtask/tests/workflows/merge_queue.rs`): the required workflows and jobs are listed there,
each has the trigger and an unfiltered `pull_request`, no other workflow has the trigger, and each
required job reports under its own name (no `name:` other than its id, no matrix) with no write
scope. `ci.yml`'s run for every event on a hosted Linux x86_64 runner with no `if:` (a skipped
required check counts as passed); `beta.yml`'s runs on linux-arm64, never on a macOS runner, under
exactly `if: ${{ github.event_name != 'pull_request' }}`, so a pull request reports it as skipped
(it runs on Linux x86_64 alone) and a queue run runs it; `beta-macos-arm64` stands beside it only
under exactly `if: ${{ github.event_name == 'push' || github.event_name == 'workflow_dispatch' }}`,
which no pull request and no queue run meets, and `red` only under its condition of `main`
alone. A job added to `ci.yml` or `beta.yml` is refused until it is listed there
and in `.github/rulesets/main.json`, and the file names exactly the jobs listed there. Without the
ruleset, GitHub requires no check by name and a pull request is merged by hand.

The ruleset's text is `.github/rulesets/main.json`, the body GitHub's REST API takes. GitHub does
not read the file: the ruleset is set from it by hand, by a maintainer with admin rights on the
repository, with `gh api --method PUT repos/<owner>/<repo>/rulesets/<id> --input
.github/rulesets/main.json` (`gh api repos/<owner>/<repo>/rulesets` lists the ids), after a pull
request that changes it is merged. The workflow lint holds the file to the queue's table
(`crates/xtask/tests/workflows/ruleset.rs`): it is active on `refs/heads/main`, has the merge queue
rule, and its one required status checks rule names exactly the required jobs of `merge_queue.rs`,
each once, of the GitHub Actions app. A required job the ruleset leaves out is not waited for: the
queue lands a pull request whose run of it failed, and the failure is first seen on `main`, where
it holds the release. A check it names that no queue run reports holds every queued pull request
until the queue gives up. `gh api repos/<owner>/<repo>/rulesets/<id>` shows what is set, to compare
with the file.

Pull requests run on Linux x86_64
alone (`ci.yml`, `farm.yml`, and `artifacts.yml`'s `linux-x86_64`, `version` and `sums` jobs), because those
hosted runners are plentiful; macOS and linux-arm64 are built in
`artifacts.yml` on a push to `main`, and their tests run in `beta.yml` on a push to `main` (linux-arm64's also in the merge queue). The workflow lint fails when a workflow a pull request starts
names another runner without a condition no pull request meets (`if: ${{ github.event_name != 'pull_request' }}`, or for
`beta-macos-arm64` `if: ${{ github.event_name == 'push' || github.event_name == 'workflow_dispatch' }}`). A rule requiring
checks by name must not name `macos-checks`, `macos`, `macos-arm64` or `linux-arm64`: they are
artifacts.yml's builds, which no pull request and no queue run runs; nor `beta-macos-arm64`, which
no queue run runs. `beta.yml`'s `beta-linux-arm64` is the one check of those platforms that the
merge queue requires; no check of the queue or of a pull request runs on macOS.

## The release files

For a commit `<commit>` (the full SHA) and each platform (`linux-x86_64`, `linux-arm64`, `macos-arm64`):

- `tierstore-<commit>-<platform>.tar.gz`: the binary `tierstore` and `THIRD-PARTY-LICENSES.txt`, the
  same bytes on every build of one commit. The notice lists every crate the binary links that is
  not of this repository, with the licence it declares and the text of each licence file in its top directory
  (`LICENSE*`, `LICENCE*`, `COPYING*`, `NOTICE*`, `UNLICENSE*`) and of its declared `license_file`
  (no subdirectory is searched otherwise)
  (`cargo xtask licenses`, from `cargo metadata` of the build's crate, `server` feature and
  target; `package --licenses` puts it in the tarball). Procedural macros (not linked) are left out; a crate that ships no
  licence file is listed with its declared licence and says so; a crate that declares no licence
  fails the build job. A host extracts the binary by its name
  (`tar -xzf <tarball> tierstore`), which the notice does not change;
- `tierstore-<commit>-<platform>.cdx.json`: its CycloneDX SBOM;
- `tierstore-<commit>-<platform>.tar.gz.sigstore.json`: the bundle of the tarball's own provenance
  attestation, for an offline check;
- `tierstore-<version>-<platform>.tar.zst`: the hostkeeper package of the same binary (see "The
  hostkeeper package" below), where `<version>` is what `tierstore --version` prints after the
  name, `X.Y.Z+<12 hex>`;
- `tierstore-<version>-<platform>.tar.zst.sigstore.json`: the bundle of the package's own
  provenance attestation, which hostkeeper verifies the package with, offline;
- `index.json`: the release index of the three hostkeeper packages, hostkeeper's format: for each
  platform its file, size and SHA-256;
- `tierstore-<version>-<target>.tar.gz`, where `<version>` is the release's `X.Y.Z` and `<target>` is
  `macos-arm64`, `linux-aarch64` or `linux-x86_64`: the tarball the Homebrew tap's formula
  downloads (see "The tap tarball, the Debian package and the RPM package" below). It is a copy of the platform's
  commit-named tarball, so it holds the same bytes, and has its own
  `tierstore-<version>-<target>.tar.gz.sigstore.json`;
- `tierstore_<version>_<arch>.deb`, with `<arch>` `amd64` (linux-x86_64) or `arm64` (linux-arm64):
  the Debian package of the binary, and its `.deb.sigstore.json`; there is none for macOS;
- `tierstore-<version>-1.<arch>.rpm`, with `<arch>` `x86_64` (linux-x86_64) or `aarch64`
  (linux-arm64): the RPM package of the binary, and its `.rpm.sigstore.json`; there is none for
  macOS;
- `tierstore-<version>-macos-arm64.pkg`, where `<version>` is the release's `X.Y.Z`: the macOS
  installer hostkeeper's `macos-pkg` installer puts on a Mac (see "The macOS installer" below),
  signed with the Developer ID Installer identity and not notarized, and its
  `.pkg.sigstore.json`; there is none for Linux;
- `tierstore-mac-check-<commit>-macos-arm64.tar.gz`: the program of the release's black-box test on a
  farm Mac (see "The Mac check" below): `tierstore-mac-check/tierstore-mac-check` (mode 0755) and
  `tierstore-mac-check/THIRD-PARTY-LICENSES.txt`, in a directory of its own because the black-box
  runner refuses two packages that ship the same path and the tarball of `tierstore` holds
  `tierstore` at its top. macOS arm64 alone, with no SBOM (a test program no host installs), and its
  own `.tar.gz.sigstore.json`;
- `SHA256SUMS`: the SHA-256 of the tarballs, SBOMs, hostkeeper packages, `index.json`, tap tarballs,
  Debian packages, RPM packages and the macOS installer.

The release assets are what an operator copies into hostkeeper's release channel, as
`tierstore/<version>/index.json` and the packages and bundles beside it.

The signer of every attestation is `.github/workflows/artifacts.yml` on `refs/heads/main`: do not
rename or move that file. Verify a file with:

```
gh attestation verify <file> --repo komira-ai/tierstore \
  --signer-workflow komira-ai/tierstore/.github/workflows/artifacts.yml \
  --source-ref refs/heads/main --source-digest <commit> --deny-self-hosted-runners
```

## Releases

Every push to `main` that changes code and passes `ci.yml`, `artifacts.yml` and `beta.yml` is
released, by itself or in the release of a newer push; nobody runs anything. `release.yml` starts
when a run of `ci`, of `artifacts` or of `beta` on `main` finishes, and it acts only on a run that
succeeded for a push to `main` of this repository (a run of `beta.yml` by hand, on a branch or on
`main`, is not a push and starts nothing). The three workflows finish on every push, so it starts
three times for a commit, and the plan that follows the last of them to finish is the one that
finds the commit ready. The plan job does not plan the commit that run built: it walks the
first-parent history of the tip of `main` down to the highest release tag, newest first, and
releases the newest commit that is ready (its three push runs succeeded and its build recorded
the version of the next tag; see below). A run that finds nothing ready ends green with nothing
to do.

Release actions are made one at a time and none is ever cancelled. Every workflow that tags
or publishes is in one concurrency group, `release-main` for a run that succeeded for a
push to this repository and a group of its own (the run id) for any other run, with
`cancel-in-progress: false`. The condition requires the event to be a push and the head
repository to be this one, because a pull request from a fork's branch named `main` matches the
`branches: [main]` of `workflow_run` and, if it counted, could take the one waiting place and
displace a real release. A newer push waits behind a running release. GitHub keeps only the newest
waiting run, so a push that is replaced while it waits is not released by itself; that loses
nothing, because every plan walks from the tip of `main` and measures from the highest tag, and
the next release carries the skipped commits. A manual run is in a group of its own (publish refuses a tag or a release that exists).

The workflow lint (`crates/xtask/tests/workflows`) finds these workflows by what they do, not by a
list of names: any workflow with `contents: write`, `gh release`, or a `git tag` or tag push must be in the group with `cancel-in-progress: false`, or be listed in
`RELEASE_EXEMPT` with a reason. `artifacts.yml` is the one exempt workflow: it only builds and
attests a commit and never tags, publishes or deploys (signing alone, `id-token` with the attest
actions, does not make a workflow release path). It has a group of its own, one per commit
(`artifacts-<sha>`, or per ref for a pull request, whose newer run replaces its older); a push run
is never cancelled, so a commit that is signed is never left half checked, and the build of one
push does not wait for the release of another.

What holds a release is `ci.yml`, `artifacts.yml` and `beta.yml` (the plan reads the push runs of those three), and the checks of `release.yml` before the tag. `beta.yml`, the tests on linux-arm64 and macos-arm64 (the update hook's launchd steps among them, which are the path the farm Macs take on every update), runs on the same push; a commit whose run failed, was cancelled or timed out is passed over like one built under another version, and the release of the next commit whose beta passed carries its changes. A failure there also opens the issue `RELEASE-RED: tierstore beta` (see RELEASE-RED issues), which tells a person that releases are held until `main` has a commit whose beta passes; re-running the failed jobs of a run that then passes releases it. The release by hand is not held by `beta.yml`: it is the way to release a fix while the slow tests are red (`release plan` reads `beta.yml`; `release manual` and `release locate` do not).

Pushes made before an earlier push has been released all build with the same computed version (the
next number after the tag that exists when they build). Whichever is released first takes it; the
binaries of the others say a version that is no longer the next tag. Each build run records the
version it built under as the name of an artifact, `version-<X.Y.Z>` (`cargo xtask release
version --record`), so the plan knows this before anything is downloaded: it passes such a commit
over with the reason `built as X.Y.Z, not vX.Y.Z+1; a newer commit's release carries it`, and
never plans it again. The next push builds under the new number and is released, and its release
carries the changes of the commits passed over; a re-run of `artifacts.yml` for the newest passed
over commit records the new number and has it released without waiting for a push. A build run
from before the record existed has no `version-` artifact and is passed over the same way.
Since `beta.yml` finishes last, a commit pushed while the beta of the commit before it runs is
built under the same number as that one; when that one is released, the newer commit is passed
over in this way, and its changes go out with the release of the next push (or of the re-run).

The `plan` job (read-only, `cargo xtask release plan`) decides, in this order:

1. The repository variable `RELEASE_FREEZE` is set to anything except empty or `false` (any
   case): no release. This is the stop switch; set it to `true` to hold releases and clear it (or
   set it to `false`) to resume. Any other value, a typo included, also freezes: the switch fails
   closed. A push made while it was set is released with the next one, since a plan measures from
   the highest tag.
2. The highest release tag already covers the tip of `main` (this is how the second of two runs
   for one commit stops): no release.
3. The tag is the patch after the highest `vX.Y.Z` tag (or the `VERSION` file, item 6). The plan
   walks the first-parent history of the tip, newest first, down to the highest tag and at most
   twenty commits, and picks the first commit that is ready: `ci.yml`, `artifacts.yml` and
   `beta.yml` each have a successful push run for it, the `artifacts.yml` run recorded the
   version of the tag (`version-<X.Y.Z>`), and nothing under `.github/` changed between it and
   the tip (see The workflows of the commit released, below). A commit that a merge brought in was never the tip of
   `main` and is not judged. When no commit is ready: no release, and the reason names each commit judged and why
   (a run not finished or failed, no version record, built under another version, or workflows
   that are not the tip's).
4. Everything changed from the highest release tag up to the commit picked is documentation: no
   release. The paths are
   `docs/`, `**/*.md`, `crates/*/docs/` and `crates/*/site/` (the list is `DOCS_PATHS` in
   `crates/xtask/src/release/plan.rs`, and a test holds this list to the code). The site is not
   in the release files, which are the `tierstore` binary and its SBOM. A change of any other
   path, `.github/workflows` included, is released. A renamed file counts under both its old and
   its new path, so moving a source file into `docs/` is a code change.
5. Otherwise the commit picked is released under the tag.
6. To release a minor or major
   version, commit a file `VERSION` at the root holding `X.Y.Z`: when it is above the highest tag
   the next release is that tag. A `VERSION` at or below the highest tag is ignored (the patch
   bump stands), so the file never needs to be kept up to date; one that is not `X.Y.Z` fails the
   plan.

The release notes list the titles of the commits since the previous tag (the first twenty), then
how to verify the files. The `verify` and `publish` jobs are those of the manual release below, run
with the plan's tag and commit.

### The workflows of the commit released

A run of `release.yml` follows the file as the tip of `main` has it (`github.sha`: for a
`workflow_run`, the newest commit of the default branch; for a run by hand, `main`), and so do the
workflows it calls (`mac-check.yml`). Every job after the plan checks out the commit the plan
names and runs that commit's code: its xtask, its Buck2 targets, its examples. When the commit
released is older than the tip and the tip changed a workflow together with the code it calls,
the run would hand the old code arguments only the new code knows: v0.3.265 was released from a
commit before the Linux black-box gate, by a `release.yml` that already ran
`release mac-check-args --check linux`, which that commit's xtask refused, so `check-linux`
failed and the Linux deploy was skipped.

So the plan releases a commit only when its `.github/` is the tip's (GitHub's compare of the
commit with the tip lists no file under `.github/`, under its new or its old name, and is
complete: a list cut at 300 files counts as a change). Then the run's workflows are the ones
committed with that code, and the jobs run the commit's own release, whole. A commit that fails
this is passed over like one built under another version, and the release of a newer commit
carries its changes; the tip itself always passes. The plan job runs the tip's code, the
workflow's own commit: it checks out `github.sha` in both kinds of run. A run by hand refuses a commit whose
`.github/` is not `main`'s, naming the files (`release manual --workflow-commit`). The workflow
lint holds every other job to checking out the commit the plan names (`red`, which also runs when
the plan failed, checks out the workflow's commit), in
`crates/xtask/tests/workflows/checkout.rs`.

### The version the binary reports

A release binary reports exactly its tag: `tierstore --version` prints `tierstore X.Y.Z+<12 hex>`
for the release `vX.Y.Z` of the commit whose first 12 digits follow the `+`, and the build gauge
`tierstore_build_info` carries the same `version` label. The binary reports the version in
`crates/tierstore/Cargo.toml`, and `build.rs` reads no environment variable for it (nor for the
commit, which is git's, `unknown` without it). `artifacts.yml` computes the release version before
it builds (`cargo xtask release version`: the patch after the highest `vX.Y.Z` tag, or the `VERSION`
file when that is higher, the same rule as the plan above), and each build job writes it into the
crate with `cargo xtask release set-version --version X.Y.Z` (strict `X.Y.Z`, or the verb fails): it
rewrites `version` in that manifest and the `tierstore` entry of `Cargo.lock`, so the `--locked`
build accepts it, and the SBOM step must leave the lock file as the verb wrote it. A build that
does not run the verb, a developer's for one, reports the version committed in `Cargo.toml`. The
release plan computes the version again, names the tag with it, and picks a commit whose build
recorded that version (above). The `verify` job
then unpacks the linux-x86_64 tarball it will publish, runs the binary with `--version`
(`cargo xtask release check-binary`) and refuses to go on, so that nothing is tagged or published,
unless the binary says the tag and the commit. The release runner cannot run the linux-arm64 or
the macos-arm64 binary; each is run with `--version` and checked against the same version and
commit (`cargo xtask build-commit --version`) by the job that builds it, on a runner of its own
platform, and a release needs that run of `artifacts.yml` to be green. That build-time check is
the version proof of the macOS binary. The two computations differ when a tag
appears between the build and the plan (another release published in that time); the plan then
passes the commit over by its record, and the next push is built and released under the new number.
`check-binary` still refuses the release if a tag appears between the plan and the check. The names of the
tarballs and SBOMs carry the commit, not the version, and are unchanged; the hostkeeper packages
are named by the version the binary reports, which holds both.

`v0.3.1` predates this: its binary reports `0.3.0+e7fd86844000`, the crate's version at the time.

### The hostkeeper package

`cargo xtask release hostkeeper-package --binary <path> --version <X.Y.Z+12 hex> --min-hostkeeper
<x.y.z> --platform <platform> --out <dir>` assembles the package hostkeeper installs on a host,
`tierstore-<version>-<platform>.tar.zst`, for linux-x86_64, linux-arm64 or macos-arm64, from a built
binary: the manifest and the units of `packaging/hostkeeper/` (its README says what each holds) and
the binary as `bin/tierstore`, byte for byte, so the macOS binary keeps the signature its build
gave it. The verb never runs the binary, so it packages any platform's on any runner, but it
refuses a `--version` that is not what `tierstore --version` prints after the name or that the
binary does not hold. The same inputs give the same bytes. It appends the package's line to
`<out>/SHA256SUMS.<platform>`, beside the tarball's and the SBOM's.

In `artifacts.yml` each build job packages its binary after the tarball, with `--min-hostkeeper
0.1.0`, and unpacks the package with hostkeeper's own unpacker into a scratch directory (`cargo
xtask verify-assets hostkeeper-package`): the archive keeps every rule hostkeeper's unpacker holds
it to, carries no extended attribute (no pax record of one, no AppleDouble `._` entry), is at most
the `max_package_bytes` of hostkeeper's sample daemon config, and its manifest names tierstore, the
version and the platform. The macOS job then checks the code signature of the binary it unpacked
(`codesign --verify --strict`; the linker's ad-hoc signature is enough). Then:

- the `sums` job writes `index.json` (`cargo xtask release hostkeeper-index`) with hostkeeper's
  own writer: schema 1, keys sorted, packages sorted by platform, at most one per platform, the
  same bytes for the same packages. A release's index lists all three platforms, because
  hostkeeper refuses a host whose platform its release lacks (`no_package_for_platform`): on a push
  or a run by hand the job refuses a run without the macOS package. For a pull request, which
  builds linux-x86_64 alone, it checks that package is there and writes no index;
- the `attest` job signs each package as its own subject, as it does each tarball, and names the
  bundle `<package>.sigstore.json`; the provenance of the sums covers the packages and the index;
- `release.yml`'s `verify` and `publish` make the index again from the
  packages, which must give the bytes the sums list, verifies each package's bundle offline as it
  does each tarball's, and takes each package as a host does (`cargo xtask verify-assets
  hostkeeper-index`): the index is read with hostkeeper's strict reader, lists a package for every
  platform, each with the size and SHA-256 of its file, and each unpacks as above.

A commit built before the hostkeeper packages were added has none, and `release check` refuses to
release it.

### The tap tarball, the Debian package and the RPM package

The tap and apt channels take their files from the release; their uploads are not in
`artifacts.yml`. The names are fixed by the channels: the tap's guard accepts a formula whose urls
are `tierstore-<version>-<target>.tar.gz` of the release `v<version>` for `macos-arm64`,
`linux-aarch64` and `linux-x86_64`, and the formula installs the file `tierstore` at the top of the
archive.

- `cargo xtask release tap-tarball <dir> --commit <sha> --version <X.Y.Z> --platform <platform>`
  copies `<dir>/tierstore-<commit>-<platform>.tar.gz` to `tierstore-<version>-<target>.tar.gz`,
  refusing a source whose first entry is not the regular file `tierstore`, and appends the copy's
  line to `<dir>/SHA256SUMS.<platform>`. The copy has the same bytes, so the binary (and the
  licence notice beside it) is the commit-named tarball's, byte for byte; the SBOM attestation of
  that digest covers it. Each build job runs it after the hostkeeper package, the macOS job too.
- `cargo xtask release check-glibc <binary> --max <major>.<minor>` reads the `.gnu.version_r`
  section of a 64-bit little-endian ELF file (it runs nothing, so it checks any platform's binary)
  and fails when the binary needs a `GLIBC_<x>.<y>` symbol version above `--max`, naming each
  version; `GLIBC_PRIVATE` and other libraries' versions (`GCC_3.0`) are not counted. Each Linux
  build job runs it on the binary it built, with the floor of the packages (see "The glibc floor of
  the Linux binaries").
- `cargo xtask release deb --binary <path> --version <X.Y.Z> --platform <platform> --licenses
  <file> --out <dir>` writes `tierstore_<version>_<arch>.deb` for a Linux platform and its line in
  `<out>/SHA256SUMS.<platform>`. The package is an `ar` archive of `debian-binary`,
  `control.tar.gz` and `data.tar.gz`, the same bytes for the same inputs (every owner `root`, every
  time 2026-09-01, sorted entries, no gzip file name). It installs
  `/usr/libexec/tierstore/tierstore` (0755),
  `/usr/lib/systemd/system/system-tierstore.slice.d/10-resources.conf` (from
  `packaging/system-tierstore.slice.d/`: `CPUWeight=1000` for the slice of the template's
  instances, and its memory floor, `MemoryMin=` twice the template's), `/usr/lib/systemd/system/tierstore@.service` (from
  `packaging/tierstore@.service`, the a/b slot template of the update hook: the instances
  `tierstore@a` and `tierstore@b` have no start condition (a start's turn leaves one serving) and
  check the configuration file with `--check-config` before they serve, and it
  has `StateDirectory=tierstore` and `[Install] WantedBy=multi-user.target`, wants and starts
  after `tierstore-guard.service`, requires and starts after `tierstore-cache-volume.service`, and
  starts before `js-agent-crun.service`), `/usr/lib/systemd/system/tierstore-cache-volume.service`
  (from `packaging/tierstore-cache-volume.service`: a oneshot run as root that makes or takes the
  file system of `[local_cache.volume]` and the cache directory on it, and is skipped on a host
  without `/etc/tierstore/config.toml`), `/usr/lib/systemd/system/tierstore-guard.service` (from
  `packaging/tierstore-guard.service`: a oneshot that loads `/etc/tierstore/guard.nft`, which a
  separate package places, and is skipped on a host without that file),
  `/usr/lib/sysusers.d/tierstore.conf` (from `packaging/`), the example
  `/usr/share/doc/tierstore/examples/config.toml` (from `packaging/config.toml`, which nothing
  reads), and `/usr/share/doc/tierstore/copyright` (the repository's `LICENSE`) and
  `THIRD-PARTY-LICENSES.txt`. No file is in `/etc` and there is no conffile: the instances read the
  host's `/etc/tierstore/config.toml`, which the package never writes. It depends on `systemd` and
  `libc6 (>= 2.28)`. Its `postinst` (on `configure` only) runs `systemd-sysusers`; only when nothing
  is at `/etc/tierstore` and the group `tierstore` exists does it make `/etc/tierstore` (0750, group
  `tierstore`), and it leaves an existing directory and its files as they are; it removes each
  file of `HAND_FILES` (`crates/xtask/src/release/deb/takeover.rs`) in `/etc/systemd/system` that
  holds exactly the text a hand step once wrote there, and leaves any other file at those paths,
  naming its SHA-256 digest in its output, without failing; then it runs
  `systemctl daemon-reload` when systemd runs. Its `postrm` (`remove` and `purge`) runs only the
  `daemon-reload`. The scripts take their paths below `$DPKG_ROOT`. It never starts or enables an
  instance and writes no marker, so a fresh install with no configuration starts no server.
  Removing the package leaves the account and `/etc/tierstore`, which holds the keys. The build job then has `dpkg-deb --info` and `dpkg-deb --contents` read the file.
- `cargo xtask release deb-runnable --dir <dir> --version <X.Y.Z> --platform <platform> --licenses
  <file> --out <dir>` writes the same package, with the same name, control fields and maintainer
  scripts, around a program that runs from a directory of its own (komira's `mojo_binary`
  `[runnable]`: the binary `tierstore` and `lib/`, the runtime libraries its run path
  `$ORIGIN/lib` loads) in place of one binary: every file of the directory at its path below
  `/usr/lib/tierstore/`, and links to the binary at `/usr/libexec/tierstore/tierstore` and
  `/usr/bin/tierstore`. It depends on `libc6 (>=` the highest `GLIBC_` version an ELF file of the
  directory needs, never below the floor`)`. A link or device in the directory is refused. No
  workflow runs it: the black-box package of the Mojo program, `//crates/tierstore-blackbox:tierstore_mojo_deb`,
  is built with it.
- `cargo xtask release rpm --binary <path> --version <X.Y.Z> --platform <platform> --licenses
  <file> --out <dir>` writes `tierstore-<version>-1.<arch>.rpm` (`x86_64` or `aarch64`) and its line
  in `<out>/SHA256SUMS.<platform>`. It has the files of the Debian package at the same paths and
  modes, every owner `root`, with one difference the RPM conventions ask for: the licence is the
  `%license` file `/usr/share/licenses/tierstore/LICENSE`. It has no `%config` file. The package requires `systemd` and `glibc >= 2.28`. Its `%post` (every install and upgrade)
  does what the `postinst` does but for the removal of the hand-placed files, each step only where its tool or the `tierstore` group is there,
  so a container without systemd installs; its `%postun` runs `systemctl daemon-reload` when the
  last version is removed. Nothing starts or enables an instance, and removing the package leaves the
  account and `/etc/tierstore`. The file is the same bytes for the same inputs (build time and file
  times 2026-09-01, build host `localhost`, gzip level 9, no signature: the signature header holds
  the digests only). It is built with the `rpm` crate, without its signing and compression
  features. The build job then has `cargo xtask release rpm-info <file>` read it back: the digests,
  the payload, and the header and file list `rpm -qip` and `rpm -qlv` would print (the runner has
  no `rpm`). Nothing yet installs the package with `dnf`.

In `artifacts.yml` the `attest` job signs each of these files as its own subject and names its bundle
`<file>.sigstore.json`, with the version of the `version` job. `release check` (which runs on a
push, never on a pull request) requires the three tap tarballs, the macOS one included as it
requires the macOS hostkeeper package, and the two Debian packages and the two RPM packages, each
with its bundle; `verify-assets attestations` verifies a Debian or an RPM package for provenance
and its bundle, as it does a hostkeeper package; and the release attaches them all. A pull request builds the linux-x86_64 ones and
sums them; the tap tarball of macOS is made by the macOS job, which `artifacts.yml` runs on a push
and by hand.

### The macOS installer package

A Mac installs tierstore through hostkeeper's `macos-pkg` installer, which takes a signed `.pkg`
(hostkeeper's `docs/design/packages-repositories.md`, section 4.7). The release machinery builds it
from the macOS binary with three verbs; `pkgbuild`, `productbuild` and `pkgutil` exist on macOS
only, so they run on the macOS runner, and every verb reaches them through one port that the tests
fake.

- `cargo xtask release macos-pkg --version <X.Y.Z> --binary <path> --stage <dir> --out <dir>` writes
  `<out>/tierstore-<X.Y.Z>-macos-arm64.pkg`, unsigned: a distribution pkg of one component
  (`pkgbuild`, identifier `com.komira.tierstore`, version `<X.Y.Z>`, install location `/`, ownership
  `recommended`, with a scripts directory that holds the one script `postinstall`) wrapped by
  `productbuild`. `--stage` must not exist; the
  payload is laid out in it first. The payload is exactly the binary
  `/Library/Application Support/tierstore/bin/tierstore` (0755, the given binary's bytes, so it keeps
  its code signature), and the job `/Library/LaunchDaemons/tierstore.plist` (0644,
  `packaging/macos-pkg/tierstore.plist`), with
  the directories above them (0755), everything `root:wheel`. The `postinstall`
  (`packaging/macos-pkg/postinstall`, 0755) makes the account `_tierstore`, the directories under
  `/usr/local/tierstore` (with `run/fs`) and the mount point `/private/var/tierstore/fs` (left as it
  is while it is mounted: an upgrade runs with the file service's read-only mount on it), and starts
  nothing: hostkeeper's hook (`tierstore update-hook`) bootstraps the jobs. The plist is the one of
  `packaging/hostkeeper/units` (`tierstore.plist`) but for how the program starts (the archive plist
  puts the copy of the binary in place as root and executes it as `_tierstore`, with no `UserName`; this
  one runs its own binary as `_tierstore`), and
  `crates/tierstore/tests/packaging_macos.rs` holds the pair together. The file system of a Mac is the
  `fs` interface of the one process, so the package ships no job for it. hostkeeper's activate of
  it on a Mac that has the earlier `tierstore-fs.plist` removes that file (activate deletes the files
  the old version shipped and the new one does not); the package itself removes nothing.
- `cargo xtask release check-macos-pkg <dir> --version <X.Y.Z> --binary <path>` reads the directory
  `pkgutil --expand` made of the pkg and refuses anything but what the builder writes: the
  `Distribution` names the one component with no installer script, installation check or volume
  check; `PackageInfo` names the identifier, the version, the location `/` and the `postinstall`,
  and no other script and no bundle; the component holds `Bom`, `PackageInfo`, `Payload` and
  `Scripts`, which holds the `postinstall` alone (0755, its bytes); the payload
  holds exactly the entries above, with their modes and bytes, each owned by root, group wheel or
  admin (so nothing is group or other writable, set-id or sticky); the plist's label is its file's
  name (`tierstore`) and its program is a file of the payload. Every deviation is listed.
- `cargo xtask release check-pkg-signature <pkg> --identity "Developer ID Installer: <name> (<team>)"`
  runs `pkgutil --check-signature` and refuses the pkg unless the signature is trusted, carries a
  trusted timestamp, and its certificate chain is exactly the identity, Apple's Developer ID
  Certification Authority and Apple Root CA. An identity that is not a Developer ID Installer one is
  refused before `pkgutil` runs.

`xtask::release::macos_pkg::manifest_json(min_hostkeeper)` is the hostkeeper manifest of the pkg, in
the proto3 JSON of hostkeeper's release proto, as `release desired-apt` writes the apt entry's: the
package `com.komira.tierstore`, the run label `tierstore`, the hook `/Library/Application
Support/tierstore/bin/tierstore update-hook` with the boot step `restore` and the bounds and deadlines
of `packaging/hostkeeper/manifest.toml.in`, the params `config_file`
(`/usr/local/tierstore/etc/tierstore.toml`), `service_manager` `launchd` and `launchd_label`
`tierstore`, no `fs_launchd_label` (the hook still reads it for the config hook's switch back to two processes), and the health URL `http://127.0.0.1:9300/readyz`. How a Mac gets the package and the
file it needs is in `packaging/macos/README.md`.

### The order of a release

After `publish`, a release goes through four stages, in this order, and the same bytes go through
all of them: nothing is rebuilt and nothing is uploaded again (`docs/design/distribution.md`,
section 5). Nobody approves a step.

1. **Testing.** `testing-upload` puts `releases/<version>/` on tierstore.dev (the three tap
   tarballs, the two Debian packages, their bundles and a `SHA256SUMS` of exactly these, once each,
   write-once) and does **not** write `releases/latest.json` (`cargo xtask channels upload
   --no-latest`). The `testing-apt-*` jobs put the Debian packages in the pool and list them in the
   apt suite `testing` (see The apt repository), and the `testing-rpm-*` jobs put the signed RPM
   packages in the pool and list them in the rpm tree's suite `testing` (see The rpm repository).
   `formula` renders `Formula/tierstore.rb` from the
   verified `SHA256SUMS` and keeps it as the artifact `formula`; it opens no pull request.
2. **Install checks**, on GitHub-hosted runners, at release time only. Each is skipped when nothing
   was published for it to read, and a failure stops the release before anything public changes:
   - `check-apt` (amd64 on `ubuntu-24.04`, arm64 on `ubuntu-24.04-arm`) runs `xtask` in a clean
     `ubuntu@sha256:...` container, adds `packages.komira.ai` with the published keyring and the
     suite `testing` (a deb822 source with `Signed-By`), and installs `tierstore=<version>`. Before
     it adds the repository it runs `apt-get update` and `apt-get dist-upgrade` on the image, which
     the digest pin leaves older than the archive, and then installs `ca-certificates` and `curl`.
     Both updates run with `--error-on=any`, so an index apt could not fetch fails the check with
     the URL apt names (plain `apt-get update` warns and exits 0).
     Just before the install of `tierstore` it removes the image's dpkg drop-in
     `/etc/dpkg/dpkg.cfg.d/excludes`: the image is minimized, and the drop-in leaves out
     `/usr/share/doc` and with it the example, where a standard Ubuntu install has no such file. It
     then checks that `tierstore --version` prints the release, the unit template, the `sysusers.d` entry and the
     example exist, `/etc/tierstore` is a directory of mode 0750 with no `config.toml`,
     `/var/lib/tierstore` holds nothing (no start marker), and no instance is enabled or running
     (`cargo xtask channels check-apt`).
   - `check-rpm` (x86_64 on `ubuntu-24.04`, aarch64 on `ubuntu-24.04-arm`; the current Fedora,
     AlmaLinux 9 and Amazon Linux 2023, each a clean container pinned by digest) starts the
     container and runs `cargo xtask channels check-rpm` on the runner against it (`docker exec`:
     the runner's binary needs a newer C library than these systems have). In the container it
     writes a repository file for the suite `testing` (`gpgcheck=1` and `repo_gpgcheck=1`, the
     archive key at `packages.komira.ai/apt/komira-archive-keyring.asc`), installs
     `tierstore-<version>` with `dnf`, and checks that `rpm -K` of the package from the pool says
     its digests and signatures are OK, that `tierstore --version` prints the release
     (`/usr/libexec/tierstore/tierstore`), that the unit template, the `sysusers.d` entry and the example
     exist, that `rpm -qc` lists no file, that `/etc/tierstore` is a directory of mode 0750 with no
     `config.toml`, that `/var/lib/tierstore` holds nothing, and that no instance is enabled.
   - `check-brew` (`macos-15`) installs the rendered formula from a local tap and runs the binary
     (`cargo xtask channels check-brew`).
   - `check-install-sh` (`ubuntu-24.04` and `macos-15`) runs `install.sh` from tierstore.dev with
     `--version <version>` and runs the binary (`cargo xtask channels check-install-sh`).
   - `check-examples` is the one check of this stage that runs on the farm and not on a hosted
     runner: it calls `mac-check.yml` with `check: examples`, which runs the examples of
     `examples/` against the release's published files installed on a clean Linux and a clean Mac
     (see The examples on a clean install). It runs after `publish`, and a failing example ends
     it red, so `promote-check` refuses the release.
   **The deploy** does not wait for the stages below. As soon as the suite `testing` lists the
   release (the plan and the three `testing-apt-write` attempts are done), `deploy-check` runs
   `cargo xtask release desired --skip-superseded --min-hostkeeper 0.1.225` with the macOS
   installer, and `deploy` (host group `all-in-one`), `deploy-linux-build` (host group
   `linux-build`, the Linux build servers, which run every Linux job) and `deploy-mac` (host group
   `mac-build`) call hostkeeper's `set-desired.yml` at the same pin, audience and inputs as
   `hostkeeper-desired.yml`, waiting for the fleet to converge (see Setting the desired version on
   the hostkeeper coordinator). The deploy runs beside the install checks, the lab and the
   promotion, and none of them holds it. Two black-box tests on the farm (`mac-check.yml`) each hold
   one part of it: `deploy`, which sends the build nodes the release, also needs `check-linux`,
   which runs the black-box suite of the release's `.deb` on the farm's Linux workers (see "The
   release's gate" in `crates/tierstore-blackbox/README.md`), and runs only when `check-linux`
   succeeded; and `deploy-mac` also needs `check-mac`, which runs the black-box test of the
   release's macOS build on a farm Mac (see "The Mac check"), and runs only when `check-mac`
   succeeded. `deploy-linux-build` needs `deploy` and runs only when `deploy` succeeded, so
   `check-linux` holds it too. So a failed, cancelled or skipped test sends its hosts nothing;
   `deploy` and `deploy-mac` do not wait for each other's test, nothing else waits for either, and
   `red` reports a failed test. It runs only when `TIERSTORE_SETS_DESIRED` is `true`. A release
   older than the newest one published is not set (`--skip-superseded`: `set` is false), so a run
   that is late never moves the fleet back. The fleet may therefore be on a release that a later
   stage then fails: that is not undone, and the failure is reported by the issue `RELEASE-RED:
   tierstore release` (see RELEASE-RED issues); the fix is a new release.
3. **The lab**, through hostkeeper. `farm-check` holds the gate. The stage runs only when the
   repository variable `TIERSTORE_LAB_INSTALL` is exactly `true`, whatever the hostkeeper variables
   are (the deploy reads the same coordinator variables, and the hand-off here waits
   for hostkeeper's apt installer): otherwise `farm-check` ends green with a notice naming
   `TIERSTORE_LAB_INSTALL`, `farm` and `soak` are skipped, and `promote-check` is told the lab is
   not enabled, so **the stage is skipped and does not hold the release**. With the switch `true`
   and neither repository variable
   `HOSTKEEPER_COORDINATOR_URL` nor `HOSTKEEPER_COORDINATOR_CA` set it ends green with a notice,
   and the stage is skipped the same way. With the switch `true` and one
   of them set it ends red. With both set it runs `cargo xtask release desired --macos-pkg`, the
   command of the deploy's `deploy-check`, which reads
   the suite `testing` as a client reads it, holds the entry of each `.deb` to the digest of the
   release's `SHA256SUMS`, and hands on the package version and the `targets` the deploy sets (the
   coordinator refuses a version set again with other targets, `release_exists`): the Macs'
   `macos-pkg` entry (below) and, of hostkeeper's apt
   installer, for `linux-x86_64` and `linux-arm64` one entry that names the host's repository
   entry `komira-testing`, the package version and the `.deb`'s digest as the pin (no release
   index and no package digest: tierstore ships no archive, and a host that does not announce
   `apt` is ordered nothing). Every entry names the update hook as its command (`/usr/libexec/tierstore/tierstore update-hook`,
   `boot = restore`), runs `tierstore@a.service` and `tierstore@b.service`, passes the params
   `config_file` (`/etc/tierstore/config.toml`) and `service_manager` (`systemd`), and carries
   `minHostkeeper` 0.1.225, the first hostkeeper release whose daemon runs the hook command of an
   apt entry; hosts need a daemon of that release or later, and the coordinator's allow-list entry
   must name the `job_workflow_ref` of the pin below before the switch is turned on
   (`release.yml` passes `--min-hostkeeper 0.1.225`)
   (`docs/design/distribution.md`, section 5.3, "The apt target"). The tailnet's three
   variables (`HOSTKEEPER_TAILNET_CLIENT_ID`, `HOSTKEEPER_TAILNET_AUDIENCE`,
   `HOSTKEEPER_TAILNET_COORDINATOR`) are all set or none: all makes `farm` join the tailnet, some is
   red. `farm` calls hostkeeper's `set-desired.yml` (a pin of its own, not the one of
   the deploy and `hostkeeper-desired.yml`; v0.1.225 (commit `2c684190fbe5b6cfb11f42573e044edb334f27aa`), and its
   `tailnet_tag` is the variable `HOSTKEEPER_TAILNET_TAG`, as in the deploy) for the
   service `tierstore`, with the audience
   `tierstore-hostkeeper-release`, and waits for the coordinator to report every lab host on the
   version, reading every 10 seconds, at most `FARM_MAX_POLLS` times (default 360). It is the only
   job here with `id-token: write` for the coordinator, and needs an allow-list entry like the
   one for the deploy, with the event `workflow_run` and that audience. `soak` waits
   `FARM_SOAK_HOURS` (a repository variable; empty is 0, which ends at once; at most 5) after
   `farm` converged, failing at the first read that is not healthy (`cargo xtask channels soak`).
   Only 0 works today: hostkeeper's CI client has no call that only reads, so a larger value fails
   the job at once. Leave it at 0. When the lab is configured it must converge (and soak), or
   nothing public follows.
4. **Promotion.** `promote-check` (`cargo xtask channels decide`) reads the results of the jobs
   above: a failed or cancelled stage, or a lab that is configured and did not converge, ends it
   red and the jobs after it are skipped. Otherwise `promote-latest` replaces
   `releases/latest.json` (`cargo xtask channels latest`: it first reads every file of
   `releases/<version>/` back from the bucket and holds it to the release's `SHA256SUMS`),
   `tap` opens the pull request in the Homebrew tap from the artifact `formula`, and the
   `stable-apt-*` and `stable-rpm-*` jobs list the entries of the release in the suite `stable` (see
   The apt repository and The rpm repository).

A failed job leaves the release a GitHub release in testing and no more. Re-run the failed jobs of
the run: every write is write-once or idempotent, and `promote-check` reads the results again, so
the run resumes where it stopped.

### The public channels: tierstore.dev and the Homebrew tap

`testing-upload`, `promote-latest` and `tap` are the jobs of the stages above that write to
tierstore.dev and the tap. Each starts with `cargo xtask channels gate`, which is given the job's
settings and writes `enabled=true` or `enabled=false`, and every later step runs only when it said
`true`. None of the settings set: the job ends green with a notice and writes nothing (merging the
workflow changes no release). All set: it runs. Some set: it ends red naming the missing ones.
`promote-latest` is also off when `testing-upload` was.

| job | environment | settings | does |
|---|---|---|---|
| `testing-upload` | `prod-releases-tierstore` | variables `TIERSTORE_RELEASES_BUCKET`, `TIERSTORE_RELEASES_ROLE_ARN`; optional `TIERSTORE_RELEASES_DISTRIBUTION_ID` | assumes the role by OIDC and puts `releases/<version>/` once each; never `latest.json` |
| `promote-latest` | `prod-releases-tierstore` | the same | assumes the same role, reads `releases/<version>/` back, and replaces `releases/latest.json` |
| `tap` | `release` | variable `RELEASE_BOT_APP_ID`, secret `RELEASE_BOT_PRIVATE_KEY` | opens the pull request `bump/tierstore-v<version>` in `<owner>/homebrew-tap` as the release bot, from the artifact `formula` |

- `cargo xtask channels upload` puts each file with one `aws s3api put-object --if-none-match '*'`,
  the only kind of upload the role allows. A file that exists answers `412`; the stored file is then
  read back and the answer is a success only if its digest is the local file's, so a re-run passes
  and a different file at a version's key fails and is never written over. Without `--no-latest` it
  also writes `latest.json`; the release does not use that.
- `cargo xtask channels latest` writes
  `latest.json` (`{"version", "tag", "commit", "files": {name: {"sha256", "size"}}}`) with
  `--if-match` on the ETag that was read, only when its version is lower than the release's, so a
  late or re-run older release writes nothing; with a distribution id given, `/releases/latest.json`
  is then invalidated.
- `cargo xtask channels formula` writes the formula the tap's guard accepts, line for line, with each
  `sha256` from the release's `SHA256SUMS` and nothing hashed or downloaded; a sums file that lacks
  one of the three tarballs or lists one twice is refused.
- `cargo xtask channels tap` uses the GitHub API only: a branch at the tap's tip, one commit of the
  file, the pull request, and auto-merge (squash) when the tap allows it. It refuses a tap that is
  ahead of the release, does nothing when the tap is at the release or a pull request for it is
  open, and closes older open bump pull requests. The bot's token (the app's installation for the
  tap repository alone) is minted in the second to last step and read by the last one only.

The design is `docs/design/distribution.md`; the workflow lint (`crates/xtask/tests/workflows`)
holds the shape of these jobs.

### The apt repository

After `publish`, `release.yml` also puts the two Debian packages in `packages.komira.ai`, the apt
repository the organisation's products share, in three jobs that never share a secret: no job
holds both the signing key and the cloud role. The release is listed in the suite `testing`
(`apt/dists/testing/`, every verb takes `--suite testing`); the suite `stable`, the one users
install from, is written only by the promotion of the same entries after the install checks
(`cargo xtask channels apt promote`, then `apt write --suite stable --no-pool`: the index only,
the pool holds the packages already). Both suites list the files of one pool.

| job | environment | settings | does |
|---|---|---|---|
| `testing-apt-read` | `apt-publish` | variables `APT_PUBLISH_ROLE_ARN`, `APT_BUCKET`, `APT_DISTRIBUTION_ID`, `APT_HOSTNAME` | assumes the role by OIDC and reads the current index and the ETag of each of its objects from S3 (`cargo xtask channels apt read`) |
| `testing-apt-index` | `apt-signing` | variable `APT_GPG_FINGERPRINT`, secrets `APT_GPG_PRIVATE_KEY`, `APT_GPG_PASSPHRASE` | merges `tierstore_<version>_{amd64,arm64}.deb` into that index, keeping every other product's entries (`apt index`), and signs `InRelease` and `Release.gpg` (`apt sign`); no cloud role |
| `testing-apt-write` | `apt-publish` | as the read job | uploads the packages once each, then the index with `If-Match` on the ETags that were read, then invalidates `/apt/dists/*` (`apt write`) |
| `stable-apt-read` | `apt-publish` | as the read job | after `promote-check`: reads the index of `testing` and of `stable` with the ETag of each object |
| `stable-apt-index` | `apt-signing` | as the index job | lists the entries of this release that `testing` holds in the index of `stable`, held to the digests of `SHA256SUMS` and keeping every other product's entries (`apt promote`), and signs it |
| `stable-apt-write` | `apt-publish` | as the read job | writes the index of `stable` with `If-Match` on the ETags that were read and invalidates `/apt/dists/*`; no package (`apt write --suite stable --no-pool`) |

A job without its settings ends green with a notice and writes nothing; the index and write jobs
are also off when the read job was (`channels gate --require`). The index is the one object other
products' releases write too. When the write finds it changed in between (`412`), it reports
`conflict=true` and ends green, and the jobs with the suffix `-2` read, merge, sign and write
again; the write of the third attempt (`-3`) fails instead of asking for a fourth. The `stable-apt-*` jobs have the same attempts. `apt promote` refuses a version `testing` does not list, a digest that is not the one in `SHA256SUMS`, and a `stable` that lists a newer version or this version with other bytes. A package that
is in the pool already passes only with the same bytes. A version older than the newest listed is
refused. A release whose apt jobs all failed is still a release: re-run the failed jobs.

### The rpm repository

The same repository (`packages.komira.ai`, the bucket and the distribution of the apt jobs) also
serves a dnf/yum/zypper tree under `rpm/` (`infra/apt_repo` in komira-internal, whose pull request
1638 adds it): `rpm/pool/tierstore/<package>.rpm` written once and shared by both suites and both
architectures, and for each suite and architecture `rpm/<suite>/<arch>/repodata/` with
`repomd.xml`, its detached signature `repomd.xml.asc`, and the `primary`, `filelists` and `other`
files it lists (gzip, named by their digest, written once). Users put `rpm/komira.repo` (which that
repository's held script uploads) in `/etc/yum.repos.d/`: the suite `stable` enabled, `testing`
disabled, `gpgcheck=1` and `repo_gpgcheck=1`, and the key the apt tree uses. Only `repomd.xml` and
`repomd.xml.asc` are ever replaced, each with `If-Match` on the ETag that was read.

The nine jobs of each suite are the apt jobs' three (read, index, write) in three attempts, in the
same environments, with the same settings and the same key, and the same rule that no job holds
both the key and the cloud role. They do nothing, and end green with a notice, until the repository
variable `RPM_REPO_READY` is `true`: set it once the rpm tree is deployed in komira-internal, so a
release before that does not fail on `AccessDenied` (the first read of the suite `testing` is given
it with `channels gate --require`, and the other jobs follow it).

| job | environment | does |
|---|---|---|
| `testing-rpm-read` | `apt-publish` | reads `repomd.xml` and `repomd.xml.asc` of each architecture with their ETags, and the files `repomd.xml` lists, from S3 (`cargo xtask channels rpm repo read --suite testing`) |
| `testing-rpm-index` | `apt-signing` | signs each `.rpm` (`channels rpm sign`: the signature header only, with the signing subkey, at the commit's time), merges the signed packages into that `repodata`, keeping every other product's packages (`rpm repo index`), and signs `repomd.xml` (`rpm repo sign`); no cloud role |
| `testing-rpm-write` | `apt-publish` | checks the signed packages (`rpm check-signed`: with the signature taken out each is the package `SHA256SUMS` lists), uploads them once each, then the `repodata` with `If-Match` on the ETags that were read, then invalidates `/rpm/testing/<arch>/repodata/*` (`rpm repo write`) |
| `stable-rpm-read`, `stable-rpm-index`, `stable-rpm-write` | as above | after `promote-check`: read both suites; sign the packages again (the same key and time give the same bytes) and promote the entries `testing` lists (`rpm promote`), held to `SHA256SUMS` and to the digests of the signed packages; sign `repomd.xml`; write the `repodata` of `stable` with `If-Match`; no package (`rpm repo write --suite stable --no-pool`) |

A package is signed with the signing subkey in its signature header and nowhere else, so the
unsigned package that the build attested and `SHA256SUMS` lists is the signed package with that one
entry taken out. The signature is made with `gpg` (the loopback pinentry, key and passphrase
files, as `apt sign`), SHA-256, over the main header, at `--signed-at` (the job passes the commit's
time, frozen with `--faked-system-time`), and is deterministic for an RSA or EdDSA key, so a re-run
and the promotion give the same bytes. When the fingerprint variable lists several keys (a
rotation), the first signs the packages and `repomd.xml.asc` has a signature of each. The publish
role may not read the pool, so a package that is there already (`412` on `If-None-Match`) is
compared by fetching it from the public host. The `check-rpm` job above installs the testing suite
before anything is promoted.

### RELEASE-RED issues

Two issues record a run that went wrong after it could no longer be stopped; each is kept by
`cargo xtask release red`, in the last job of its workflow (`red`), and holds one open issue at a
time.

- `RELEASE-RED: tierstore release`, from `release.yml` (`--stage release`). The job runs after
  every other job of the run, on `main`, when the plan failed or a release was made. A failed,
  cancelled or timed-out job opens the issue, or comments on the one that is open, naming those
  jobs. A run that released and had no failed job comments on the issue and closes it. When
  the red job is the Mac check (`check-mac / check`), `red` also appends a section "The Macs were
  not sent this release" to the run's summary (`--summary "$GITHUB_STEP_SUMMARY"`), ends the
  issue's text with the same line (the release was not set for the Mac host group, which keeps
  the version it has; the Linux deploy does not wait for it), and prints it in its log.
- `RELEASE-RED: tierstore beta`, from `beta.yml` (`--stage beta`). A failed, cancelled or
  timed-out test job (linux-arm64, macos-arm64) opens the issue or comments on the open one,
  naming the jobs. A run in which both test jobs passed comments on it and closes it.

The release issue holds nothing: the release's deploy has already happened when a later job
fails. The beta issue means the commit it names is held: the plan passes over a commit whose
beta failed. Both are fixed forward: a change to `main` that makes the
tests or the stage pass, released as the next version. Nothing is rolled back by the issue; to put
an earlier version on the fleet, run `hostkeeper-desired.yml` by hand.

### Releasing by hand

Run the `release` workflow from `main` ("Run workflow"), giving the tag (`vX.Y.Z`), the full SHA
of a commit on `main`, and optionally a paragraph for the notes. The plan does not apply (it is
neither held by `RELEASE_FREEZE` nor limited to code changes), but the commit's `.github/` must be
`main`'s (see The workflows of the commit released); the rest is the same. The `verify`
job refuses a commit that is not on `main`, that lacks a successful push run of `artifacts.yml`
and of `ci.yml`, or whose files or attestations do not check. It does not ask for `beta.yml`, which
holds the automatic release only: a person can release a fix while the slow tests are red. The `publish` job creates the
release as a draft at the commit, reads its assets back and publishes it, which creates the tag.
GitHub's release list may not show a draft made a moment ago: the read-back lists the releases
again, up to twelve reads 10 s apart, until it shows a draft of the tag, and judges that draft's
assets then; a draft that never shows up, or holds other files, is deleted and the job fails, and
so is every draft of the tag when the list shows more than one.
A create that GitHub answers with a server error (HTTP 5xx) is tried again, up to three times in
all, after removing any draft it left; a client error (HTTP 4xx) fails the job at once. A tag
or release that exists is refused, and so is a commit that the highest release tag already
covers (no second tag is made for a released commit). The binary must say the tag you give, so a release by hand
is made from a commit whose `artifacts.yml` run computed that same version.

## The macOS installer

hostkeeper installs tierstore on the Macs of the host group `mac-build` from a signed `.pkg`,
`tierstore-<X.Y.Z>-macos-arm64.pkg` (identifier `com.komira.tierstore`; `cargo xtask release
macos-pkg` builds it with `pkgbuild` and `productbuild`, so only on the macOS runner, and
`release check-macos-pkg` reads the expanded package back against the builder). In `artifacts.yml`:

1. `macos-arm64` (a push to `main` and by hand) builds it unsigned into `pkg/`, expands it with
   `pkgutil --expand`, checks it, and uploads it as `pkg-unsigned-macos-arm64` (not a release file).
   With `MACOS_PACKAGE_ON_FARM` `true`, on a push to `main` `macos-arm64-farm` does the same on a
   farm Mac ([docs/mac-farm.md](mac-farm.md)) and uploads the same artifact; `sign-pkg` takes
   whichever of the two ran.
2. `sign-pkg` (a push to `main` only, `macos-15`, environment `pkg-signing`, `contents: read`; no
   checkout and no cargo, so no repository code runs where the identity is) imports the identity
   (the secrets `MACOS_INSTALLER_P12` and `MACOS_INSTALLER_P12_PASSWORD`) into a keychain of the job
   in `$RUNNER_TEMP`, signs with `productsign --timestamp` as `Developer ID Installer: Komira AI,
   Inc. (U7RTX4XD3X)`, deletes the keychain and the PKCS#12 file whether or not it worked, and
   uploads `pkg-signed-macos-arm64`. Not notarized: a host's installer takes a signed package.
3. `check-pkg` (a push to `main` only, once `sign-pkg` passed; no secret) runs
   `release check-pkg-signature` (pkgutil must trust the signature, timestamped, by exactly that
   identity under Apple's chain), checks that the signed and the unsigned package expand to the
   same files, and uploads the signed one as `assets-pkg-macos-arm64`. `sums` waits for it
   (skipped, as it is for a pull request or a run by hand, which sign nothing, it holds nothing
   back), `sums assemble` lists every `.pkg` of the directory, and `attest` (once `sums` passed)
   signs it as a subject of its own with its `.pkg.sigstore.json`: the release carries the signed
   bytes.

`release.yml` publishes it to `packages.komira.ai` with the apt jobs' environment (`apt-publish`)
and role: `testing-pkg-upload` (after `publish`) puts the package, its bundle and a `SHA256SUMS`
of the two once each under `pkg/tierstore/<X.Y.Z>/` (`channels pkg upload`: `If-None-Match: *`; the
same bytes twice pass, other bytes at a key fail), and `promote-pkg` (after `promote-check`) reads
them back against the release's `SHA256SUMS` and then writes the pointer `pkg/tierstore/stable.json`
(`version`, `tag`, `commit` and each file's `sha256` and `size`) with `If-Match` on the ETag read,
never over a newer version, and invalidates it (`channels pkg promote`). Settings: `APT_PUBLISH_ROLE_ARN`,
`APT_BUCKET` and, for the pointer, `APT_DISTRIBUTION_ID`; the role needs `s3:PutObject` and
`s3:GetObject` on `pkg/tierstore/*`. The repository's descriptor (`hostkeeper-repository.json`) must
list `macos-arm64` under `formats["macos-pkg"].platforms`; the directory of a package defaults to
its name, `tierstore`, which is the directory used here.

## The Mac check

A release's macOS build must pass a black-box test on a farm Mac before `deploy-mac` gives the
release to any farm Mac (komira-ai/tierstore#643). The test is the Buck2 target
`//crates/tierstore-blackbox:released_macos_arm64`, whose two packages are the release's own
files:

- `tierstore-<commit>-macos-arm64.tar.gz`, the tarball of `tierstore` (see "The release files");
- `tierstore-mac-check-<commit>-macos-arm64.tar.gz`, the program that drives it
  (`tierstore-mac-check`, of `crates/tierstore-blackbox`), and beside it the driver of the
  examples on a clean install (`tierstore-examples-check`). `artifacts.yml`'s macOS job builds
  them after the files of `tierstore`, from the tree the release's version was written into
  (`cargo build --locked --release --target aarch64-apple-darwin -p tierstore-blackbox --bin
  tierstore-mac-check --bin tierstore-examples-check`), writes the licence notice of the crates
  they link (`cargo metadata` of `crates/tierstore-blackbox`, then `cargo xtask licenses --package
  tierstore-blackbox`) and packages them (`cargo xtask package --also
  .../tierstore-examples-check --dir tierstore-mac-check`, with no `--sbom`): the tarball holds
  `tierstore-mac-check/tierstore-mac-check` and `tierstore-mac-check/tierstore-examples-check`
  (mode 0755) and `tierstore-mac-check/THIRD-PARTY-LICENSES.txt`, with owner 0 and time 0 as the other tarballs, and
  the directory keeps it from sharing a path with the tarball of `tierstore`, which the black-box
  runner refuses. `cargo xtask release macos-assets` (the farm Mac path of the same job) runs the
  same four commands; the workflow lint holds the two equal. The file is in `dist/` with its line
  in `SHA256SUMS.macos-arm64`, `release check` lists it among the assets of the commit, `attest`
  signs it as a subject of its own (no SBOM attestation: it has no SBOM) and copies its bundle to
  `tierstore-mac-check-<commit>-macos-arm64.tar.gz.sigstore.json`, `publish` uploads both, and
  `verify-assets attestations` checks its provenance and its bundle.

`release.yml`'s `check-mac` (after `publish`, under the release condition, `contents: read` and
`id-token: write`) calls `mac-check.yml` with the release's tag and commit and `check: mac`. That workflow's one job
runs on `ubuntu-24.04` on `main` only: it checks out the commit, builds xtask, installs buck2 and
Zig as `farm.yml` does (the same pinned versions and sums, which the lint holds equal), builds
komira's `assert_remote`, joins the farm with komira's farm-connect (the same commit and inputs as
`farm.yml`), downloads the run's `release-assets` artifact into `dist`, and makes the test's arguments with one
command, `cargo xtask release mac-check-args --check mac --dist dist --repository ... --tag ... --commit ...
--macos-properties ... --loopback-properties ... --mount-properties ... --output "$GITHUB_OUTPUT"`.
The verb finds the two files in `dist`, refuses one that is missing, that `SHA256SUMS` does not
list, or whose bytes differ from the digest listed, and writes `args=test //crates/tierstore-blackbox:released_macos_arm64 -c
blackbox.tierstore_macos_url=https://github.com/<owner>/<repo>/releases/download/<tag>/<file> -c
blackbox.tierstore_macos_sha256=... -c blackbox.tierstore_macos_size=...` and the same three keys for
`tierstore_mac_check_macos`, then `-c buildrules_re.macos_aarch64_properties=...`, `...macos_loopback_properties=...`
and `...macos_mount_properties=...`. Komira's buck2-farm action splits `args` on spaces, so the verb
refuses (exit status 2, naming the flag) an empty property set, a value with whitespace, `$` or a
quote, a property that is not `key=value`, a tag that is not `vX.Y.Z` and a commit that is not 40
lowercase hex digits: an empty property fails the job, and Buck2 never skips the test as
incompatible. buck2-farm then runs the test and fails the step unless every summary line says
`local: 0`; `buck2 kill` stops the daemon under `always()`.

The three property sets are organisation variables the farm's owner sets, beside the farm's other
`FARM_*` variables: `FARM_DARWIN_ARM64_PROPERTIES` (the Mac workers, as `macos-farm.yml` also reads
it), `FARM_MACOS_LOOPBACK_PROPERTIES` (the properties that let a Mac job bind and connect Unix
sockets below its directory) and `FARM_MACOS_MOUNT_PROPERTIES` (the properties that let it mount a
file system below its directory), each `key=value` pairs, comma separated (docs/mac-farm.md, "The
check before the Macs are sent a release", says where their words come from). Until
`FARM_MACOS_LOOPBACK_PROPERTIES` and `FARM_MACOS_MOUNT_PROPERTIES` are set `check-mac` fails and
holds `deploy-mac`, by design; `deploy`, the build nodes' call, never waits for it. The run is red
(the Mac check failed), and `red` reports the failure in the issue `RELEASE-RED: tierstore release`
and says in the run's summary that the Macs were not sent the release. A failed or skipped
`check-mac` sends no Mac the release (`deploy-mac` runs only when `needs.check-mac.result` is
`success`).

## The examples on a clean install

Every release is installed on a clean Linux and a clean Mac, and the examples of `examples/` (the
runner `tierstore-example`, `crates/tierstore-examples`) run against the installed `tierstore`
before the release is promoted, but `duckdb-dashboards` and `lancedb-vector`, whose clients the
clean systems do not carry yet (komira-ai/tierstore#805). Both are black-box tests on the farm, Buck2 targets of
`crates/tierstore-blackbox` with their own image (its README, "The examples on a clean install");
the hosted runner only starts them and reads their result:

- `//crates/tierstore-blackbox:examples_linux_x86_64`: a container of the bare Ubuntu 24.04 image
  (the farm's base image, pinned by digest), with the release's `tierstore_<version>_amd64.deb`,
  sccache (the client of the compiler-cache example) and the Ubuntu packages of `gcc` and `make`
  (pinned by snapshot URL, SHA-256 and size, each with its zstd data member decompressed first, since
  the runner reads no zstd) unpacked onto it, as an ordinary user;
- `//crates/tierstore-blackbox:examples_macos_arm64`: a fresh account on a farm Mac, with the
  release's tarball of `tierstore`, the tarball of the Mac check and sccache unpacked below its
  root, and Unix sockets below its directory (`access = ["loopback"]`; sccache binds one).

The driver of both is `tierstore-examples-check <root>` (`tierstore_examples::installed`), which
has the examples compiled in (a test holds them equal to `examples/`, each example compiled in or
left out by name, `tierstore_examples::bundled::LEFT_OUT`), writes them below
`<root>/e`, and runs each against the `tierstore` the release's package put below the root
(`usr/libexec/tierstore/tierstore` on Linux, `tierstore` on a Mac), with `<root>/usr/bin` searched
first for the client, then the program's own `PATH`, or `/usr/bin:/bin` when it has none (a farm
Mac job gives it none, and the Mac's `make` and `cc` are in `/usr/bin`). It prints `PASS` and the
report of each example that passed and `FAIL` and what differs of each that did not, and exits 1
when one failed, which fails the test.

`release.yml`'s `check-examples` (after `publish`, under the release condition, `contents: read`
and `id-token: write`) calls `mac-check.yml` with the release's tag and commit and `check:
examples`, the one job of the Mac check above, whose `cargo xtask release mac-check-args --check
examples` writes `args=test //crates/tierstore-blackbox:examples_linux_x86_64
//crates/tierstore-blackbox:examples_macos_arm64` with the three keys of the Debian package
(`blackbox.tierstore_deb_*`), of the tarball of `tierstore` and of the tarball of the Mac check,
and the Macs' worker and loopback properties (not the mount properties, which the examples do not
read). `promote-check` waits for it and is given its result (`check-examples=<result>`): a failed,
cancelled or skipped `check-examples` holds the promotion, and `red` reports it. The deploy does not
wait for it.

## Setting the desired version on the hostkeeper coordinator

Hosts take tierstore through hostkeeper: the coordinator holds the version each service should
run, and every host's daemon installs what the version's targets name for its platform. The farm
nodes install tierstore's Debian package from the suite `testing` through hostkeeper's apt
installer (the host's repository entry `komira-testing`).
`release.yml` sets that version for each release it makes (the deploy, see The order of a
release), and `hostkeeper-desired.yml` sets it by hand:

- in `release.yml`, `deploy-check`, `deploy`, `deploy-linux-build` and `deploy-mac` run as soon as
  the suite `testing` lists the release, beside the install checks, the lab and the promotion, which
  never hold them; `deploy` alone also waits for `check-linux`, the black-box suite of the release's
  `.deb` (and `deploy-linux-build` for `deploy`), and `deploy-mac` alone for `check-mac`, the
  black-box test of the macOS build (see "The Mac check"). `--skip-superseded` leaves a release
  older than the newest published one unset. A failure of a later stage opens or comments on the
  issue `RELEASE-RED: tierstore release`; the fleet stays on the version set;
- `hostkeeper-desired.yml`, by hand from `main` ("Run workflow"), with a released version
  `X.Y.Z`, an older one included (a rollback, or a set again). No run of `release.yml` starts it.

Both are off until the repository variable `TIERSTORE_SETS_DESIRED` is `true`, exactly: unset, or
anything else, every job of the deploy and of the workflow is skipped.

The `check` job of `hostkeeper-desired.yml` (`contents: read` only) and `deploy-check` of `release.yml` (`cargo xtask release desired`, no token that writes) decides the release and
hands on the version `X.Y.Z`, the plain version apt installs, and the **targets**: what the lab
stage of `release.yml` sets for it (the same command, with the same `--min-hostkeeper 0.1.225`
and `--macos-pkg`; `release desired-apt`, above, writes the apt lists alone), for `linux-x86_64` and `linux-arm64` one `apt` entry each, of the
repository entry `komira-testing`, pinned by the `.deb`'s SHA-256, and, with `--macos-pkg` (both
workflows pass it), in the same targets, a `macos-arm64` list of one `macos-pkg` entry,
`{"installer": "macos-pkg", "repository": "komira-testing", "packageVersion": "X.Y.Z", "digest":
<SHA-256>, "bytes": <size>, "manifest": {...}}`, for the release's signed
`tierstore-<X.Y.Z>-macos-arm64.pkg`, which the verb downloads from the release and holds to the
digest `SHA256SUMS` lists (the coordinator turns it into the location `pkg/tierstore/<X.Y.Z>/` of
the repository). It refuses the release unless the suite `testing`, read through the CDN as a
client reads it, lists both `.deb`s with the digests the release's `SHA256SUMS` lists. A list of
`hostkeeper-archive` entries alone would order none of the farm nodes: the coordinator holds every
host that runs tierstore from apt `installer_dropped`. No release index is sent.

The coordinator keeps **one release per version**, whatever the host group, and refuses the same
version set again with other targets (`release_exists`); the same targets set again are taken. So
the Linux build nodes' calls (`all-in-one`, `linux-build`) and the Macs' call send the one `targets`
output, each host is ordered its own platform's list and ignores the others. The lab stage, off
while `TIERSTORE_LAB_INSTALL` is not `true`, sends the same `targets` (`release desired
--macos-pkg`, through its older pinned client, which passes the targets through as they are), so
whichever of the lab and the deploy sets a version first, the other is taken.

In `hostkeeper-desired.yml` the `set-desired` job (host group `all-in-one`), after it
`set-desired-linux-build` (host group `linux-build`, once `set-desired` succeeded) and, beside them,
`set-desired-mac` (host group `mac-build`), all with the same targets, then call; `deploy`,
`deploy-linux-build` and `deploy-mac` of `release.yml` do the same with the same inputs. They call
hostkeeper's CI client (`set-desired.yml` of komira-ai/hostkeeper, pinned to v0.1.317, whose hkctl
sends the targets as they are, the `apt` entries included; each call names its host group, so the
version is one deployment to that group and the wait is on that group alone, and the coordinator's
allow-list entry for this repository must admit it: an entry that names no `host_groups` admits
every group that lists tierstore, one that names them must list `all-in-one`, `linux-build` and
`mac-build`), which proves that hostkeeper release, joins the runner to the tailnet (the
coordinator's private listener is on the tailnet only), sets the version with the job's OIDC token,
naming the release by its targets alone, and **waits for the fleet**: one call the coordinator holds
for at most half an hour (`max_polls: 180`, the most the client takes). The job is green only when
the coordinator reports the service converged on the version. A version no host can be ordered
(every host `installer_dropped` or `no_build_for_host`) never converges, so the job ends red with
`reason` `not_converged`, not green with `not_waited`; a roll still going after half an hour, a halt
(`halted`) and a newer version set meanwhile (`superseded`) end it red too. The roll goes on
whatever the job says: `hkctl releases status --service tierstore` shows each host and why it is not
ordered.

A halt stands on the coordinator until an operator lifts it. When a host reports a halt of a
version (its update hook halted, or its rollback failed), the coordinator halts the service in the
host's group. Setting a newer version does not clear that halt; it narrows it: every other host is
ordered the new version, the host that reported it stays held, and the convergence stays `halted`
(komira-ai/hostkeeper, `docs/operations/holds-and-force.md`). So the release that carries the fix
for that halt is set, but the job of the halted group (`deploy`, `deploy-linux-build` or
`deploy-mac`) ends red within a second of the set (and when that is `deploy`, `deploy-linux-build`,
which waits for it, is skipped and the Linux build servers are not sent the release) with `the
version X.Y.Z of tierstore is set; the wait ended with halted`. This is not a fault of the release,
and no change in this repository mends it. A re-run before the halt is lifted ends red the same way.
The operator steps, once the fixed version is set:

1. `hk releases status --service tierstore` shows the halt, the version it was reported at, and
   the host that holds it.
2. `hk releases clear-halt --service tierstore --reason <why>` lifts the halt in every group that
   has one, and the halts hosts hold of their own.
3. A host whose report is the hook's own halt is still not ordered:
   `hk hosts retry --node-id <the host> --service tierstore` orders it again.
4. Re-run the failed jobs of the release run. The set is taken again (same version, same
   targets), and the wait follows the roll to `converged`.

The deploy and the workflow are off until a maintainer sets them up once:

1. The coordinator's allow-list entry for this repository: its id, `refs/heads/main`, the events
   `workflow_run` (the deploy of `release.yml`) and `workflow_dispatch`, the audience `tierstore-hostkeeper-desired`, the service
   `tierstore`, and the `job_workflow_ref`
   `komira-ai/hostkeeper/.github/workflows/set-desired.yml@<the pinned commit>`. A new pin in the
   workflow needs a new `job_workflow_ref` in the entry. The coordinator reads it at start.
2. The tailnet's federated identity for this repository (subject
   `repo:komira-ai/tierstore:ref:refs/heads/main`), whose tag the ACL lets reach the coordinator's
   private listener (komira-ai/hostkeeper, `docs/deploy/ci-client.md`, "Reaching the coordinator").
3. The repository variables: `HOSTKEEPER_COORDINATOR_URL` (the listener, `https://<host>[:<port>]`,
   by its name on the tailnet), `HOSTKEEPER_COORDINATOR_CA` (the PEM certificates of its CA),
   `HOSTKEEPER_TAILNET_CLIENT_ID` and `HOSTKEEPER_TAILNET_AUDIENCE` (the federated identity's),
   `HOSTKEEPER_TAILNET_COORDINATOR` (the coordinator's name on the tailnet) and
   `HOSTKEEPER_TAILNET_TAG` (the tag that identity issues, such as `tag:ci`; the client checks it
   even without the join, so it must be set).
4. Last, `TIERSTORE_SETS_DESIRED` set to `true`.

## The compatibility check against the release before

`crates/compat` holds tests that run two releases of the `tierstore` library side by side: this
branch's, and the previous release's, which is the dev-dependency `tierstore_prev`, taken from this
repository's public URL at the commit of the previous tag (`rev` in the root `Cargo.toml`, in `[workspace.dependencies]`;
`allow-git` in `deny.toml` names that one URL). Over one directory and one in-process S3 service,
each release reads and replaces what the other wrote (`tests/dir.rs`, `tests/s3.rs`), which is how
a change to the formats stays additive. The tests need no network: only the build fetches the
previous release's source. When a release is made, move `rev` to its commit, so that the next
change is held to it; a tag can be moved and a commit cannot, which is why `rev` is the pin.

`tierstore_prev` is `v0.3.17`, which has no tree store. The tree store's directories of the cache
directory (`trees/` and `placements/`) are held to a second pin, `tierstore_trees_prev`, at
`v0.3.190`, used by `tests/trees.rs` alone: each release's tree store places a tree of records and
an image (the way the mount provider does) and the other release's starts over the directory and
serves them, drops what ended, and removes nothing while the writer holds the lock. Move its `rev`
to a newer release's commit when a release changes what the tree store writes or reads, and at the
latest when the release it names runs on no host. A move of either pin changes `Cargo.lock`, so it
is followed by `buildrules sync` (docs/farm.md).

## The site

No workflow publishes tierstore.dev. Its pages are `crates/tierstore/docs`, named by
`crates/tierstore/docs.toml` and built by the Buck2 target `//crates/tierstore:docs` (buildrules'
docs tools), which the farm lane builds, with `docsite check-dist` on the result, as part of
`//:docs` (`farm.yml`, [docs/farm.md](farm.md)); the site stays in `buck-out` and nothing uploads
it.

## The glibc floor of the Linux binaries

The Linux binaries are dynamically linked against glibc. Built with plain `cargo build` on a runner
image (Ubuntu 24.04, glibc 2.39) they ask for `GLIBC_2.39` and fail to start on AlmaLinux 9 and
Amazon Linux 2023 ("version `GLIBC_2.39' not found"), which is how the first release's `check-rpm`
failed. So the `linux-x86_64` and `linux-arm64` jobs of `artifacts.yml` link with `cargo zigbuild`
for the target `<triple>.2.28` (`x86_64-unknown-linux-gnu.2.28`, `aarch64-unknown-linux-gnu.2.28`):
zig is the C compiler and linker, and links against glibc 2.28's symbol versions whatever the
runner has. The output is still `target/<triple>/release/tierstore`, so every later step is unchanged.

- zig (0.15.2) and cargo-zigbuild (0.24.1) are release downloads pinned by URL and SHA-256 in the
  workflow's `env` (`ZIG_VERSION`, `ZIG_SHA256_*`, `ZIGBUILD_VERSION`, `ZIGBUILD_SHA256_*`) and
  fetched by `cargo xtask fetch`, which compares the digest before it unpacks anything. zig is a
  directory (its compiler and library files), so it is installed whole with `fetch --extract tar.xz
  --tree --out <dir>`: the archive's one top directory is dropped, a path that leaves the tree and
  any entry that is not a regular file or directory is refused, and the directory appears in one
  rename. To move to another zig, change the version and both digests together (the digests are in
  `https://ziglang.org/download/index.json` and beside each cargo-zigbuild file; recompute them).
- The zig tarball is kept in the actions cache under the key `zig-<arch>-linux-<version>-<sha256>`
  and fetched with `fetch --cache <file>`: when the restored file's SHA-256 is the pin it is
  installed with no download (the step's line says `ok: the cache hit: ...`); a file of other
  bytes is refused, nothing installed and nothing downloaded. When the file is not there, each
  `--url` is tried in turn (two of Zig's community mirrors, `pkg.earth` and `zig.linus.dev`, then
  ziglang.org), in three rounds 0 s, 10 s and 30 s apart, each attempt given up after 5 minutes;
  the first download whose SHA-256 is the pin is written to the file and installed (`ok: the cache
  missed: ...`, naming each failed attempt), and a mirror serving other bytes is one more failed
  attempt. A miss on main is saved, so every pull request then restores it; a push restores
  nothing (as for the cargo cache) and downloads. The workflow lint holds the key to the job's
  pin, and the save to main's miss.
- `GLIBC_FLOOR` in the `env` (2.28) is the target's version and the `--max` of `release
  check-glibc`, and is `FLOOR` of `crates/xtask/src/release/glibc.rs`, which the Debian package's
  `libc6 (>= 2.28)` and the RPM package's `glibc >= 2.28` use; the workflow lint
  (`crates/xtask/tests/workflows`) fails when the file's `env` and the constant differ.
- The cargo cache of the two Linux jobs has its own key (`cargo-zigbuild-...`), so a `target/` built
  with the runner's glibc is never restored into a zig build. The cache is restored on a pull request
  only; a push builds from a clean `target/` as before.
- 2.28 is RHEL 8's glibc, so it is the oldest glibc of the distributions this project installs on
  (`crates/tierstore/docs/install.md`, "Platforms"). Raising the floor needs a new constant, a new
  `env` value and a changed Debian and RPM dependency in one change; the packages refuse a host
  below the floor at install time, which is the point of the dependency.
