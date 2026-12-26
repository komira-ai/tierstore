# Contributing to tierstore

Thank you for helping. This page is the short version; [AGENTS.md](AGENTS.md) holds the full rules every change is reviewed
against, and each rule there has an id (for example T1, R3) that reviewers cite.

By taking part you agree to the [Code of Conduct](CODE_OF_CONDUCT.md). The project is licensed under
[Apache 2.0](LICENSE), and your contribution is under the same licence.

## Report a problem or ask for a feature

Open an issue with the bug or feature template. To report a security problem, do not open an issue: use
[private vulnerability reporting](https://github.com/komira-ai/tierstore/security/advisories/new).

## Build and test

The toolchain is pinned in `rust-toolchain.toml`. From the repository root:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Workflow and `AGENTS.md` checks are tests of the `xtask` crate (`cargo test -p xtask`). Dependency policy is checked by
cargo-deny, as CI runs it: `cargo deny --all-features check bans licenses sources`. Advisories are not part of the pull request
check: they are reported separately and never block a pull request. See [docs/ci-and-release.md](docs/ci-and-release.md).

The same workspace also builds with Buck2 through buildrules on the build farm (`farm.yml`, advisory; [docs/farm.md](docs/farm.md)).
Cargo stays the build of record and ignores what buildrules adds. After a change to a `Cargo.toml` or `Cargo.lock`, the
generated files (`buildrules.lock.bzl`, `buildrules.bzl`, `third_party/buildrules/`) must be regenerated: the farm lane's
`//:check` fails while they no longer match the manifests, and so does CI's required `lint` job, which makes the same
comparison without Buck2 (`cargo test -p xtask --test buildrules_table`). You need not run `buildrules sync` yourself: push the change
with the `Cargo.lock` cargo writes for it, and when the farm lane fails it regenerates the files on the farm and offers
them as the artifact `sync-patch`. Its summary prints the two commands that take it, run at the root of a checkout of
the pull request's branch, merged with `main` (the run builds that merge); commit what they change and push. Running `buildrules sync` and committing what it writes
does the same. A new, renamed or removed target (a file `tests/<name>.rs`, say) needs the regenerated files too, though no manifest
changes: `lint` names the target, but the farm lane does not fail and offers no patch, so run the sync yourself.
What the farm cannot sync, and why: [docs/farm.md](docs/farm.md), "A stale table in a pull request".

## Coverage

CI measures every crate of the workspace with `cargo-llvm-cov` and fails a crate below 99.00% of its lines or 99.00% of its
branches, with no exclusions. Do not hide code from measurement and do not lower a floor. Add tests that assert behaviour,
including failure and boundary cases, until the uncovered lines and branches are covered.

## Tests

- A bug fix comes with a test that fails without the fix.
- Tests are hermetic and deterministic: no network, no fixed ports or paths, no shared state, and no assertions on elapsed
  time (inject a clock or wait on an explicit event).
- Write tests in Rust, in the crate they test.
- A change that removes, refuses or stops serving something (a config key, an interface, a layout, a kind of object, a
  verb) shows in its pull request which live host configurations and which callers still use it, read from their source
  rather than assumed, and comes with a test that fails while one of them does. The build farm's host configurations are
  copied into `crates/tierstore/tests/live_configs/` (its README says how), and the tests named there load each one with
  the candidate binary and have the node serve what it declares: a file that still names what the change removes either
  fails to load with the reason, or the test fails. "Loads fine, serves nothing" is never a pass.

## Code

- No new `unsafe`, and no new `unwrap()` or `expect(` in production paths. Libraries use `thiserror` enums; `anyhow` is for
  binaries.
- Configuration is passed as flags or config keys, not environment variables. A new tunable number is a config key with a
  default.
- Stored and wire formats change additively only: a new optional field, never a rename, removal or new required field.
- Keep files under 1000 lines.
- Docs and comments describe only what the code does; change them in the same pull request as the behaviour.

## Commits and pull requests

- One subject per pull request. Split refactors from behaviour changes.
- Make a branch from `main` and open the pull request against `main`. Do not rewrite pushed history: add a new commit that
  says what it corrects, and bring in `main` with a merge.
- Commit messages cite issues as `Refs komira-ai/tierstore#<n>`, never `Fixes`, `Closes` or `Resolves`.
- Commit under your own identity. If a coding agent wrote part of a commit, end the message with a `Co-authored-by:` trailer
  naming it. A `Signed-off-by:` line (`git commit -s`) is welcome and is not required.
- The title says concretely what changes. The pull request template lists what the description needs: the user-facing
  change first, then the layers with the reason, compatibility, and each test by name with the behaviour it proves.
- Commit no secrets, endpoints, logs or scratch files.
