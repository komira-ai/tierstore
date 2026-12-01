# tierstore as a hostkeeper package

hostkeeper installs and updates a service on a host from a package, one archive per version and
platform: `tierstore-<version>-<platform>.tar.zst` for linux-x86_64, linux-arm64 and macos-arm64.
`cargo xtask release hostkeeper-package` builds it from a built binary and the files here
(`docs/ci-and-release.md`, "The hostkeeper package"). The archive's format is hostkeeper's
`docs/package-format.md`; the tests in `crates/xtask/tests/hostkeeper_package` read each package
with hostkeeper's own unpacker, manifest loader and placed-path lint.

| file | in the package | what |
|---|---|---|
| `manifest.toml.in` | `manifest.toml` | the manifest: the version the binary reports, the platform, the oldest hostkeeper, the update hook (`bin/tierstore update-hook`) and its bounds, the units hostkeeper starts, stops and observes, the health URL, and the params the hook reads (`config_file`, `service_manager`, and `launchd_label` on macOS) |
| `units/tierstore@.service` | `units/tierstore@.service` (Linux) | the template of the two instances `tierstore@a.service` and `tierstore@b.service`, which the update hook alternates between with a hand-over of the listening sockets; both are enabled and either may start at any time, and a start's turn leaves one serving; it wants and starts after `tierstore-guard.service` when the host has that unit, which this package does not ship |
| `units/tierstore.plist` | `units/tierstore.plist` (macOS) | the one launchd job, label `tierstore`, which serves the whole Mac (the S3 cache and the file system of the node's `fs` interface); an update hands it over to the next image of the binary when both releases can, and restarts it when they cannot |

The binary is `bin/tierstore`, the exact bytes of the build. No unit serves from there: hostkeeper
keeps its package directories (`/var/lib/hostkeeper/packages`, and with them the link `current` it
switches from one version to the next) closed to every user but root, and the units serve as the
service account. Every unit serves with `/usr/local/libexec/tierstore/tierstore`, a copy of the
binary of the release `current` names. The copy is root's, mode 0755, in directories that are
root's and that no other user can write; it is made by `tierstore update-hook install-binary`,
which makes `/usr/local/libexec/tierstore` when it is absent, and the hook removes the copy at
`uninstall`. The verb runs as root at every start, with no step of the hook: on Linux as the first
`ExecStartPre=` of the template, with a `+` in front (the one command of the unit that runs as
root; a test refuses a `+` or a `!` on any other line), and on a Mac as the program of the job,
which then executes the copy as `_tierstore` (`--run-as _tierstore -- <copy> <flags>`) in the same
process, so the job has no `UserName`. So a restart after a crash, a boot and hostkeeper's force,
which run no step of the hook, serve with the binary of the release `current` names, and the
hook's `cutover`, `rollback` and `restore` make the copy as before. The package holds nothing of a
node's own: the configuration file
(`/etc/tierstore/config.toml` on Linux, `/usr/local/tierstore/etc/tierstore.toml` on a Mac), the
key files it names and the account (`tierstore`, `_tierstore` on a Mac) are placed on the node
beforehand.

The Linux template's second `ExecStartPre=` is the copy with `--check-config`, as the service
account: a file the process refuses fails a start before it runs, so a start beside a serving
instance (the start of a hand-over) never touches the file, and the instance that serves runs on.
The template has no start limit and waits 2 s before it restarts a failed start, growing to 60 s;
exit statuses 3 and 4 are not restarted, and 2 is.

The Debian and RPM packages ship the same Linux template with the package's own binary
(`packaging/tierstore@.service`, running `/usr/libexec/tierstore/tierstore`).

The units are the update hook's (`crates/tierstore/docs/update-hook.md`), which
`crates/tierstore/tests/packaging_hostkeeper.rs` checks against the hook and the binary; the
tests here check the package that carries them.

hostkeeper's manifest loader takes a launchd plist as a unit file and a launchd label as a `run`
entry, and the tests load the macOS manifest and plist with it. The unpacker and loader the tests
and `artifacts.yml` use are those of the one commit the root `Cargo.toml` pins (the merge of
komira-ai/hostkeeper#135, whose unpacker publishes a version as a user other than root on macOS),
which know both the manifest's `platform` key and launchd jobs, so every platform's package is
unpacked with hostkeeper's own code, in the tests and in the build job of its platform.
