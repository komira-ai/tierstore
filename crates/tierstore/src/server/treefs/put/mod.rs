//! The put directory, `<mountpoint>/put/`: the core that the FUSE frontend (Linux, `put_fs.rs`)
//! serves and the NFS frontend (macOS) will share, with no protocol in it. A file a job writes under
//! `put/<key prefix>/` is staged in the staged-file store ([`store`]), and its commit, a `rename` of
//! a `.part` name to a final name, hands over the staged file, its key and its SHA-256, which are put
//! upstream through the cache's put of a staged file ([`upload`]); the answer is then recorded.
//! [`space`] is the namespace of inode numbers over the store that a frontend answers from, and
//! [`carry`] what it hands a successor; [`config`] is the `put` params of the `fs` interface.
//!
//! The rules, from the design of the put directory (its interfaces, its failure and GC rules and its
//! security); the store knows nothing of what the objects hold:
//!
//! - Only a directory under one of the allowed key prefixes takes files ([`names::PutDir`]); its
//!   components are UTF-8 names of 1 to 255 bytes, never `.` or `..`, and at most
//!   [`names::MAX_DEPTH`] of them; a key is at most [`names::MAX_KEY_BYTES`] bytes.
//! - A job creates only `.part` names (create-only), writes them, and either removes one (the
//!   abort) or renames it. A rename to another `.part` name is a change of the name alone, which
//!   records the expected digest when the new name is `<dst>.sha256-<64 hex>.part`. A rename to a
//!   name that is not `.part` is the commit: it is refused while a handle of the file is open, and
//!   the bytes must hash to the expected digest of the source name, if it has one.
//! - The bytes go to a file of the stage directory named by an internal number, never by the key,
//!   so that a file system that folds case cannot merge two keys. A SHA-256 runs inline while the
//!   writes are sequential; any other write makes the digest unknown, and the commit reads the file
//!   once to hash it.
//! - What is staged, renamed, committed and removed is appended to a journal in the stage directory
//!   ([`journal`]), which a start replays ([`replay`]), so that a restarted process serves the
//!   staged files of the one before. A committed name stays visible for a while, for the job's
//!   `stat`, with no bytes.
//! - Quotas: a create is refused (`ENOSPC`) while the stage's volume has less free space than set,
//!   and (`EDQUOT`) when the directory holds as many names as allowed; a write that would take an
//!   object or a directory over its bytes is refused (`EFBIG`, `EDQUOT`). Each limit is unset by
//!   default.
//! - Room: the stage's volume is the cache's, whose objects may be evicted to make room. A create
//!   that finds less free space than set, and a write that finds the volume full, first ask the
//!   cache for it (`LocalCache::make_room`: the free space set, or the write's bytes past it) and
//!   look again once; only then are they refused. The staged bytes are no object of the cache,
//!   which never evicts them.
//! - Bounds ([`bounds`]): the store holds at most 131,072 staged files (a create past it is `EDQUOT`)
//!   and the committed names the process's memory allows (a commit past it evicts the oldest), both
//!   budgets of the store's resource manager ([`store_limits`]), the kernel is told of at most the
//!   directories the process's memory and descriptors allow (a new one past it lets go of the least
//!   recently named that may go; both bounds are derived at start, `server/limits_tables.rs`), and
//!   a listing gives at most 4096 entries a call.
//! - The sweep ([`sweep`]) removes the staged files older than the stage TTL, the committed names
//!   older than the committed TTL, and the files a start found with no journal entry, ten minutes
//!   after that start; above 90% of the budget of committed names it evicts the oldest down to 80%.
//!
//! [`error::PutError::errno`] is the errno a frontend answers for each refusal.

mod bounds;
#[cfg(any(target_os = "linux", test))]
pub(in crate::server) mod carry;
#[cfg(any(target_os = "linux", test))]
mod changes;
mod commit;
mod compact;
pub(in crate::server) mod config;
mod error;
mod hasher;
mod journal;
#[cfg(any(target_os = "linux", test))]
mod let_go;
mod names;
mod replay;
#[cfg(any(target_os = "linux", test))]
pub(in crate::server) mod space;
mod store;
pub(in crate::server) mod store_limits;
mod sweep;
#[cfg(any(target_os = "linux", test))]
mod upload;

#[cfg(target_os = "linux")]
pub(in crate::server) use error::OpenError;
pub(in crate::server) use names::{PutDir, check_component};
pub(in crate::server) use store::PutSettings;
#[cfg(target_os = "linux")]
pub(in crate::server) use store::StagedStore;
#[cfg(target_os = "linux")]
pub(in crate::server) use upload::Uploader;

#[cfg(test)]
mod compact_tests;
#[cfg(test)]
mod error_tests;
#[cfg(test)]
mod hasher_tests;
#[cfg(test)]
mod journal_tests;
#[cfg(test)]
mod let_go_tests;
#[cfg(test)]
mod names_tests;
#[cfg(test)]
mod replay_tests;
#[cfg(test)]
pub(in crate::server::treefs) mod room_tests;
#[cfg(test)]
mod store_bounds_tests;
#[cfg(test)]
mod store_commit_tests;
#[cfg(test)]
mod store_frontend_tests;
#[cfg(test)]
mod store_index_tests;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod sweep_tests;
#[cfg(test)]
pub(in crate::server::treefs) mod testing;
