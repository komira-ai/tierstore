//! The mount provider of a cache node: the `MountProvider` protocol (`tierstore.mount.v1`, in
//! `tierstore-trees-api`, also answered under the name it was first served under,
//! `jobscheduler.provider.v1`, see `listener.rs`) on a Unix socket, the `mount-provider` interface.
//! The design is jobscheduler's `docs/design/mount-providers.md`
//! (komira-ai/jobscheduler#896) for the contract and `docs/design/node-local-trees.md` for the
//! trees it makes.
//!
//! The agent of jobscheduler on the node hands a job's source to the provider as soon as it has the
//! job, and the provider makes the source's tree local while the agent readies the container:
//!
//! - **`Prepare(source, ref)`** checks the ref, which must be the key of a tree's older manifest
//!   format (`<prefix>l/<64 hex>`, `<id>` the tree id), and answers at once. In the background it
//!   reads the tree's manifest `<prefix>l2/<id>` (`docs/design/fetch-cache-serve.md`, 3.5) through
//!   the cache, checks it whole and that its version 2 projection hashes to the id, keeps that
//!   projection as the tree of exactly its entries, and places it in the tree store at the path of
//!   the source under the mount of `tierstore fs` (module `names`). A manifest of a version it
//!   does not read is refused with `ListVersionUnsupported` (`tree list not supported: <reason>`)
//!   and counted. A tree with no manifest at that key is placed from the older manifest format at
//!   the ref, as the release before the manifest placed every tree (version 1,
//!   [`parse_tree_list`](crate::parse_tree_list), or version 2, [`TreeListV2`](crate::TreeListV2),
//!   told apart by their first bytes, each checked to hash to the id), and counted. It reads no
//!   file of a tree so placed, and pins nothing, whatever `trees.prepare_prefetch` says: each file
//!   is read on its first open. A tree whose roots (`<prefix>roots/<id>/`) are all times gets the
//!   root of its placement's lease end before it is answered placed, and one whose every root is
//!   past is refused, `tree <id> has expired` (module `roots`).
//! - **`Mount(source)`** answers the tree's directory once it is placed (its files may still be
//!   filling), with how long the preparation took from the `Prepare` that began it and each step
//!   of it (`MountResponse.prepare_ms` and `prepare_steps`, module `timings`; none for a tree this
//!   process did not place), or `UNAVAILABLE` "not ready" after [`MOUNT_WAIT`], and the agent asks
//!   again; a ref the provider cannot use (a manifest refused, no manifest and no older format or
//!   one refused, a tree the store refuses) is `FAILED_PRECONDITION` with the reason. A `Mount`
//!   that answers the directory renews the placement's lease to `trees.ttl_max` from then, so a
//!   source mounted again within its lease stays placed, also while idle, and writes the root of
//!   the new lease end of a tree whose roots are all times, on a task that tries it again (module
//!   `roots`).
//! - **`Release(source)`** stops the source's reads and removes its placement at once, ending
//!   the hold `tierstore fs`'s mount took on it at a lookup, so that it no longer counts toward
//!   `trees.max_placements`. A tree in the mount's memory keeps serving its open files and
//!   inodes; one the mount has to read again is `ENOENT`. The tree goes, and its packs are
//!   unpinned and stay in the cache to be evicted in their turn, unless another source's placement
//!   has it.
//! - **`Sweep(agent, keep, keep_attempts)`** releases every source of the agent whose run is not
//!   kept, both those this process prepared and the placements it finds under the agent's path; a
//!   run kept from an attempt on also loses its sources of earlier attempts.
//!
//! A source may name its attempt (`Source.attempt`, 1 or more: the agent counts the times it was
//! given the same job). Two attempts of a run are two sources, each at a path of its own (module
//! `names`), so a late `Release` of an earlier attempt, which the agent retries for a while, never
//! removes the tree of a later attempt of the same job. A source that names no attempt (an agent
//! that does not count them) is at the path it always was, and every call of it is as before; a
//! `Mount` or a `Release` of a source that names its attempt also finds the same source placed
//! without one, as a provider before attempts placed it.
//!
//! The first `Prepare` of a run stamps it in the cache, and a `Release` or a `Sweep` of a source of
//! it forgets it: the request end of `tierstore_request_to_start_seconds`, whose other end is the
//! first look of `tierstore fs` inside one of the run's trees (`local_cache/starts.rs`). Each
//! preparation is timed on the cache's clock, the whole and each step, in
//! `tierstore_prepare_seconds` and `tierstore_prepare_step_seconds{step}`
//! (`local_cache/prepare_times.rs`).
//!
//! On a cache node with a read path (over an S3 cold store, `[cache]`'s or its local cache's), a
//! tree placed from its manifest is served from it (module `serving`, `local_cache::served`): its
//! packs are held (through the mount protocol on Linux, in this process for the NFS front on
//! macOS), `Prepare` asks the planner's runs of the fetch engine at class `prepare` (none with
//! `trees.prepare_prefetch = "none"`, where the first `Mount` opens the tree), its files are read
//! in the node's mount through the tree's post-read recheck, and when its fill is lost every source
//! that holds it is failed with the cause `tree-lost`, which the next `Mount` of each answers
//! `UNAVAILABLE` with, and the source is prepared again. A tree the evictor's admission refuses is
//! not placed: its `Mount` answers `UNAVAILABLE` with the reason.
//!
//! A tree placed from an older manifest format for want of a manifest is remembered (module
//! `missing`, at most 4096 trees): a preparation of it again reads that format at once and asks for
//! no manifest.
//!
//! The trees are served by the `fs` interface of the node's file, in this process, and the load
//! refuses a file with a `mount-provider` entry and no `fs` entry (`tierstore fs` is no longer a
//! process of its own, so a node of the earlier two-process layout would keep its `mountpoint`
//! with nothing behind it). A provider whose `served` flag is clear anyway, which no file makes,
//! answers every `Prepare` and `Mount` `UNAVAILABLE` with the reason `sources::no_fs` gives, and
//! answers no directory under the mount, so the agent's start fails `input-unavailable` saying so
//! instead of on a directory that is not there.
//! Every answer `UNAVAILABLE` counts once under its reason in
//! `tierstore_provider_unavailable_total{reason}` (`local_cache/provider_unavailable.rs`).
//!
//! The log says what a `Mount` waits on (module `waits`): a `Mount` still waiting after 5 s, and
//! one answered "not ready", with what its source's preparation does (asks for its manifest's size,
//! waits for its admission at a place in the queue, reads the tree's manifest, checks and places
//! the tree, opens its session) and for how long, and the numbers of the manifests held (the bytes
//! held of the budget, the preparations by what they do and those waiting for admission, each with
//! the age of the oldest; module `lists`); a `Mount` refused, and a call answered `UNAVAILABLE` for
//! any other reason, with the reason. Each condition has one line at most every 30 s on the cache's
//! clock, which says how many of it were not said since the line before.
//!
//! Every call is idempotent by its source. A preparation's calls of the store (the manifest, in the
//! format it has, and the roots) have no bound of their own: each is bounded by the store's client
//! (its `request_timeout`), and the reads end at once when their source is released. So a slow
//! store leaves the `Mount`s "not ready" while the agent asks, and a call the store fails fails the
//! preparation, which the next `Mount` starts again (module `prepare`).
//! A placement lasts `trees.ttl_max` from its preparation, or from the last `Mount` that answered
//! its directory, unless it is released, so a source an agent never released goes in its turn.

pub(in crate::server) mod check;
pub(super) mod config;
mod listener;
mod lists;
mod missing;
pub(in crate::server) mod names;
mod prepare;
mod roots;
mod service;
mod serving;
mod slots;
mod socket;
mod sources;
mod timings;
mod waits;

#[cfg(test)]
mod attempts_tests;
#[cfg(test)]
mod check_objects_tests;
#[cfg(test)]
mod check_tests;
#[cfg(test)]
mod check_upstream_tests;
#[cfg(test)]
mod content_addressed_tests;
#[cfg(test)]
mod handed_tests;
#[cfg(all(test, target_os = "linux"))]
mod held_ends_tests;
#[cfg(all(test, target_os = "linux"))]
mod held_restart_tests;
#[cfg(all(test, target_os = "linux"))]
mod inherited_tests;
#[cfg(test)]
mod listener_tests;
#[cfg(all(test, target_os = "linux"))]
mod lost_tests;
#[cfg(test)]
mod missing_tests;
#[cfg(test)]
mod mount_waits_tests;
#[cfg(test)]
mod names_tests;
#[cfg(test)]
mod prepare_apart_tests;
#[cfg(test)]
mod prepare_bound_tests;
#[cfg(test)]
mod prepare_image_tests;
#[cfg(test)]
mod prepare_lazy_tests;
#[cfg(test)]
mod prepare_list_tests;
#[cfg(test)]
mod prepare_lists_tests;
#[cfg(test)]
mod prepare_reads_tests;
#[cfg(test)]
mod prepare_slow_tests;
#[cfg(test)]
mod prepare_tests;
#[cfg(test)]
mod prepare_timed_tests;
#[cfg(test)]
mod prepare_turns_tests;
#[cfg(test)]
mod prepare_v2_tests;
#[cfg(test)]
mod release_tests;
#[cfg(test)]
mod renew_tests;
#[cfg(test)]
mod roots_tests;
#[cfg(test)]
mod serve_tests;
#[cfg(all(test, target_os = "linux"))]
mod served_handover_tests;
#[cfg(all(test, target_os = "linux"))]
mod served_release_tests;
#[cfg(all(test, target_os = "linux"))]
mod served_tests;
#[cfg(test)]
mod service_tests;
#[cfg(test)]
mod slots_tests;
#[cfg(test)]
mod sources_tests;
#[cfg(test)]
mod start_tests;
#[cfg(test)]
pub(in crate::server) mod testing;
#[cfg(test)]
mod timings_tests;
#[cfg(test)]
mod unavailable_tests;

use std::path::PathBuf;
use std::time::Duration;

pub(super) use listener::serve;
/// The refusals `tierstore mount` tells apart (`verbs/mount.rs`): a source prepared with another
/// ref, a tree the store does not have, and a tree that has expired.
pub(in crate::server) use prepare::NO_TREE_LIST;
pub(in crate::server) use roots::expired;
pub(in crate::server) use sources::ANOTHER_REF;
pub(super) use sources::Provider;

/// The mount of `tierstore fs` when the interface does not say: `fs.mountpoint`'s default.
pub(super) const DEFAULT_MOUNTPOINT: &str = "/run/tierstore/fs";

/// The bound of one call of the store that the tests' waits are made against: the 60 s of a
/// node's `fs.fetch_timeout` when its file does not say.
#[cfg(test)]
pub(super) const DEFAULT_FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a `Mount` waits for its tree before it answers "not ready": below the 30 s the contract
/// gives the call.
pub(super) const MOUNT_WAIT: Duration = Duration::from_secs(25);

/// How long a call waits for the cache's write role before it answers `UNAVAILABLE`
/// ([`Provider::writer`]): with [`MOUNT_WAIT`], below the 30 s the contract gives a `Mount`.
pub(super) const WRITER_WAIT: Duration = Duration::from_secs(4);

/// What a call of an instance that handed the node over to its successor is answered
/// (`UNAVAILABLE`), at once.
pub(super) const HANDED_OVER: &str =
    "this instance handed the node over to the one that took over; ask again";

/// What a call is answered (`UNAVAILABLE`) when the cache did not take the write role within
/// [`WRITER_WAIT`].
pub(super) const NO_WRITER: &str =
    "the cache is being handed over and has not taken the write role yet; ask again";

/// What a `Mount` of a source this process holds nothing of, and finds no placement of, is
/// answered (`UNAVAILABLE`): after a `Release`, the proof that the source's placement is gone.
pub(in crate::server) const NOT_PREPARED_HERE: &str = "the source is not prepared here";

/// The longest reason a refusal carries, in bytes, as the contract bounds it.
pub(super) const MAX_REASON_BYTES: usize = 256;

/// The settings of the provider, as the `mount-provider` interface makes them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProviderFlags {
    /// The path of the socket.
    pub socket: PathBuf,
    /// The mount of the node's file system, under which a source's directory is answered.
    pub mountpoint: PathBuf,
    /// Whether this process serves the file system at `mountpoint`: the node's file has an `fs`
    /// interface, which every file that loads with a provider has (the load refuses one without).
    /// A provider whose flag is clear answers every `Prepare` and `Mount` `UNAVAILABLE`.
    pub served: bool,
    /// The group that may use the socket, `params.client_group`: the socket is mode 0660 and of
    /// this group; with none it is mode 0600.
    pub client_group: Option<u32>,
}

/// Why a call is not answered with success: the three other answers of the contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ProviderError {
    /// The request is wrong in itself: `INVALID_ARGUMENT`.
    Invalid(String),
    /// What the request names cannot be used, now or later: `FAILED_PRECONDITION`.
    Refused(String),
    /// Not now: `UNAVAILABLE`, and the agent asks again.
    Unavailable(String),
}
