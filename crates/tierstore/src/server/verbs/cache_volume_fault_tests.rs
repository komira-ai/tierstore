//! `tierstore cache-volume` over the scratch host of `cache_volume_tests.rs`: an image or a
//! directory the run cannot make.

use std::fs;
use std::path::Path;

use super::tests::{CACHE, Host, IMAGE, MOUNT, file_text, image_volume, mount_line, own_mount};

/// Asserts that a leftover `<image>.making` that cannot be removed (a directory) fails the run
/// naming it, and that an image whose directory is not there fails at the making of the image,
/// naming the file it makes: the image's directory is the host's, never made by the run.
#[test]
fn an_image_that_cannot_be_made_fails_naming_it() {
    let host = Host::new("tcv-making-dir", &file_text(CACHE, &image_volume()));
    let making = format!("{}.making", host.at(IMAGE).display());
    fs::create_dir(&making).unwrap();
    let why = host.fails();
    assert!(
        why.starts_with(&format!(
            "removing the image a run left halfway made, {making}: "
        )),
        "{why}"
    );
    assert!(Path::new(&making).is_dir());

    let volume = format!("mount = \"{MOUNT}\"\nimage = \"/images/cache.img\"\nsize = \"1MiB\"\n");
    let host = Host::new("tcv-no-image-dir", &file_text(CACHE, &volume));
    let why = host.fails();
    assert!(
        why.starts_with(&format!(
            "making {}/images/cache.img.making: ",
            host.root.display()
        )),
        "{why}"
    );
    assert_eq!(host.programs.calls(), Vec::<String>::new());
}

/// Asserts that a directory that cannot be made fails the run naming it: here the mount the host
/// lists has no directory under the root (so the creates find no parent), for the cache directory
/// right below it and for a directory between the mount and a deeper one.
#[test]
fn a_directory_that_cannot_be_made_fails_naming_it() {
    let host = Host::new("tcv-no-mount-dir", &file_text(CACHE, &own_mount()));
    mount_line(&host.root, &host.at(MOUNT), "xfs");
    let why = host.fails();
    assert!(
        why.starts_with(&format!("making {}.making: ", host.at(CACHE).display())),
        "{why}"
    );

    let deep = "/var/lib/tierstore-cache/nodes/cas";
    let host = Host::new("tcv-no-mount-dir-deep", &file_text(deep, &own_mount()));
    mount_line(&host.root, &host.at(MOUNT), "xfs");
    let why = host.fails();
    assert!(
        why.starts_with("making /var/lib/tierstore-cache/nodes: "),
        "{why}"
    );
}
