//! `[local_cache.volume]`: its two forms, its rules, and the start's (and `--check-config`'s)
//! refusal of a table that breaks one.

use std::path::PathBuf;

use super::{Image, Volume, volume_in};
use crate::server::config::settings_from_text;
use crate::server::config_testing::DEFAULTS;
use crate::server::config_unknown::unknown_key_warnings;

/// A cache node's file whose `[local_cache]` has the cache directory `path` and the table
/// `[local_cache.volume]` of the lines `volume`.
fn file(path: &str, volume: &str) -> String {
    format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "c1"
bucket          = "tier-bucket"
access_key_file = "key"

[local_cache]
path   = "{path}"
budget = 1000

[local_cache.volume]
{volume}

[cold_store]
kind = "memory"

[[policy]]
prefix = "cas/"
cache  = true
"#
    )
}

/// The cache directory of the examples, below the mount.
const CACHE: &str = "/var/lib/tierstore-cache/kbf-cas";

/// An image volume of 210 GiB.
const IMAGE: &str = "mount = \"/var/lib/tierstore-cache\"\nimage = \"/var/lib/tierstore-cache.img\"\nsize = \"210GiB\"";

/// What the loader, and so the start and `--check-config`, says of `text`.
fn loaded(text: &str) -> Result<(), String> {
    settings_from_text(text, DEFAULTS)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Asserts that the two forms are read: an image (its path and its size in bytes) and a mount
/// the host makes itself (no image), each with the cache directory below it; that a file without
/// the table, or without `[local_cache]`, has no volume; and that both forms load.
#[test]
fn the_two_forms_of_a_volume_are_read_and_load() {
    assert_eq!(
        volume_in(&file(CACHE, IMAGE)).unwrap(),
        Some(Volume {
            mount: PathBuf::from("/var/lib/tierstore-cache"),
            image: Some(Image {
                path: PathBuf::from("/var/lib/tierstore-cache.img"),
                size: 210 << 30,
            }),
            cache: PathBuf::from(CACHE),
        })
    );
    let own = "mount = \"/var/lib/tierstore-cache\"";
    assert_eq!(
        volume_in(&file(CACHE, own)).unwrap(),
        Some(Volume {
            mount: PathBuf::from("/var/lib/tierstore-cache"),
            image: None,
            cache: PathBuf::from(CACHE),
        })
    );
    assert_eq!(loaded(&file(CACHE, IMAGE)), Ok(()));
    assert_eq!(loaded(&file(CACHE, own)), Ok(()));
    let without = file(CACHE, own)
        .replace("[local_cache.volume]\n", "")
        .replace(own, "");
    assert_eq!(volume_in(&without).unwrap(), None);
    assert_eq!(loaded(&without), Ok(()));
    assert_eq!(volume_in("[server]\nproxy_id = \"p\"\n").unwrap(), None);
}

/// Asserts that an image with no size is refused by the loader, which a start and `--check-config`
/// (the template's `ExecStartPre=`) run, naming the key, and by the unit's read of the file alike.
/// Catches an instance that starts on a file whose unit cannot make its image.
#[test]
fn an_image_without_a_size_is_refused() {
    let text = file(
        CACHE,
        "mount = \"/var/lib/tierstore-cache\"\nimage = \"/var/lib/tierstore-cache.img\"",
    );
    let why = "local_cache.volume.size: it is needed";
    assert_eq!(loaded(&text), Err(why.to_owned()));
    assert_eq!(volume_in(&text).unwrap_err().to_string(), why);
}

/// Asserts each rule of the table, by the message of the loader: the mount is needed, absolute,
/// with no `.` or `..` and not `/`; the cache directory is below it and not it; a size goes with an
/// image, above 0 and a whole number of 4 KiB blocks; the image is absolute and neither the mount,
/// inside it nor around it.
#[test]
fn a_volume_that_breaks_a_rule_is_refused_naming_the_key() {
    let plain = "must be an absolute path with no . or .. in it, and not /";
    let below = "local_cache.path must be a directory below it (/var/lib/tierstore-cache), whose \
                 root is root's";
    let image_place = "may not be the mount (/var/lib/tierstore-cache), inside it or around it";
    let blocks = "must be above 0 and a whole number of 4KiB blocks";
    let cases = [
        (
            CACHE,
            "image = \"/i.img\"\nsize = 4096",
            "mount: it is needed".to_owned(),
        ),
        (
            CACHE,
            "mount = \"var/lib/tierstore-cache\"",
            format!("mount: {plain}"),
        ),
        (
            CACHE,
            "mount = \"/var/lib/../lib/tierstore-cache\"",
            format!("mount: {plain}"),
        ),
        (CACHE, "mount = \"/\"", format!("mount: {plain}")),
        (
            "/var/lib/other",
            "mount = \"/var/lib/tierstore-cache\"",
            format!("mount: {below}"),
        ),
        (
            "/var/lib/tierstore-cache",
            "mount = \"/var/lib/tierstore-cache\"",
            format!("mount: {below}"),
        ),
        (
            "kbf-cas",
            "mount = \"/var/lib/tierstore-cache\"",
            format!("mount: {below}"),
        ),
        (
            CACHE,
            "mount = \"/var/lib/tierstore-cache\"\nsize = 4096",
            "size: is the size of an image: give image too, or leave size out".to_owned(),
        ),
        (
            CACHE,
            "mount = \"/var/lib/tierstore-cache\"\nimage = \"cache.img\"\nsize = 4096",
            format!("image: {plain}"),
        ),
        (
            CACHE,
            "mount = \"/var/lib/tierstore-cache\"\nimage = \"/var/lib/tierstore-cache/c.img\"\nsize = 4096",
            format!("image: {image_place}"),
        ),
        (
            CACHE,
            "mount = \"/var/lib/tierstore-cache\"\nimage = \"/var/lib/tierstore-cache\"\nsize = 4096",
            format!("image: {image_place}"),
        ),
        (
            CACHE,
            "mount = \"/var/lib/tierstore-cache\"\nimage = \"/var/lib\"\nsize = 4096",
            format!("image: {image_place}"),
        ),
        (
            CACHE,
            "mount = \"/var/lib/tierstore-cache\"\nimage = \"/c.img\"\nsize = 0",
            format!("size: {blocks}"),
        ),
        (
            CACHE,
            "mount = \"/var/lib/tierstore-cache\"\nimage = \"/c.img\"\nsize = 4097",
            format!("size: {blocks}"),
        ),
    ];
    for (path, volume, why) in cases {
        let text = file(path, volume);
        let why = format!("local_cache.volume.{why}");
        assert_eq!(volume_in(&text).unwrap_err().to_string(), why, "{volume}");
        if path.starts_with('/') {
            assert_eq!(loaded(&text), Err(why), "{volume}");
        }
    }
    assert_eq!(
        volume_in(&file(
            CACHE,
            "mount = \"/var/lib/tierstore-cache\"\nimage = \"/c.img\"\nsize = 8192"
        ))
        .unwrap()
        .and_then(|volume| volume.image)
        .map(|image| image.size),
        Some(8192)
    );
}

/// Asserts what the unit's read of a file says of a file it cannot take the volume of: one that is
/// not TOML, a table of the wrong type, and a `[local_cache]` with no path.
#[test]
fn the_units_read_names_what_it_cannot_take() {
    let why = volume_in("[local_cache\n").unwrap_err().to_string();
    assert!(why.starts_with("the file: is not TOML: "), "{why}");
    assert_eq!(
        volume_in(&file(CACHE, "mount = 7"))
            .unwrap_err()
            .to_string(),
        "local_cache.volume: must be a table of mount and image (paths) and size (a size)"
    );
    let text = "[local_cache]\n[local_cache.volume]\nmount = \"/v\"\n";
    assert_eq!(
        volume_in(text).unwrap_err().to_string(),
        "local_cache.path: it is needed, a path"
    );
}

/// Asserts that a key of the table that this release does not know is named in one warning, by
/// the table and its name, and the file still loads.
#[test]
fn an_unknown_key_of_the_volume_is_named_and_ignored() {
    let text = file(CACHE, &format!("{IMAGE}\nfilesystem = \"btrfs\""));
    let table: toml::Table = text.parse().unwrap();
    assert_eq!(
        unknown_key_warnings(&table),
        [
            "tierstore: config key local_cache.volume.filesystem is not known to this release and is ignored"
        ]
    );
    assert_eq!(loaded(&text), Ok(()));
}
