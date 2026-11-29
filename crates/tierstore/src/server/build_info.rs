//! What this build says of itself: its version, the commit it was built from, and the
//! capabilities a host updater may ask for with `tierstore --capabilities`.

pub(crate) mod stderr_log;

#[cfg(test)]
mod stderr_log_tests;

/// The version of this build, which `--version`, the start line and `tierstore_build_info` name:
/// the version of `Cargo.toml`. The release workflow writes the version of the tag there before it
/// builds (`cargo xtask release set-version`). `build.rs` embeds it.
pub const VERSION: &str = env!("TIERSTORE_BUILD_VERSION");

/// The commit this binary was built from: twelve hex digits, or `unknown` where the build had no
/// git checkout. `build.rs` embeds it.
pub const COMMIT: &str = env!("TIERSTORE_BUILD_COMMIT");

/// What `--version` prints after the program's name: the build's version, `+`, and the commit, the
/// form `cargo xtask build-commit` and `release check-binary` read (`unknown` after the `+` for a
/// build that has no commit).
pub const RELEASE_VERSION: &str = concat!(
    env!("TIERSTORE_BUILD_VERSION"),
    "+",
    env!("TIERSTORE_BUILD_COMMIT")
);

/// The capabilities `tierstore --capabilities` prints, one to a line, in this order. A name is
/// lowercase letters, digits and `-`.
///
/// `handover-v1` says the release has the lock-based read-only mode, the lingering close in the
/// drain of both fronts and the wildcard listeners of both fronts, and this build has all three.
/// The test `handover_v1_is_listed_with_the_three_behaviours_it_promises` (tests/oci_front) runs
/// the binary against each of them, so a release that named it without all three would fail it.
/// The update hook no longer reads it.
///
/// [`HANDOFF_SOCKET_CAPABILITY`] says the binary serves through the hand-off of its listening
/// sockets when `server.handoff_socket` is set (see `server::handoff`). The update hook's
/// `prepare` step reads the list of the staged and of the previous release for it
/// (`update_hook::HANDOFF_CAPABILITY`, the same constant) and records a hand-over only when both
/// list it.
///
/// [`HANDOFF_CACHE_CAPABILITY`] says the same of a build node and of a storage node with
/// `[local_cache]`. `prepare` needs both releases to list it too when the node's configuration has
/// `[local_cache]`: a release with only `handoff-socket-v1` refuses the key in that shape, so its
/// instance has no control socket to take from.
///
/// [`HANDOFF_STATE_DIR_CAPABILITY`] says `server.handoff_socket` may be left out under a unit with
/// a state directory. `prepare` needs both releases to list it when the node's configuration
/// leaves the key out: the running release would otherwise have no control socket to take from.
///
/// [`HANDOFF_FS_CAPABILITY`] says `tierstore fs` hands its mount over to a successor and takes
/// one over (`server::treefs`), keeping the mount's descriptor in the service manager's store. It
/// is about the unit `tierstore-fs@.service`, not the S3 unit: the hook that updates that unit
/// hands it over only when both releases list it, and leaves it running on its release when either
/// does not (a restart of the process can fail jobs on a kernel without `FUSE_HAS_RESEND`).
///
/// [`HANDOFF_SERVICE_CAPABILITY`], in the builds for Linux only, says a build node whose file has
/// an `fs` interface hands its mount over to a successor with its sockets, and takes them from the
/// processes that run (`docs/design/one-service.md` sections 3.1 and 4.2). The hook hands such a
/// node over only when both releases list it, and refuses the update otherwise.
///
/// [`HANDOFF_EXEC_CAPABILITY`], in the builds for macOS only, says a build node hands over to the
/// next image of its program on SIGUSR2.
///
/// This list is all `--capabilities` prints.
pub const CAPABILITIES: &[&str] = &[
    "handover-v1",
    HANDOFF_SOCKET_CAPABILITY,
    HANDOFF_CACHE_CAPABILITY,
    HANDOFF_STATE_DIR_CAPABILITY,
    HANDOFF_FS_CAPABILITY,
    #[cfg(target_os = "linux")]
    HANDOFF_SERVICE_CAPABILITY,
    #[cfg(target_vendor = "apple")]
    HANDOFF_EXEC_CAPABILITY,
];

/// `handoff-socket-v1`: a storage node started with `server.handoff_socket` takes the listening
/// sockets of the instance that answers on that control socket (or binds its own where none
/// answers), offers them there in its turn, and drains when a successor takes them; the wait for
/// the running instance is `server.handoff_wait`.
pub const HANDOFF_SOCKET_CAPABILITY: &str = "handoff-socket-v1";

/// `handoff-cache-v1`: a build node and a storage node with `[local_cache]` read
/// `server.handoff_socket` and `server.handoff_wait` and hand their listening sockets over as a
/// storage node does (see [`HANDOFF_SOCKET_CAPABILITY`]); the cache directory lock keeps the new
/// instance read-only until the old one has exited.
pub const HANDOFF_CACHE_CAPABILITY: &str = "handoff-cache-v1";

/// `handoff-state-dir-v1`: a start with no `server.handoff_socket` under a service manager that
/// made a state directory for it (systemd's `STATE_DIRECTORY`) uses `handoff.sock` in that
/// directory, as if the file named it; with no state directory it makes no control socket, as
/// before.
pub const HANDOFF_STATE_DIR_CAPABILITY: &str = "handoff-state-dir-v1";

/// `handoff-fs-v1`: `tierstore fs` started with a running instance answering on
/// `fs.handoff_socket` takes the mount from it (the `/dev/fuse` descriptor and the control
/// socket, in the conversation `take-fs 1`), serves it from the recorded `INIT` outcome, and
/// offers it in its turn; it keeps the descriptor in the service manager's store, and serves again
/// the descriptor the manager kept for it after a crash or a restart.
pub const HANDOFF_FS_CAPABILITY: &str = "handoff-fs-v1";

/// `handoff-service-v1` (Linux builds only): a build node whose file has an `fs` interface serves
/// the mount itself and hands it over with its sockets. Its start takes the mount, the sockets and
/// the cache lock from the processes that run, of either layout: it asks the instance on
/// `server.handoff_socket` for all of them in one conversation (`take 1`, `ready`, `mount`), and
/// from an instance that holds the mount takes them there; one that holds none (the S3 process of
/// the two-process layout) is asked for its sockets and lock alone, and the mount is taken from the
/// instance on `handoff.sock` in the runtime directory (`take-fs 1`), both offers checked before
/// either is accepted, the mount's first. While it holds the mount it offers it on both, to a
/// successor of either layout or release, one taker at a time; a successor that takes it with the
/// sockets ends the process, which drains S3 and OCI, as one that takes the sockets after a
/// `take-fs 1` does. Its file system calls its cache in the process: it binds no fill socket. The
/// hook updates a node whose file has an `fs` interface only
/// between releases that both list it.
pub const HANDOFF_SERVICE_CAPABILITY: &str = "handoff-service-v1";

/// `handoff-exec-v1` (macOS builds only): a build node sent SIGUSR2 hands over to the next image of
/// its own program, the process keeping its pid: it drains as on a stop with its listening
/// sockets kept open, lets its cache writes end, and executes its program path with the offer of
/// the sockets and the cache lock on its standard input (`--handed 0`), which the new image takes
/// with the checks of a taker (`docs/design/one-service.md` section 3.4). The hook of a Mac hands
/// over this way only when both releases list it.
pub const HANDOFF_EXEC_CAPABILITY: &str = "handoff-exec-v1";

/// The text `--capabilities` prints for `names`: each name and a newline, nothing for none.
#[must_use]
pub fn capabilities_text(names: &[&str]) -> String {
    names.iter().map(|name| format!("{name}\n")).collect()
}

/// The `tierstore_build_info` block of `/metricz`: the type line and one sample of value 1 that
/// carries the version and the commit as labels, and after them the `slot` (the port `--slot`
/// names) when there is one. Without a slot the text has no `slot` label at all, so that a node
/// that is not a slot renders what it always did. None of them can hold a quote or a backslash:
/// one is a Cargo version, the other hex digits or `unknown`, the third a number. The hook's
/// probe reads the version and the commit back with `update_hook::build_of`.
#[must_use]
pub fn gauge(version: &str, commit: &str, slot: Option<u16>) -> String {
    let slot = slot.map_or_else(String::new, |port| format!(",slot=\"{port}\""));
    format!(
        "# TYPE tierstore_build_info gauge\n\
         tierstore_build_info{{version=\"{version}\",commit=\"{commit}\"{slot}}} 1\n"
    )
}

/// The SHA-256 of the configuration file whose bytes are `text`, as 64 lowercase hex digits: what
/// [`config_gauge`] carries, and what the update hook of a Mac computes of the file installed at
/// the path the job reads, to tell the process that read it from one that read another.
#[must_use]
pub fn config_sha256(text: &str) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The `tierstore_config_info` block of `/metricz`: the type line and one sample of value 1 whose
/// `sha256` label is the [`config_sha256`] of the file the process read at its start (for the next
/// image of a hand-over, at the start of that image). Two processes of one build that read
/// different files show different labels; the hook's probe reads it back with
/// `update_hook::config_of`. The label is hex digits, which hold no quote or backslash.
#[must_use]
pub fn config_gauge(sha256: &str) -> String {
    format!(
        "# TYPE tierstore_config_info gauge\n\
         tierstore_config_info{{sha256=\"{sha256}\"}} 1\n"
    )
}

#[cfg(test)]
#[path = "build_info_tests.rs"]
mod tests;
