//! `tierstore cache-volume --config <file>`: makes or takes the file system the cache directory is
//! on, as `[local_cache.volume]` of the file says (`config_volume.rs`, beside `config_cache.rs`), and makes the cache
//! directory on it, owned by the service's account. The unit `tierstore-cache-volume.service` of
//! the Debian and RPM packages runs it as root, before an instance starts (the instance template
//! has `Requires=` and `After=` of it), once a boot: so that an instance never starts with its
//! cache on the root file system, and never finds its cache directory owned by root.
//!
//! ```text
//! tierstore cache-volume --config <file>
//! ```
//!
//! What a run does, in order:
//!
//! 1. A file with no `[local_cache.volume]` has nothing to do: exit 0.
//! 2. It reads the host's mounts (`/proc/self/mountinfo`). One mount at the volume's `mount`, of
//!    `xfs` or `ext4`, is taken as it is: nothing is made, attached or mounted. A mount there of
//!    any other file system fails, and so do two or more (a file system stacked on another), and so
//!    does a mount between the volume's mount and the cache directory, or at the cache directory,
//!    which the cache would be on instead.
//! 3. With nothing mounted there, a volume with no `image` fails: the host's own mount (a
//!    partition) is missing. The mount point is made first (root's, mode 0755) when it is not
//!    there, and one that is not a directory fails before anything else is made. An image that
//!    is not there is made: a sparse file of `size` bytes,
//!    formatted with `mkfs.xfs` (4 KiB sectors, so that it mounts over a loop device of either
//!    sector size), both under a name of its own (`<image>.making`) that is renamed to the image
//!    only once it is formatted, so a run that stops halfway leaves no image without a file
//!    system. An image that is there and is not `size` bytes fails: an image is never resized,
//!    formatted again or deleted. The image is attached to a loop device with direct I/O
//!    (`losetup --direct-io=on`; a loop device it is attached to already is used, with direct I/O
//!    turned on when it is off, and one that still has none fails), so that the cache's writes
//!    are not buffered a second time in the page cache; the device is mounted at `mount` with
//!    `noatime`.
//! 4. The cache directory, `local_cache.path`, below the mount: one that is not there is made,
//!    owned by the account `tierstore` and its group, mode 0750 (under a name of its own that is
//!    renamed into place, so that it is never there owned by root), with each directory between
//!    the mount and it made root's, mode 0755; the mount's root stays as it is, root's. One that is
//!    there and is owned by `tierstore` is taken as it is, with what it holds. One owned by anyone
//!    else fails, naming the path and the owner: the verb never changes the owner of anything that
//!    is there. A link, or anything but a directory, on the way fails too.
//!
//! A run holds [`LOCK`] locked while it works, and fails at once when another run holds it. A
//! `mount` with a link on its path fails too: the host's list of mounts names the path a link
//! leads to, so the verb would not see a mount that is there. A second run on a host where the
//! first one ran changes nothing. Each thing done or found is a
//! line on standard output; a failure is a line on standard error and exit status 1, and a usage
//! error or a file that does not load exit status 2. Programs are run by the path they are found
//! at in [`PROGRAM_DIRS`], never through a shell.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;

use super::parsed;
use crate::server::config_cache::config_volume::{Image, MKFS_XFS, Volume, volume_in};
use crate::server::update_hook::machine::{Call, HostLookup, PROGRAM_DIRS, Runner, SystemRunner};
use crate::server::update_hook::{Lookup, SERVICE_ACCOUNT};

/// The name of the verb.
pub(super) const VERB: &str = super::CACHE_VOLUME;

/// The file systems a mount the verb takes may be.
const ACCEPTED: [&str; 2] = ["xfs", "ext4"];

/// The program that attaches an image to a loop device.
const LOSETUP: &str = "losetup";
/// The program that mounts the loop device.
const MOUNT: &str = "mount";

/// The longest `mkfs.xfs` of a new image may run: a sparse image is formatted in seconds.
const MKFS_TIMEOUT: Duration = Duration::from_secs(600);
/// The longest a `losetup` may run.
const LOSETUP_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest the `mount` may run.
const MOUNT_TIMEOUT: Duration = Duration::from_secs(120);

/// The mode of the cache directory the verb makes.
const CACHE_MODE: u32 = 0o750;
/// The mode of the mount point and of a directory between it and the cache directory.
const DIR_MODE: u32 = 0o755;
/// The mode of a new image.
const IMAGE_MODE: u32 = 0o600;

/// The file a run holds locked while it works, so that two runs (the unit and one by hand) never
/// make, attach or mount at once.
const LOCK: &str = "/run/tierstore-cache-volume.lock";

/// What the verb takes.
#[derive(Debug, Parser)]
#[command(
    name = "tierstore cache-volume",
    about = "Make or take the file system of the cache directory ([local_cache.volume]) and the directory on it"
)]
pub(super) struct Args {
    /// The node's configuration file.
    #[arg(long)]
    config: PathBuf,
}

/// The machine the verb works on.
pub(super) struct Machine<'a> {
    /// The root the host's files are under (`/` on a host): the paths of the file, the mounts the
    /// host lists and the account are read under it.
    pub root: PathBuf,
    /// What runs the programs.
    pub runner: &'a dyn Runner,
}

/// One mount of the host's list.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Mounted {
    /// Where it is mounted.
    point: PathBuf,
    /// Its file system.
    fstype: String,
}

/// The exit status of `tierstore cache-volume <args>` on this machine.
pub(super) fn run(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    let args = match parsed::<Args>(VERB, args, out, err) {
        Ok(args) => args,
        Err(code) => return code,
    };
    let machine = Machine {
        root: PathBuf::from("/"),
        runner: &SystemRunner,
    };
    run_on(&machine, &args.config, out, err)
}

/// The exit status of the verb for the file `config` on `machine`: what it did on `out`, why it
/// failed on `err`.
pub(super) fn run_on(
    machine: &Machine<'_>,
    config: &Path,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> ExitCode {
    let volume = match read(config) {
        Ok(Some(volume)) => volume,
        Ok(None) => {
            let _ = writeln!(
                out,
                "{} has no [local_cache.volume]: nothing to do",
                config.display()
            );
            return ExitCode::SUCCESS;
        }
        Err(why) => {
            let _ = writeln!(err, "tierstore {VERB}: {why}");
            return ExitCode::from(2);
        }
    };
    let mut said = Vec::new();
    let done = machine
        .lock()
        .and_then(|_held| machine.make_ready(&volume, &mut said));
    for line in &said {
        let _ = writeln!(out, "{line}");
    }
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            let _ = writeln!(err, "tierstore {VERB}: {why}");
            ExitCode::from(1)
        }
    }
}

/// The volume of the file `config`, none for a file without one.
fn read(config: &Path) -> Result<Option<Volume>, String> {
    let text = fs::read_to_string(config)
        .map_err(|error| format!("reading {}: {error}", config.display()))?;
    volume_in(&text).map_err(|error| format!("{}: {error}", config.display()))
}

impl Machine<'_> {
    /// `path`, absolute on the host, below the root.
    fn at(&self, path: &Path) -> PathBuf {
        self.root.join(path.strip_prefix("/").unwrap_or(path))
    }

    /// The lock of a run: [`LOCK`], held until what is returned is dropped.
    fn lock(&self) -> Result<File, String> {
        let path = self.at(Path::new(LOCK));
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(IMAGE_MODE)
            .open(&path)
            .map_err(|error| format!("opening the lock {LOCK}: {error}"))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => Err(format!(
                "another run of tierstore {VERB} holds {LOCK}: it makes the volume, and this run \
                 does nothing"
            )),
            Err(std::fs::TryLockError::Error(error)) => Err(format!("locking {LOCK}: {error}")),
        }
    }

    /// Fails when a directory on the path of the volume's mount is a link.
    fn no_link_to_mount(&self, volume: &Volume) -> Result<(), String> {
        for dir in volume
            .mount
            .ancestors()
            .filter(|dir| dir.parent().is_some())
        {
            // A path that cannot be looked at is named by the step that needs it.
            if let Ok(meta) = fs::symlink_metadata(self.at(dir))
                && meta.file_type().is_symlink()
            {
                return Err(format!(
                    "{} is a link: [local_cache.volume] mount must be the path the host mounts \
                     at, with no link on it",
                    dir.display()
                ));
            }
        }
        Ok(())
    }

    /// Makes or takes the file system of `volume` and its cache directory, saying in `said` what
    /// it did.
    fn make_ready(&self, volume: &Volume, said: &mut Vec<String>) -> Result<(), String> {
        let mount = self.at(&volume.mount);
        let cache = self.at(&volume.cache);
        self.no_link_to_mount(volume)?;
        let mounts = self.mounts()?;
        let here: Vec<&Mounted> = mounts.iter().filter(|m| m.point == mount).collect();
        match here.as_slice() {
            [] => self.mount_image(volume, &mount, said)?,
            [one] if ACCEPTED.contains(&one.fstype.as_str()) => said.push(format!(
                "{} is mounted ({}): taken as it is",
                volume.mount.display(),
                one.fstype
            )),
            [one] => {
                return Err(format!(
                    "{} is a mount of {}, which is not {}: the cache is not put on it",
                    volume.mount.display(),
                    one.fstype,
                    ACCEPTED.join(" or ")
                ));
            }
            stacked => {
                let types: Vec<&str> = stacked.iter().map(|m| m.fstype.as_str()).collect();
                return Err(format!(
                    "{} has {} file systems mounted on it, one on another ({}): unmount all but \
                     the volume's",
                    volume.mount.display(),
                    stacked.len(),
                    types.join(", ")
                ));
            }
        }
        if let Some(inner) = mounts.iter().find(|m| {
            m.point != mount && m.point.starts_with(&mount) && cache.starts_with(&m.point)
        }) {
            return Err(format!(
                "a file system ({}) is mounted at {}, between the volume's mount and the cache \
                 directory {}, which would be on it instead",
                inner.fstype,
                inner.point.display(),
                volume.cache.display()
            ));
        }
        self.cache_directory(volume, said)
    }

    /// The host's mounts, as `/proc/self/mountinfo` under the root lists them.
    fn mounts(&self) -> Result<Vec<Mounted>, String> {
        let path = self.at(Path::new("/proc/self/mountinfo"));
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("reading the mounts, {}: {error}", path.display()))?;
        Ok(mounts_in(&text))
    }

    /// Attaches the image of `volume` and mounts it at `mount` (the mount under the root), making
    /// the image first when it is not there.
    fn mount_image(
        &self,
        volume: &Volume,
        mount: &Path,
        said: &mut Vec<String>,
    ) -> Result<(), String> {
        let Some(image) = &volume.image else {
            return Err(format!(
                "nothing is mounted at {} and [local_cache.volume] names no image: the host's own \
                 mount of it (its partition, in the host's fstab) is missing",
                volume.mount.display()
            ));
        };
        // Before anything is made: a mount point that cannot be leaves no image or loop behind.
        self.mount_point(volume, mount, said)?;
        let file = self.at(&image.path);
        match fs::symlink_metadata(&file) {
            Err(error) if matches!(error.kind(), ErrorKind::NotFound) => {
                self.make_image(image, &file, said)?;
            }
            Err(error) => return Err(format!("{}: {error}", image.path.display())),
            Ok(meta) if !meta.file_type().is_file() => {
                return Err(format!(
                    "{} is not a regular file: it is not taken as the image",
                    image.path.display()
                ));
            }
            Ok(meta) if meta.len() != image.size => {
                return Err(format!(
                    "the image {} is {} bytes and [local_cache.volume] says {}: an image is never \
                     resized; give its size, or move it away for a new one",
                    image.path.display(),
                    meta.len(),
                    image.size
                ));
            }
            Ok(_) => said.push(format!(
                "the image {} is there ({} bytes): taken as it is",
                image.path.display(),
                image.size
            )),
        }
        let device = self.attach(&file, said)?;
        let mounter = self.program(MOUNT)?;
        let point = mount.display().to_string();
        self.call(
            &mounter,
            &[
                "-t",
                "xfs",
                "-o",
                "noatime",
                device.as_str(),
                point.as_str(),
            ],
            MOUNT_TIMEOUT,
        )?;
        said.push(format!(
            "mounted {device} at {} (xfs, noatime)",
            volume.mount.display()
        ));
        Ok(())
    }

    /// Makes the image `image` at `file`: a sparse file of its size, formatted, under a name of
    /// its own that is renamed to `file` once it is formatted.
    fn make_image(&self, image: &Image, file: &Path, said: &mut Vec<String>) -> Result<(), String> {
        let mkfs = self.program(MKFS_XFS)?;
        let mut name = file.as_os_str().to_owned();
        name.push(".making");
        let making = PathBuf::from(name);
        let fault =
            |what: &str, error: std::io::Error| format!("{what} {}: {error}", making.display());
        if let Err(error) = fs::remove_file(&making)
            && !matches!(error.kind(), ErrorKind::NotFound)
        {
            return Err(fault("removing the image a run left halfway made,", error));
        }
        let made = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(IMAGE_MODE)
            .open(&making)
            .map_err(|error| fault("making", error))?;
        made.set_len(image.size)
            .and_then(|()| made.sync_all())
            .map_err(|error| fault("sizing", error))?;
        drop(made);
        let path = making.display().to_string();
        self.call(
            &mkfs,
            &["-q", "-s", "size=4096", path.as_str()],
            MKFS_TIMEOUT,
        )?;
        fs::rename(&making, file).map_err(|error| fault("renaming", error))?;
        // The directory of the image (an absolute path has one), so the rename is on the disk.
        let parent = file.parent().unwrap_or(file);
        File::open(parent)
            .and_then(|dir| dir.sync_all())
            .map_err(|error| format!("syncing {}: {error}", parent.display()))?;
        said.push(format!(
            "made the image {} ({} bytes, sparse) and formatted it with {MKFS_XFS}",
            image.path.display(),
            image.size
        ));
        Ok(())
    }

    /// The loop device the image `file` is attached to, with direct I/O: attached now when it is
    /// on none, its direct I/O turned on when it is off.
    fn attach(&self, file: &Path, said: &mut Vec<String>) -> Result<String, String> {
        let losetup = self.program(LOSETUP)?;
        let mut loops = self.loops(&losetup, file)?;
        if loops.is_empty() {
            let path = file.display().to_string();
            self.call(
                &losetup,
                &["--find", "--show", "--direct-io=on", path.as_str()],
                LOSETUP_TIMEOUT,
            )?;
            loops = self.loops(&losetup, file)?;
        }
        let (device, direct) = match loops.as_slice() {
            [(device, direct)] => (device.clone(), *direct),
            [] => {
                return Err(format!(
                    "{LOSETUP} attached {} to no loop device",
                    file.display()
                ));
            }
            several => {
                let names: Vec<&str> = several.iter().map(|(name, _)| name.as_str()).collect();
                return Err(format!(
                    "{} is attached to {} loop devices ({}): detach all but one",
                    file.display(),
                    several.len(),
                    names.join(", ")
                ));
            }
        };
        if !direct {
            self.call(
                &losetup,
                &["--direct-io=on", device.as_str()],
                LOSETUP_TIMEOUT,
            )?;
            let now = self.loops(&losetup, file)?;
            if !now.iter().any(|(name, on)| *name == device && *on) {
                return Err(format!(
                    "{device}, the loop device of {}, has no direct I/O after {LOSETUP} \
                     --direct-io=on: the cache's writes would be buffered twice",
                    file.display()
                ));
            }
        }
        said.push(format!(
            "{} is attached to {device} with direct I/O",
            file.display()
        ));
        Ok(device)
    }

    /// The loop devices the image `file` is attached to, each with whether it has direct I/O.
    fn loops(&self, losetup: &Path, file: &Path) -> Result<Vec<(String, bool)>, String> {
        let path = file.display().to_string();
        let listed = self.call(
            losetup,
            &[
                "--noheadings",
                "--output",
                "NAME,DIO",
                "--associated",
                path.as_str(),
            ],
            LOSETUP_TIMEOUT,
        )?;
        Ok(listed
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                let name = words.next()?;
                Some((name.to_owned(), words.next() == Some("1")))
            })
            .collect())
    }

    /// Makes the mount point `mount` when nothing is there; fails when what is there is not a
    /// directory.
    fn mount_point(
        &self,
        volume: &Volume,
        mount: &Path,
        said: &mut Vec<String>,
    ) -> Result<(), String> {
        match fs::symlink_metadata(mount) {
            Ok(meta) if meta.file_type().is_dir() => Ok(()),
            Ok(_) => Err(format!(
                "{} is not a directory: nothing is mounted on it",
                volume.mount.display()
            )),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound) => {
                fs::create_dir_all(mount)
                    .and_then(|()| fs::set_permissions(mount, Permissions::from_mode(DIR_MODE)))
                    .map_err(|error| format!("making {}: {error}", volume.mount.display()))?;
                said.push(format!("made the mount point {}", volume.mount.display()));
                Ok(())
            }
            Err(error) => Err(format!("{}: {error}", volume.mount.display())),
        }
    }

    /// Makes the cache directory of `volume` owned by the service's account, or takes the one
    /// that account owns.
    fn cache_directory(&self, volume: &Volume, said: &mut Vec<String>) -> Result<(), String> {
        let accounts = self.accounts()?;
        let (uid, gid) = accounts
            .iter()
            .find(|(name, _, _)| name == SERVICE_ACCOUNT)
            .map(|(_, uid, gid)| (*uid, *gid))
            .ok_or_else(|| {
                format!(
                    "/etc/passwd has no account {SERVICE_ACCOUNT}, which the cache directory is \
                     made for: the package's postinst makes it with systemd-sysusers"
                )
            })?;
        let below: Vec<&Path> = volume
            .cache
            .ancestors()
            .skip(1)
            .take_while(|dir| *dir != volume.mount.as_path())
            .collect();
        for dir in below.into_iter().rev() {
            self.between(dir, said)?;
        }
        let cache = self.at(&volume.cache);
        let shown = volume.cache.display();
        match fs::symlink_metadata(&cache) {
            Ok(meta) if !meta.file_type().is_dir() => Err(format!(
                "the cache directory {shown} is not a directory (a link or a file)"
            )),
            Ok(meta) if meta.uid() == uid => {
                said.push(format!(
                    "the cache directory {shown} is {SERVICE_ACCOUNT}'s: taken as it is"
                ));
                Ok(())
            }
            Ok(meta) => {
                let owner = accounts
                    .iter()
                    .find(|(_, id, _)| *id == meta.uid())
                    .map_or_else(
                        || format!("user {}", meta.uid()),
                        |(name, id, _)| format!("{name} (user {id})"),
                    );
                Err(format!(
                    "the cache directory {shown} is owned by {owner}, not {SERVICE_ACCOUNT}: the \
                     owner of a directory that is there is never changed; give it to \
                     {SERVICE_ACCOUNT} with what it holds, or move it away"
                ))
            }
            Err(error) if matches!(error.kind(), ErrorKind::NotFound) => {
                self.make_cache(&cache, (uid, gid))?;
                said.push(format!(
                    "made the cache directory {shown}, owned by {SERVICE_ACCOUNT}, mode 0750"
                ));
                Ok(())
            }
            Err(error) => Err(format!("{shown}: {error}")),
        }
    }

    /// Makes the directory `dir` (on the host) between the mount and the cache directory, root's,
    /// when it is not there; fails when what is there is not a directory.
    fn between(&self, dir: &Path, said: &mut Vec<String>) -> Result<(), String> {
        let at = self.at(dir);
        match fs::symlink_metadata(&at) {
            Ok(meta) if meta.file_type().is_dir() => Ok(()),
            Ok(_) => Err(format!(
                "{} is not a directory (a link or a file): the cache directory is not made \
                 through it",
                dir.display()
            )),
            Err(error) if matches!(error.kind(), ErrorKind::NotFound) => {
                DirBuilder::new()
                    .mode(DIR_MODE)
                    .create(&at)
                    .and_then(|()| fs::set_permissions(&at, Permissions::from_mode(DIR_MODE)))
                    .map_err(|error| format!("making {}: {error}", dir.display()))?;
                said.push(format!("made {}", dir.display()));
                Ok(())
            }
            Err(error) => Err(format!("{}: {error}", dir.display())),
        }
    }

    /// Makes the cache directory `cache` (under the root), owned by `owner`, under a name of its
    /// own that is renamed to it, so that it is never there owned by root.
    fn make_cache(&self, cache: &Path, owner: (u32, u32)) -> Result<(), String> {
        let mut name = cache.as_os_str().to_owned();
        name.push(".making");
        let making = PathBuf::from(name);
        let fault =
            |what: &str, error: std::io::Error| format!("{what} {}: {error}", making.display());
        if let Err(error) = fs::remove_dir(&making)
            && !matches!(error.kind(), ErrorKind::NotFound)
        {
            return Err(fault(
                "removing the directory a run left halfway made,",
                error,
            ));
        }
        DirBuilder::new()
            .mode(CACHE_MODE)
            .create(&making)
            .map_err(|error| fault("making", error))?;
        chown(&making, Some(owner.0), Some(owner.1))
            .and_then(|()| fs::set_permissions(&making, Permissions::from_mode(CACHE_MODE)))
            .map_err(|error| fault("giving away", error))?;
        fs::rename(&making, cache).map_err(|error| fault("renaming", error))
    }

    /// The accounts of `/etc/passwd` under the root: name, user id and group id.
    fn accounts(&self) -> Result<Vec<(String, u32, u32)>, String> {
        let path = self.at(Path::new("/etc/passwd"));
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("reading {}: {error}", path.display()))?;
        Ok(text
            .lines()
            .filter_map(|line| {
                let mut fields = line.split(':');
                let name = fields.next()?;
                let uid = fields.nth(1)?.parse().ok()?;
                let gid = fields.next()?.parse().ok()?;
                Some((name.to_owned(), uid, gid))
            })
            .collect())
    }

    /// The path of the program `name` on the host, as [`PROGRAM_DIRS`] finds it.
    fn program(&self, name: &str) -> Result<PathBuf, String> {
        HostLookup::new(self.root.clone())
            .program(name)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("{name} is in none of {}", PROGRAM_DIRS.join(", ")))
    }

    /// Runs `program` with `args`: what it wrote on standard output, when it exits 0.
    fn call(&self, program: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
        let call = Call::new(&program.display().to_string(), args, timeout);
        let output = self
            .runner
            .run(&call)
            .map_err(|error| format!("{}: {error}", call.describe()))?;
        if output.code != Some(0) {
            return Err(format!(
                "{} failed ({}): {}",
                call.describe(),
                output
                    .code
                    .map_or_else(|| "killed".to_owned(), |code| format!("exit {code}")),
                output.stderr_text()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// The mounts of the text of a `mountinfo` file: the mount point (the fifth field, its octal
/// escapes undone) and the file system (the field after the `-` that ends the optional fields)
/// of each line; a line of another form is passed over.
fn mounts_in(text: &str) -> Vec<Mounted> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            let point = fields.get(4)?;
            let dash = fields.iter().skip(6).position(|field| *field == "-")? + 6;
            let fstype = fields.get(dash + 1)?;
            Some(Mounted {
                point: PathBuf::from(unescaped(point)),
                fstype: (*fstype).to_owned(),
            })
        })
        .collect()
}

/// `field` with each `\ooo` (three octal digits, as the kernel writes a space, a tab, a newline
/// and a backslash) made the byte it stands for.
fn unescaped(field: &str) -> String {
    let mut out = Vec::with_capacity(field.len());
    let mut rest = field.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        let code = tail.get(..3).and_then(|digits| {
            digits.iter().try_fold(0_u8, |value, digit| {
                let digit = digit.checked_sub(b'0').filter(|digit| *digit < 8)?;
                value.checked_mul(8)?.checked_add(digit)
            })
        });
        match code {
            Some(byte) if first == b'\\' => {
                out.push(byte);
                rest = tail.get(3..).unwrap_or_default();
            }
            _ => {
                out.push(first);
                rest = tail;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
#[path = "cache_volume_fault_tests.rs"]
mod fault_tests;
#[cfg(test)]
#[path = "cache_volume_mountinfo_tests.rs"]
mod mountinfo_tests;
#[cfg(test)]
#[path = "cache_volume_tests.rs"]
mod tests;
