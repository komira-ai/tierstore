//! The verbs `tierstore mount` and `tierstore unmount` on Linux: a tree of the node's store shown
//! at a path by its id, through the node's mount service and a bind mount, or a link for a process
//! without `CAP_SYS_ADMIN` (`docs/design/trees-for-users.md`, sections 4.1 to 4.4).
//!
//! ```text
//! tierstore mount [--config <node file>] <id> <path>
//! tierstore unmount [--config <node file>] <path>
//! ```
//!
//! Both read the node file `--config` (by default the package's, as `tierstore tree`): the socket
//! and the file system mount of its `mount-provider` interface, `trees.ttl_max` and the private
//! folder of its `[content_addressed]` table. A file with no `mount-provider` interface is refused.
//! A person who is not root runs them when the interface's `client_group` is a group of theirs.
//!
//! **A bind or a link.** A bind mount needs `CAP_SYS_ADMIN`. A process without it
//! ([`Mounter::can_bind`]) makes `<path>` a symbolic link to the tree's directory instead, as on
//! macOS ([`Links`]), and says so: then `<path>` must not exist, where a bind needs an empty
//! directory, and every step below that binds, unbinds or looks whether the path is mounted makes,
//! removes or looks at the link (a link to a directory under the node's file system mount). A path
//! that is such a link is looked at as a link whoever runs, so that root's mount there is refused
//! as for a path mounted already.
//!
//! **The source.** Every call names the source of the path: the agent `tierstore-mount`, the run
//! `path.` and the first 32 hex digits of the SHA-256 of the path made absolute (its parent with
//! its links resolved, then its name), index 0 and attempt 0 ([`source_of`]). So `unmount` finds
//! the source of a path again with nothing kept on disk, and a sweep by jobscheduler's agent, which
//! releases only the sources of its own host id, leaves it alone: a host must not be named
//! `tierstore-mount`.
//!
//! **`mount`**, in this order:
//!
//! 1. `<path>` must be a directory, not a link to one, or the verb says `<path> does not exist`,
//!    `<path> is a link; ...` or `<path> is not a directory` and asks the service nothing; for a
//!    link, nothing may be at `<path>`, or it says `<path> exists; ...`. A path that is a mount
//!    already (for a link, a tree's link) is refused, `<path> has tree <id> mounted; unmount it
//!    first`, after one `Prepare` that names the tree its source holds, and nothing is released
//!    whatever that answers: the source is the running mount's.
//! 2. `Prepare` of the source with the ref `<folder>l/<id>`, read-only, asked again while it
//!    answers `UNAVAILABLE`. A source prepared with another tree's ref is refused by the service,
//!    and the verb says `<path> has tree <other id> mounted; unmount it first`, releasing nothing.
//! 3. For a bind, a path that is not empty is refused, `<path> is not an empty directory`, and the
//!    source released.
//! 4. `Prepare` and `Mount` again while either answers `UNAVAILABLE`, saying on standard error each
//!    new reason it waits on, until `Mount` answers the tree's directory under the node's mount.
//!    A refusal (`FAILED_PRECONDITION`) releases the source and leaves `<path>` as it was: a tree
//!    the store has no list of is `no tree <id> in this store`, an expired tree `tree <id> has
//!    expired`, any other `tree <id> is refused: <reason>`.
//! 5. The directory is bound at `<path>` ([`Mounter::bind`]); a bind refused releases the source
//!    and says `cannot mount at <path>: <error>`. Then it says `mounted <id> at <path>
//!    (read-only); stop with Ctrl-C or `tierstore unmount <path>``; for a link, `cannot link
//!    <path>: <error>`, then `linked <path> to tree <id> (read-only), not bind-mounted: this
//!    process has no CAP_SYS_ADMIN; stop with ...`.
//! 6. In the foreground: every [`WATCH`] it looks whether `<path>` is still mounted, and every
//!    third of `trees.ttl_max` it asks `Mount` again, which renews the placement's lease. A
//!    renewal not answered with the directory the bind shows removes the bind, says so, places the
//!    source again as in 4 and binds again, so the path never shows a placement that is gone. A
//!    path no longer mounted (`tierstore unmount` from another shell), at a look or after a
//!    renewal that failed, releases the source and ends.
//! 7. SIGTERM or SIGINT, at any step after 1: the bind, if made, is removed, the source released,
//!    and the verb says `unmounted <path>`. A bind that cannot be removed keeps the source, and
//!    the verb says so and exits 1: `tierstore unmount <path>` finishes it.
//!
//! **`unmount`** removes the mount at `<path>` if there is one, or else the link of a tree there,
//! then releases the source of the path, which succeeds also when the source was released already,
//! and says `unmounted <path>`. Any other file at `<path>` is left.
//!
//! Every message is on standard error, after `tierstore mount: ` or `tierstore unmount: `. The exit
//! status is 0 when the verb did what it says (a stop included), 2 for a command line it cannot
//! read (an id that is not 64 lower-case hex digits among them), and 1 for every other failure:
//! the mount service not there (`no mount service at <socket>: <cause>`), a socket the user may not
//! open (`cannot open <socket>: permission denied; ...`), and each refusal above. A source that
//! could not be released after a failure is said on a line of its own.

use std::cell::RefCell;
use std::ffi::OsString;
use std::future::Future;
use std::io::Write;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use sha2::{Digest as _, Sha256};
use tierstore_trees_api::provider::v1::Source;
use tonic::Code;

use super::mount_service::{Fault, Service};
use super::mount_system::{Links, Mounter};
use super::parsed;
use super::tree::{config_path, runtime};
use crate::server::config::{Host, PerRun, Settings};
use crate::server::config_load::content::content_addressed_of;
use crate::server::config_load::load;
use crate::server::provider::{ANOTHER_REF, NO_TREE_LIST, expired};
use crate::{ContentAddressed, Sleeper, TreeDigest};

/// The name of the verb that mounts a tree.
pub(super) const MOUNT: &str = "mount";
/// The name of the verb that unmounts it.
pub(super) const UNMOUNT: &str = "unmount";

/// The agent every source of the verbs names.
pub(super) const AGENT: &str = "tierstore-mount";

/// How often a mount looks whether its path is still mounted.
pub(super) const WATCH: Duration = Duration::from_secs(5);

/// The wait before the service is asked again after an `UNAVAILABLE`.
pub(super) const AGAIN: Duration = Duration::from_secs(1);

/// The hex digits of the path's SHA-256 a source's run takes.
const RUN_DIGITS: usize = 32;

/// The arguments of `tierstore mount`.
#[derive(Debug, Parser)]
#[command(
    about = "Mount a tree of the node's store at a path, read-only, and stay in the foreground until Ctrl-C, SIGTERM or `tierstore unmount <path>`; its source names the agent tierstore-mount, so no host may be called that"
)]
pub(super) struct MountArgs {
    /// The node's configuration file, whose `mount-provider` interface, `trees.ttl_max` and `[content_addressed]` folder the mount uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// The tree's id: 64 lower-case hex digits.
    #[arg(value_name = "ID", value_parser = parse_id)]
    id: TreeDigest,
    /// Where the tree is shown: an empty directory, bind-mounted; or, for a user without CAP_SYS_ADMIN, a path where nothing is, made a link to the tree's directory.
    #[arg(value_name = "PATH")]
    path: PathBuf,
}

/// The arguments of `tierstore unmount`.
#[derive(Debug, Parser)]
#[command(
    about = "Remove the mount `tierstore mount` made at a path and release its tree; it succeeds also when the tree was released already"
)]
pub(super) struct UnmountArgs {
    /// The node's configuration file, whose `mount-provider` interface the unmount uses; by default the package's node file (on Linux etc/tierstore/config.toml, on macOS usr/local/tierstore/etc/tierstore.toml, each from the root directory).
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
    /// The path the tree was mounted at.
    #[arg(value_name = "PATH")]
    path: PathBuf,
}

/// A tree's id: 64 lower-case hex digits.
fn parse_id(text: &str) -> Result<TreeDigest, String> {
    TreeDigest::from_hex(text).ok_or_else(|| format!("not a tree id: {text}"))
}

/// What the verbs read of the node file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Node {
    /// The socket of the `mount-provider` interface.
    pub socket: PathBuf,
    /// `trees.ttl_max`.
    pub ttl_max: Duration,
    /// The private folder, `[content_addressed]`.
    pub folder: ContentAddressed,
    /// The node's file system mount, under which the service answers a tree's directory.
    pub mountpoint: PathBuf,
}

impl Node {
    /// What the node file at `path` says.
    ///
    /// # Errors
    /// The file cannot be read, does not load, or has no `mount-provider` interface.
    pub(super) fn read(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|why| format!("{}: cannot read: {why}", path.display()))?;
        let folder =
            content_addressed_of(&text).map_err(|why| format!("{}: {why}", path.display()))?;
        let per_run = PerRun {
            drain_lb_wait: None,
            drain_deadline: None,
            state_dir: None,
            host: Host::SYSTEM,
        };
        let settings = load(path, per_run).map_err(|why| why.to_string())?;
        Self::of(path, settings, folder)
    }

    /// What the settings `settings` of the node file at `path` say, with its folder `folder`.
    ///
    /// # Errors
    /// The file has no `mount-provider` interface.
    pub(super) fn of(
        path: &Path,
        settings: Settings,
        folder: ContentAddressed,
    ) -> Result<Self, String> {
        let Settings::Cache(cache) = settings else {
            return Err(no_provider(path));
        };
        let provider = cache.provider.ok_or_else(|| no_provider(path))?;
        Ok(Self {
            socket: provider.socket,
            ttl_max: cache.trees.ttl_max,
            folder,
            mountpoint: provider.mountpoint,
        })
    }
}

/// The refusal of the node file at `path`, which has no mount service.
fn no_provider(path: &Path) -> String {
    format!(
        "no mount service: {} has no mount-provider interface, which a cache node that serves trees has",
        path.display()
    )
}

/// `path` made absolute without a look at the path itself, which may be a mount whose file
/// system does not answer: its parent with its links resolved, then its name.
///
/// # Errors
/// A path with no name (`/`, or one that ends in `..`), or a parent that cannot be resolved.
pub(super) fn absolute(path: &Path) -> Result<PathBuf, String> {
    let name = path
        .file_name()
        .ok_or_else(|| format!("{} names no directory", path.display()))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent =
        std::fs::canonicalize(parent).map_err(|why| format!("{}: {why}", path.display()))?;
    Ok(parent.join(name))
}

/// The source of the absolute path `path`: the agent [`AGENT`], the run `path.` and the first 32
/// hex digits of the SHA-256 of the path's bytes, index 0, attempt 0.
pub(super) fn source_of(path: &Path) -> Source {
    let digest = hex::encode(Sha256::digest(path.as_os_str().as_bytes()));
    Source {
        agent: AGENT.to_owned(),
        run: format!("path.{}", &digest[..RUN_DIGITS]),
        index: 0,
        attempt: 0,
    }
}

/// What a person is told of the refusal `why` of the tree `id` by `Mount`.
pub(super) fn refusal(id: &TreeDigest, why: &str) -> String {
    if why.starts_with(NO_TREE_LIST) {
        format!("no tree {id} in this store")
    } else if why == expired(id) {
        why.to_owned()
    } else {
        format!("tree {id} is refused: {why}")
    }
}

/// What a mount is run with besides its arguments.
pub(super) struct Rig<'r> {
    /// The node's mount service.
    pub service: &'r Service,
    /// The bind mounts, and whether this process may make them.
    pub mounter: &'r dyn Mounter,
    /// The waits: between the looks at the path, and before the service is asked again.
    pub sleeper: &'r dyn Sleeper,
}

/// Why a mount did not end as it was asked.
enum Failure {
    /// The path has a tree mounted, whose ref this is: nothing is released.
    Occupied(String),
    /// The source is released, and this is said.
    Released(String),
    /// The source is kept, for a bind is left at the path, and this is said.
    Kept(String),
}

/// One mount of the tree `id` at `path`, and what it says.
struct Mounting<'m, 'w> {
    rig: &'m Rig<'m>,
    /// What shows the tree at the path: the rig's bind mounts, or links.
    mounter: &'m dyn Mounter,
    /// Whether the tree is shown by a link.
    link: bool,
    folder: &'m ContentAddressed,
    id: TreeDigest,
    path: PathBuf,
    source: Source,
    reference: String,
    err: &'m RefCell<&'w mut dyn Write>,
}

impl Mounting<'_, '_> {
    /// Says `line` on standard error.
    fn say(&self, line: &str) {
        let _ = writeln!(self.err.borrow_mut(), "tierstore {MOUNT}: {line}");
    }

    /// Releases the source; a failure is said, and the source left to its lease.
    async fn release(&self) {
        if let Err(fault) = self.rig.service.release(&self.source).await {
            let why = self.rig.service.said(&fault);
            self.say(&format!(
                "the tree of {} was not released: {why}; `tierstore unmount {}` releases it",
                self.path.display(),
                self.path.display()
            ));
        }
    }

    /// Releases the source, and gives the failure `why`.
    async fn released(&self, why: String) -> Failure {
        self.release().await;
        Failure::Released(why)
    }

    /// Waits [`AGAIN`] before the service is asked again for `why`, which is said when it is not
    /// what was said last.
    async fn again(&self, why: String, last: &mut String) {
        if *last != why {
            self.say(&format!("waiting for the mount service: {why}"));
            *last = why;
        }
        self.rig.sleeper.sleep(AGAIN).await;
    }

    /// `Prepare` of the source, asked again while it answers `UNAVAILABLE`.
    async fn prepare(&self, last: &mut String) -> Result<(), Failure> {
        loop {
            match self
                .rig
                .service
                .prepare(&self.source, &self.reference)
                .await
            {
                Ok(()) => return Ok(()),
                Err(Fault::Answered(Code::Unavailable, why)) => self.again(why, last).await,
                Err(Fault::Answered(Code::FailedPrecondition, why)) => {
                    return Err(match why.strip_prefix(ANOTHER_REF) {
                        Some(key) => Failure::Occupied(key.to_owned()),
                        None => self.released(refusal(&self.id, &why)).await,
                    });
                }
                Err(Fault::Answered(Code::InvalidArgument, why)) => {
                    return Err(self.released(refusal(&self.id, &why)).await);
                }
                Err(fault) => {
                    let why = self.rig.service.said(&fault);
                    return Err(self.released(why).await);
                }
            }
        }
    }

    /// What a person is told of `failure`: a tree mounted at the path is named by its id.
    fn told(&self, failure: Failure) -> String {
        match failure {
            Failure::Occupied(key) => {
                let tree = self
                    .folder
                    .digest_of(&key)
                    .map_or(key, |digest| digest.to_string());
                format!(
                    "{} has tree {tree} mounted; unmount it first",
                    self.path.display()
                )
            }
            Failure::Released(why) | Failure::Kept(why) => why,
        }
    }

    /// The refusal of a path that is a mount already: one `Prepare` names the tree the path's
    /// source holds (its refusal carries the other ref; a success is this tree), and nothing is
    /// released whatever it answers, for the source is the running mount's.
    async fn occupied(&self) -> String {
        match self
            .rig
            .service
            .prepare(&self.source, &self.reference)
            .await
        {
            Err(Fault::Answered(Code::FailedPrecondition, why)) if why.starts_with(ANOTHER_REF) => {
                self.told(Failure::Occupied(why[ANOTHER_REF.len()..].to_owned()))
            }
            Err(Fault::Answered(Code::FailedPrecondition | Code::InvalidArgument, _)) | Ok(()) => {
                self.told(Failure::Occupied(self.reference.clone()))
            }
            Err(fault) => self.rig.service.said(&fault),
        }
    }

    /// `Prepare` and `Mount` of the source, asked again while either answers `UNAVAILABLE`: the
    /// directory of the tree.
    async fn place(&self) -> Result<PathBuf, Failure> {
        let mut last = String::new();
        loop {
            self.prepare(&mut last).await?;
            match self.rig.service.mount(&self.source).await {
                Ok(dir) => return Ok(dir),
                Err(Fault::Answered(Code::Unavailable, why)) => self.again(why, &mut last).await,
                Err(Fault::Answered(Code::FailedPrecondition | Code::InvalidArgument, why)) => {
                    return Err(self.released(refusal(&self.id, &why)).await);
                }
                Err(fault) => {
                    let why = self.rig.service.said(&fault);
                    return Err(self.released(why).await);
                }
            }
        }
    }

    /// Binds `dir` at the path, or links it there; a bind or link refused releases the source.
    async fn bind(&self, dir: &Path) -> Result<(), Failure> {
        match self.mounter.bind(dir, &self.path) {
            Ok(()) => Ok(()),
            Err(why) => {
                let shown = self.path.display();
                let why = if self.link {
                    format!("cannot link {shown}: {why}")
                } else {
                    format!("cannot mount at {shown}: {why}")
                };
                Err(self.released(why).await)
            }
        }
    }

    /// Whether the path is still mounted, or still the link of a tree; a table (or a path) that
    /// cannot be read is a failure, after which the caller removes the bind or link.
    fn mounted(&self) -> Result<bool, String> {
        self.mounter.mounted(&self.path).map_err(|why| {
            if self.link {
                format!("cannot read {}: {why}", self.path.display())
            } else {
                format!("cannot read the mount table: {why}")
            }
        })
    }

    /// Removes the bind, if the path is mounted, and releases the source, at a stop or after
    /// `failed`. A bind that cannot be removed keeps the source, so the path never shows a
    /// placement that is gone, and says so.
    async fn end(&self, failed: Option<String>) -> Result<(), String> {
        if let Err(why) = self.unbind() {
            return Err(failed.map_or(why.clone(), |failed| format!("{failed}; {why}")));
        }
        self.release().await;
        match failed {
            Some(why) => Err(why),
            None => {
                self.say(&format!("unmounted {}", self.path.display()));
                Ok(())
            }
        }
    }

    /// Removes the bind at the path, if there is one: a refusal is said with the source kept.
    fn unbind(&self) -> Result<(), String> {
        let unmounted = match self.mounter.mounted(&self.path) {
            Ok(false) => Ok(()),
            Ok(true) | Err(_) => self.mounter.unmount(&self.path),
        };
        unmounted.map_err(|why| {
            let shown = self.path.display();
            format!(
                "cannot unmount {shown}: {why}; the tree is kept until `tierstore unmount {shown}` releases it"
            )
        })
    }

    /// The end of a mount whose path another command unmounted: the source released, and said.
    async fn unmounted_elsewhere(&self) -> Result<(), String> {
        self.release().await;
        self.say(&format!(
            "{} was unmounted; the tree is released",
            self.path.display()
        ));
        Ok(())
    }

    /// The check of the path once the source is prepared: a path that is not empty is refused
    /// and the source released.
    async fn check_path(&self) -> Result<(), Failure> {
        let shown = self.path.display();
        let empty = std::fs::read_dir(&self.path)
            .map(|mut entries| entries.next().is_none())
            .map_err(|why| format!("{shown}: {why}"));
        match empty {
            Ok(true) => Ok(()),
            Ok(false) => Err(self
                .released(format!("{shown} is not an empty directory"))
                .await),
            Err(why) => Err(self.released(why).await),
        }
    }

    /// The tree placed and bound at the path: the directory bound. A link needs no check of the
    /// path here: its making refuses a path where something is.
    async fn mount(&self) -> Result<PathBuf, Failure> {
        self.prepare(&mut String::new()).await?;
        if !self.link {
            self.check_path().await?;
        }
        let dir = self.place().await?;
        self.bind(&dir).await?;
        Ok(dir)
    }

    /// The tree placed again and bound again after a renewal answered `answer`.
    async fn again_after(&self, answer: &str) -> Result<PathBuf, Failure> {
        let shown = self.path.display();
        self.say(&format!(
            "the renewal of {shown} was answered {answer}; mounting it again"
        ));
        self.unbind().map_err(Failure::Kept)?;
        let dir = self.place().await?;
        self.bind(&dir).await?;
        Ok(dir)
    }

    /// The renewal of the placement, every `renew_every`, and the looks at the path, every
    /// [`WATCH`], until `stop`, until the path is no longer mounted, or until a failure.
    async fn hold(
        &self,
        mut dir: PathBuf,
        renew_every: Duration,
        stop: impl Future<Output = ()>,
    ) -> Result<(), String> {
        let mut stop = pin!(stop);
        let looks = (renew_every.as_millis() / WATCH.as_millis()).max(1);
        loop {
            for _ in 0..looks {
                tokio::select! {
                    biased;
                    () = &mut stop => return self.end(None).await,
                    () = self.rig.sleeper.sleep(WATCH) => {}
                }
                match self.mounted() {
                    Ok(true) => {}
                    Ok(false) => return self.unmounted_elsewhere().await,
                    Err(why) => return self.end(Some(why)).await,
                }
            }
            let renewed = tokio::select! {
                biased;
                () = &mut stop => return self.end(None).await,
                renewed = self.rig.service.mount(&self.source) => renewed,
            };
            let answer = match renewed {
                Ok(renewed) if renewed == dir => continue,
                Ok(other) => format!("with another directory, {}", other.display()),
                Err(fault) => self.rig.service.said(&fault),
            };
            // A renewal that failed because another command unmounted the path and released the
            // source while it was asked is that unmount, not a lost placement.
            match self.mounted() {
                Ok(true) => {}
                Ok(false) => return self.unmounted_elsewhere().await,
                Err(why) => return self.end(Some(why)).await,
            }
            let placed = tokio::select! {
                biased;
                () = &mut stop => return self.end(None).await,
                placed = self.again_after(&answer) => placed,
            };
            dir = placed.map_err(|failure| self.told(failure))?;
        }
    }
}

/// `tierstore mount` of the tree `id` at `path` on the node `node`, with `rig`, until `stop`:
/// what it says on `err`, or why it failed.
pub(super) async fn mount(
    node: &Node,
    id: TreeDigest,
    path: &Path,
    rig: &Rig<'_>,
    stop: impl Future<Output = ()>,
    err: &mut dyn Write,
) -> Result<(), String> {
    let path = absolute(path)?;
    let shown = path.display();
    let links = Links {
        mount: node.mountpoint.clone(),
    };
    // A path that is a tree's link (a mount a process without CAP_SYS_ADMIN made) is looked at as
    // a link whoever runs, so that it is refused as a mount there.
    let link = !rig.mounter.can_bind() || links.mounted(&path).unwrap_or(false);
    if !link {
        check_bind_path(&path)?;
    }
    let err = RefCell::new(err);
    let mounting = Mounting {
        rig,
        mounter: if link { &links } else { rig.mounter },
        link,
        folder: &node.folder,
        id,
        source: source_of(&path),
        reference: node.folder.object_key(&id.to_string()),
        path: path.clone(),
        err: &err,
    };
    match mounting.mounted() {
        Ok(false) => {}
        Ok(true) => return Err(mounting.occupied().await),
        Err(why) => return Err(why),
    }
    if link && std::fs::symlink_metadata(&path).is_ok() {
        return Err(format!(
            "{shown} exists; without CAP_SYS_ADMIN the tree is shown by a link, which is made only where nothing is"
        ));
    }
    let mut stop = pin!(stop);
    let mounted = tokio::select! {
        biased;
        () = &mut stop => {
            mounting.release().await;
            mounting.say(&format!("stopped before {shown} was mounted; the tree is released"));
            return Ok(());
        }
        mounted = mounting.mount() => mounted,
    };
    let dir = mounted.map_err(|failure| mounting.told(failure))?;
    let made = if link {
        format!(
            "linked {shown} to tree {id} (read-only), not bind-mounted: this process has no CAP_SYS_ADMIN"
        )
    } else {
        format!("mounted {id} at {shown} (read-only)")
    };
    mounting.say(&format!(
        "{made}; stop with Ctrl-C or `tierstore unmount {shown}`"
    ));
    mounting.hold(dir, node.ttl_max / 3, stop).await
}

/// The check of a path a tree is bound at: a directory, not a link to one.
fn check_bind_path(path: &Path) -> Result<(), String> {
    let shown = path.display();
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(meta) if meta.is_symlink() => {
            Err(format!("{shown} is a link; name the directory it links to"))
        }
        Ok(_) => Err(format!("{shown} is not a directory")),
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
            Err(format!("{shown} does not exist"))
        }
        Err(why) => Err(format!("{shown}: {why}")),
    }
}

/// `tierstore unmount` of `path` on the node whose mount service is `service` and whose file
/// system mount is `mountpoint`: what it says on `err`, or why it failed.
pub(super) async fn unmount(
    service: &Service,
    mounter: &dyn Mounter,
    mountpoint: &Path,
    path: &Path,
    err: &mut dyn Write,
) -> Result<(), String> {
    let path = absolute(path)?;
    let shown = path.display();
    let links = Links {
        mount: mountpoint.to_owned(),
    };
    let bound = mounter
        .mounted(&path)
        .map_err(|why| format!("cannot read the mount table: {why}"))?;
    let shown_by: Option<&dyn Mounter> = if bound {
        Some(mounter)
    } else if links
        .mounted(&path)
        .map_err(|why| format!("cannot read {shown}: {why}"))?
    {
        Some(&links)
    } else {
        None
    };
    if let Some(shown_by) = shown_by {
        shown_by
            .unmount(&path)
            .map_err(|why| format!("cannot unmount {shown}: {why}"))?;
    }
    service
        .release(&source_of(&path))
        .await
        .map_err(|fault| service.said(&fault))?;
    writeln!(err, "tierstore {UNMOUNT}: unmounted {shown}")
        .map_err(|why| format!("writing the output: {why}"))
}

/// What a run of either verb is given besides its arguments: its mounts, its waits and its stop.
pub(super) struct Knobs<'k, S> {
    /// The bind mounts.
    pub mounter: &'k dyn Mounter,
    /// The waits.
    pub sleeper: &'k dyn Sleeper,
    /// What ends a mount: SIGTERM or SIGINT in the process.
    pub stop: S,
}

/// The exit status of `tierstore mount <args>`, run with `knobs`.
pub(super) fn run_mount_with<S: Future<Output = ()>>(
    args: &[OsString],
    out: &mut dyn Write,
    err: &mut dyn Write,
    knobs: Knobs<'_, S>,
) -> ExitCode {
    let args = match parsed::<MountArgs>(MOUNT, args, out, err) {
        Ok(args) => args,
        Err(status) => return status,
    };
    let done = Node::read(&config_path(args.config.clone())).and_then(|node| {
        let service = Service {
            socket: node.socket.clone(),
        };
        let rig = Rig {
            service: &service,
            mounter: knobs.mounter,
            sleeper: knobs.sleeper,
        };
        block_on(mount(&node, args.id, &args.path, &rig, knobs.stop, err))
    });
    finished(MOUNT, done, err)
}

/// The exit status of `tierstore unmount <args>`, with `mounter`.
pub(super) fn run_unmount_with(
    args: &[OsString],
    out: &mut dyn Write,
    err: &mut dyn Write,
    mounter: &dyn Mounter,
) -> ExitCode {
    let args = match parsed::<UnmountArgs>(UNMOUNT, args, out, err) {
        Ok(args) => args,
        Err(status) => return status,
    };
    let done = Node::read(&config_path(args.config.clone())).and_then(|node| {
        let service = Service {
            socket: node.socket,
        };
        block_on(unmount(
            &service,
            mounter,
            &node.mountpoint,
            &args.path,
            err,
        ))
    });
    finished(UNMOUNT, done, err)
}

/// Runs `work` to its end on a runtime of its own.
fn block_on<T>(work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    runtime()?.block_on(work)
}

/// The exit status of the verb `verb` whose result is `done`: 0, or 1 with the reason on `err`.
fn finished(verb: &str, done: Result<(), String>, err: &mut dyn Write) -> ExitCode {
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            let _ = writeln!(err, "tierstore {verb}: {why}");
            ExitCode::from(1)
        }
    }
}

/// Resolves at the first SIGTERM or SIGINT of the process, or never if they cannot be watched.
async fn signalled() {
    use tokio::signal::unix::{SignalKind, signal};
    match (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) {
        (Ok(mut term), Ok(mut int)) => {
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
        }
        _ => std::future::pending().await,
    }
}

/// The exit status of `tierstore mount <args>`: the mounts of the system, the runtime's waits,
/// and SIGTERM or SIGINT.
pub(super) fn run_mount(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    let knobs = Knobs {
        mounter: &super::mount_system::System,
        sleeper: &crate::TokioSleeper,
        stop: signalled(),
    };
    run_mount_with(args, out, err, knobs)
}

/// The exit status of `tierstore unmount <args>`, with the mounts of the system.
pub(super) fn run_unmount(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    run_unmount_with(args, out, err, &super::mount_system::System)
}

#[cfg(test)]
#[path = "mount_tests.rs"]
mod tests;
