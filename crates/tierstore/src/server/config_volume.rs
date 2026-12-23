//! `[local_cache.volume]`: the file system the cache directory is on, which the unit
//! `tierstore-cache-volume.service` of the Debian and RPM packages makes or takes at every boot,
//! before an instance starts (`tierstore cache-volume`, in `verbs/cache_volume.rs`).
//!
//! ```toml
//! [local_cache]
//! path = "/var/lib/tierstore-cache/cas"       # a directory below the volume's mount
//!
//! [local_cache.volume]
//! mount = "/var/lib/tierstore-cache"          # where the volume is mounted
//! image = "/var/lib/tierstore-cache.img"      # an image file to make and attach; left out: a
//! size  = "210GiB"                            # mount the host makes itself (a partition)
//! ```
//!
//! Two forms. With `image`, the unit makes the image file at `size` when there is none, formats
//! it as XFS, attaches it to a loop device with direct I/O and mounts it at `mount`; an image that
//! is there is attached and mounted as it is. Without `image`, `mount` is a file system the host
//! mounts itself (a partition of its install, in its `fstab`), which the unit only checks. In both
//! forms the unit then makes the cache directory, `local_cache.path`, owned by the service's
//! account. A file without the table has no volume: the cache directory is wherever its path is,
//! as before.
//!
//! The rules, which the start (and `--check-config`) and the unit both hold the table to: `mount`
//! is needed, an absolute path with no `.` or `..` that is not `/`; `local_cache.path` is below it
//! (not the mount itself, whose root belongs to root); `image` is an absolute path with no `.` or
//! `..` that is neither the mount, inside it nor around it; `size` is needed with `image` and
//! refused without it, a size above 0 and a whole number of 4 KiB blocks (a loop device with
//! direct I/O reads and writes in blocks).

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::server::config::{ConfigError, invalid, require};
use crate::server::config_combined::normalised;
use crate::server::config_units::Size;

/// The table, as a key of the file is named.
const TABLE: &str = "local_cache.volume";

/// The program a new image is formatted with, which a first install waits for while it is not on
/// the host and the image is still to be made (`update_hook/systemd/prepare.rs`).
pub(in crate::server) const MKFS_XFS: &str = "mkfs.xfs";

/// The block an image's size is a whole number of.
pub(in crate::server) const IMAGE_BLOCK: u64 = 4096;

/// `[local_cache.volume]`.
#[derive(Clone, Debug, Deserialize)]
pub(in crate::server) struct VolumeTable {
    /// Where the volume is mounted.
    #[serde(default)]
    pub mount: Option<PathBuf>,
    /// The image file the volume is made in; none for a mount the host makes itself.
    #[serde(default)]
    pub image: Option<PathBuf>,
    /// The size of the image.
    #[serde(default)]
    pub size: Option<Size>,
}

/// The image of a volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) struct Image {
    /// The image file.
    pub path: PathBuf,
    /// Its size in bytes.
    pub size: u64,
}

/// What `[local_cache.volume]` stands for, with the cache directory it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) struct Volume {
    /// Where the volume is mounted.
    pub mount: PathBuf,
    /// The image it is made in; none for a mount the host makes itself.
    pub image: Option<Image>,
    /// The cache directory, `local_cache.path`, below `mount`.
    pub cache: PathBuf,
}

/// `path` when it is absolute, has no `.` or `..` and is not `/`.
fn plain(key: &str, path: &Path) -> Result<PathBuf, ConfigError> {
    match normalised(path) {
        Some(plain) if plain.as_path() == path && plain.parent().is_some() => Ok(plain),
        _ => Err(invalid(
            &format!("{TABLE}.{key}"),
            "must be an absolute path with no . or .. in it, and not /",
        )),
    }
}

/// The volume `table` stands for, holding the cache directory `cache` (`local_cache.path`).
///
/// # Errors
/// The table breaks a rule of the module's.
pub(in crate::server) fn volume_of(
    cache: &Path,
    table: &VolumeTable,
) -> Result<Volume, ConfigError> {
    let mount = require(TABLE, "mount", table.mount.as_deref())?;
    let mount = plain("mount", mount)?;
    let below = normalised(cache).filter(|cache| cache.starts_with(&mount) && *cache != mount);
    let Some(cache) = below else {
        let why = format!(
            "local_cache.path must be a directory below it ({}), whose root is root's",
            mount.display()
        );
        return Err(invalid(&format!("{TABLE}.mount"), why));
    };
    let image = match (&table.image, table.size) {
        (None, None) => None,
        (None, Some(_)) => {
            return Err(invalid(
                &format!("{TABLE}.size"),
                "is the size of an image: give image too, or leave size out",
            ));
        }
        (Some(path), size) => {
            let path = plain("image", path)?;
            if path.starts_with(&mount) || mount.starts_with(&path) {
                let why = format!(
                    "may not be the mount ({}), inside it or around it",
                    mount.display()
                );
                return Err(invalid(&format!("{TABLE}.image"), why));
            }
            let size = require(TABLE, "size", size)?.0;
            if size == 0 || !size.is_multiple_of(IMAGE_BLOCK) {
                return Err(invalid(
                    &format!("{TABLE}.size"),
                    "must be above 0 and a whole number of 4KiB blocks",
                ));
            }
            Some(Image { path, size })
        }
    };
    Ok(Volume {
        mount,
        image,
        cache,
    })
}

/// The volume of the configuration file `text`, read as the unit reads it: only
/// `local_cache.path` and `[local_cache.volume]`, with the rules of [`volume_of`]. None for a file
/// without the table (or without `[local_cache]`).
///
/// # Errors
/// The file is not TOML, or `local_cache.path` or the table is not of its type or breaks a rule.
pub(in crate::server) fn volume_in(text: &str) -> Result<Option<Volume>, ConfigError> {
    let file: toml::Table = toml::from_str(text).map_err(|error| ConfigError::Invalid {
        key: "the file".to_owned(),
        why: format!("is not TOML: {}", error.message()),
    })?;
    let Some(cache) = file.get("local_cache") else {
        return Ok(None);
    };
    let Some(table) = cache.get("volume") else {
        return Ok(None);
    };
    // The message never holds a value of the file, as no refusal of the loader does.
    let table = VolumeTable::deserialize(table.clone()).map_err(|_| {
        invalid(
            TABLE,
            "must be a table of mount and image (paths) and size (a size)",
        )
    })?;
    let path = cache
        .get("path")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| invalid("local_cache.path", "it is needed, a path"))?;
    volume_of(Path::new(path), &table).map(Some)
}

#[cfg(test)]
#[path = "config_volume_tests.rs"]
mod tests;
