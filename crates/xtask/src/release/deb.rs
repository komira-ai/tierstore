//! `release deb --binary <path> --version <X.Y.Z> --platform <platform> --licenses <path> --out
//! <dir>`: the Debian package of one Linux platform's binary, `<out>/tierstore_<version>_<arch>.deb`
//! (`amd64` for `linux-x86_64`, `arm64` for `linux-arm64`), whose line it appends to
//! `<out>/SHA256SUMS.<platform>` ([`crate::sums`]), the file `package` writes the tarball's and the
//! SBOM's lines to. The package may not exist already, and the sums file may not list it yet.
//! macOS has no package. Nothing here runs `dpkg`; the build job of `artifacts.yml` runs
//! `dpkg-deb --info` and `dpkg-deb --contents` on the result.
//!
//! The package installs:
//!
//! | path | mode | what |
//! |---|---|---|
//! | `/usr/libexec/tierstore/tierstore` | 0755 | the binary, the exact bytes given |
//! | `/usr/lib/systemd/system/system-tierstore.slice.d/10-resources.conf` | 0644 | `packaging/system-tierstore.slice.d/10-resources.conf`, the resource settings of the slice the template's instances run in: `CPUWeight=1000` and the memory floor of both instances, `MemoryMin=` twice the template's |
//! | `/usr/lib/systemd/system/tierstore@.service` | 0644 | `packaging/tierstore@.service`, the template of the two instances the update hook alternates between |
//! | `/usr/lib/systemd/system/tierstore-cache-volume.service` | 0644 | `packaging/tierstore-cache-volume.service`, the cache volume: runs `tierstore cache-volume` as root, which makes or takes the file system of `[local_cache.volume]` and the cache directory on it; skipped on a host without `/etc/tierstore/config.toml` |
//! | `/usr/lib/systemd/system/tierstore-guard.service` | 0644 | `packaging/tierstore-guard.service`, the nft guard: loads the host's `/etc/tierstore/guard.nft` (placed by another package) and is skipped on a host without it |
//! | `/usr/lib/sysusers.d/tierstore.conf` | 0644 | `packaging/tierstore.conf`, the account of the unit |
//! | `/usr/share/doc/tierstore/examples/config.toml` | 0644 | `packaging/config.toml`, an example that nothing reads |
//! | `/usr/share/doc/tierstore/copyright` | 0644 | the repository's `LICENSE` |
//! | `/usr/share/doc/tierstore/THIRD-PARTY-LICENSES.txt` | 0644 | the notice of the crates linked into the binary (`--licenses`) |
//!
//! The template wants the guard unit and starts after it; the guard unit is its own unit, so that
//! a stop of one instance in a hand-over does not delete the guard under the other. The template
//! requires the cache volume's unit and starts after it, so that an instance never starts with its
//! cache on the root file system, and starts before the job agent of a build node
//! (`Before=js-agent-crun.service`, an order that a host without the agent ignores).
//!
//! Nothing in `/etc` is the package's, so it has no conffile: the instances read the host's
//! `/etc/tierstore/config.toml`, which the package never writes, and a purge removes nothing of the
//! host's. The package depends on `systemd` and on `libc6 (>= 2.28)` ([`glibc::FLOOR`]), the glibc
//! the binary is linked against, so `apt` and `dpkg` refuse to install it on a host with an older
//! one.
//!
//! The maintainer scripts ([`postinst`], [`POSTRM`]) create the account with `systemd-sysusers`,
//! make `/etc/tierstore` (root, group `tierstore`, mode 0750) only when there is nothing at that
//! path and the group exists, remove each file an earlier hand step placed in
//! `/etc/systemd/system` that holds exactly its known text and leave and name any other
//! ([`takeover`]), and run `systemctl daemon-reload` when systemd runs. An
//! `/etc/tierstore` that is there is left as it is. Nothing starts an instance and nothing enables
//! one: the markers (`/var/lib/tierstore/run-<letter>`) are the update hook's and the package
//! writes none, and a host with no configuration starts no server because nothing starts an
//! instance. Removing the package leaves the account and `/etc/tierstore` (which holds the keys) in
//! place. Both scripts take the paths they look at below `$DPKG_ROOT`, the root dpkg installs into
//! (empty for the host itself).
//!
//! The file is the same bytes for the same inputs on every runner: an `ar` archive of
//! `debian-binary`, `control.tar.gz` and `data.tar.gz`, in that order, every member and entry
//! owned by `root`, dated [`MTIME`] (not 1970, which `lintian` refuses), the entries sorted by
//! path with each directory before what is in it, in gzip streams with no file name and the
//! same time.
//!
//! [`runnable`] (`release deb-runnable`) builds the same package around a program that runs from
//! a directory of its own, the binary and its `lib/`, in the binary's place: the directory at
//! `usr/lib/tierstore/` and links to the binary ([`Link`]), which [`build_with`] writes as tar
//! link entries, with the glibc the directory's files need.

use std::collections::BTreeSet;
use std::path::Path;

use flate2::Compression;
use md5::{Digest, Md5};

use crate::Error;
use crate::fetch::Sha256;
use crate::package::{Platform, open_sums, read, write_new, write_sums};
use crate::release::glibc;
use crate::release::hostkeeper_package::is_plain_version;
use crate::sums;

/// The package's name, and the directory of its files below `usr/share/doc`.
pub const NAME: &str = "tierstore";

/// The time of every member and entry: 2026-09-01T00:00:00Z. A fixed date so the same inputs give
/// the same bytes, and not the epoch, which `lintian` refuses (`package-contains-ancient-file`).
pub const MTIME: u32 = 1_788_220_800;

/// The maintainer field: the project, as a noreply address.
pub const MAINTAINER: &str = "tierstore authors <tierstore@users.noreply.github.com>";

/// The project's home page.
pub const HOMEPAGE: &str = "https://tierstore.dev";

/// The first line of the description.
pub const SYNOPSIS: &str = "S3 server over a hot and a cold tier of S3-compatible stores";

/// The description after its first line, one string per line; an empty one is written ` .`.
pub const DESCRIPTION: [&str; 6] = [
    "New objects are written to the hot tier, copied to the cold tier in the background,",
    "and freed from the hot tier when it fills.",
    "",
    "The package installs the binary, the systemd unit template tierstore@.service, the units",
    "tierstore-guard.service and tierstore-cache-volume.service, and an example configuration.",
    "It starts and enables nothing: write /etc/tierstore/config.toml and its keys.",
];

/// The unit template, as `packaging/tierstore@.service`.
pub const UNIT: &str = include_str!("../../../../packaging/tierstore@.service");

/// The nft guard unit, as `packaging/tierstore-guard.service`.
pub const GUARD_UNIT: &str = include_str!("../../../../packaging/tierstore-guard.service");

/// The resource settings of the slice of the template's instances, its CPU weight and its memory
/// floor, as `packaging/system-tierstore.slice.d/10-resources.conf`.
pub const SLICE_DROP_IN: &str =
    include_str!("../../../../packaging/system-tierstore.slice.d/10-resources.conf");

/// The cache volume's unit, as `packaging/tierstore-cache-volume.service`.
pub const VOLUME_UNIT: &str = include_str!("../../../../packaging/tierstore-cache-volume.service");

/// Where the package puts the binary (below the root), the path the template's `ExecStart=`
/// runs and the update hook finds in a staged version's tree.
pub const BINARY_PATH: &str = "usr/libexec/tierstore/tierstore";

/// Where the package puts the unit template (below the root).
pub const UNIT_PATH: &str = "usr/lib/systemd/system/tierstore@.service";

/// Where the package puts the nft guard unit (below the root).
pub const GUARD_UNIT_PATH: &str = "usr/lib/systemd/system/tierstore-guard.service";

/// Where the package puts the slice's resource settings (below the root): a name of its own, so
/// that the hand-placed `storage-reservation.conf` in `/etc` ([`takeover`]), which a file of the
/// same name would be shadowed by, never hides it.
pub const SLICE_DROP_IN_PATH: &str =
    "usr/lib/systemd/system/system-tierstore.slice.d/10-resources.conf";

/// Where the package puts the cache volume's unit (below the root).
pub const VOLUME_UNIT_PATH: &str = "usr/lib/systemd/system/tierstore-cache-volume.service";

/// Where the package puts the example configuration (below the root).
pub const EXAMPLE_PATH: &str = "usr/share/doc/tierstore/examples/config.toml";

/// The configuration file the template's instances read: the host's, never the package's.
pub const CONFIG_FILE: &str = "/etc/tierstore/config.toml";

/// The sysusers.d entry of the unit's account, as `packaging/tierstore.conf`.
pub const SYSUSERS: &str = include_str!("../../../../packaging/tierstore.conf");

/// The example configuration, as `packaging/config.toml`.
pub const EXAMPLE_CONFIG: &str = include_str!("../../../../packaging/config.toml");

/// The licence of the project, as `LICENSE`: the package's `copyright` file.
pub const LICENCE: &str = include_str!("../../../../LICENSE");

/// The `postinst` script up to the removal of the hand-placed files ([`takeover`]): its comment,
/// and then, on `configure`, the account and `/etc/tierstore`.
const POSTINST_HEAD: &str = "#!/bin/sh
# Creates the tierstore account, makes /etc/tierstore for the host's configuration when nothing is
# at that path, removes each file an earlier hand step placed in /etc/systemd/system that holds
# exactly the known text, and tells systemd about the unit template. It starts nothing and enables
# nothing, and it leaves an /etc/tierstore that is there, and every file in it, as it is.
set -e
";

/// The `postinst`'s steps on `configure` before the removal of the hand-placed files.
const POSTINST_CONFIGURE: &str = "if [ \"$1\" = configure ]; then
    systemd-sysusers /usr/lib/sysusers.d/tierstore.conf
    if [ ! -e \"$DPKG_ROOT/etc/tierstore\" ] && [ ! -L \"$DPKG_ROOT/etc/tierstore\" ] \\
        && getent group tierstore >/dev/null; then
        mkdir -m 0750 \"$DPKG_ROOT/etc/tierstore\"
        chgrp tierstore \"$DPKG_ROOT/etc/tierstore\"
    fi
";

/// The `postinst`'s last step on `configure`, after the removal of the hand-placed files, and its
/// end.
const POSTINST_TAIL: &str = "    if [ -d \"$DPKG_ROOT/run/systemd/system\" ]; then
        systemctl daemon-reload
    fi
fi
exit 0
";

/// The `postinst` script: on `configure` it creates the account, makes `/etc/tierstore` when
/// nothing is there and the group exists, removes the hand-placed files that hold their known
/// text ([`takeover`]), and then runs `systemctl daemon-reload` when systemd runs.
pub fn postinst() -> String {
    format!(
        "{POSTINST_HEAD}{}{POSTINST_CONFIGURE}{}{POSTINST_TAIL}",
        takeover::functions(),
        takeover::calls()
    )
}

/// The `postrm` script.
pub const POSTRM: &str = "#!/bin/sh
# Tells systemd the unit template is gone. The account and /etc/tierstore, which holds the
# configuration and the keys, stay.
set -e
if [ \"$1\" = remove ] || [ \"$1\" = purge ]; then
    if [ -d \"$DPKG_ROOT/run/systemd/system\" ]; then
        systemctl daemon-reload
    fi
fi
exit 0
";

/// One file of the package: its path from the root with no leading slash, mode and content.
pub type File = (String, u32, Vec<u8>);

/// One symbolic link of the package: its path from the root with no leading slash, and what it
/// points at, a path relative to the link's own directory ([`runnable`]).
pub type Link = (String, String);

/// The Debian architecture of `platform`, or none when the platform has no package.
pub fn architecture(platform: Platform) -> Option<&'static str> {
    match platform {
        Platform::LinuxX86_64 => Some("amd64"),
        Platform::LinuxArm64 => Some("arm64"),
        Platform::MacosArm64 => None,
    }
}

/// `tierstore_<version>_<architecture>.deb`.
pub fn file_name(version: &str, architecture: &str) -> String {
    format!("{NAME}_{version}_{architecture}.deb")
}

/// The files of the package of `binary`, with `notice` as the third-party licence notice.
pub fn files(binary: &[u8], notice: &[u8]) -> Vec<File> {
    let file = |path: &str, mode: u32, bytes: &[u8]| (path.to_owned(), mode, bytes.to_vec());
    vec![
        file(BINARY_PATH, 0o755, binary),
        file(SLICE_DROP_IN_PATH, 0o644, SLICE_DROP_IN.as_bytes()),
        file(UNIT_PATH, 0o644, UNIT.as_bytes()),
        file(GUARD_UNIT_PATH, 0o644, GUARD_UNIT.as_bytes()),
        file(VOLUME_UNIT_PATH, 0o644, VOLUME_UNIT.as_bytes()),
        file(
            "usr/lib/sysusers.d/tierstore.conf",
            0o644,
            SYSUSERS.as_bytes(),
        ),
        file(EXAMPLE_PATH, 0o644, EXAMPLE_CONFIG.as_bytes()),
        file(
            "usr/share/doc/tierstore/copyright",
            0o644,
            LICENCE.as_bytes(),
        ),
        file(
            "usr/share/doc/tierstore/THIRD-PARTY-LICENSES.txt",
            0o644,
            notice,
        ),
    ]
}

/// The `control` file of `version` for `architecture` holding `files`, for a binary linked
/// against [`glibc::FLOOR`].
pub fn control(version: &str, architecture: &str, files: &[File]) -> String {
    control_with(version, architecture, files, glibc::FLOOR)
}

/// The `control` file of `version` for `architecture` holding `files`, which depends on
/// `libc6 (>= <glibc>)`: the highest glibc any file of the package needs.
pub fn control_with(version: &str, architecture: &str, files: &[File], glibc: &str) -> String {
    let bytes: usize = files.iter().map(|(_, _, content)| content.len()).sum();
    let mut text = format!(
        "Package: {NAME}\nVersion: {version}\nArchitecture: {architecture}\n\
         Maintainer: {MAINTAINER}\nInstalled-Size: {}\nDepends: systemd, libc6 (>= {glibc})\n\
         Section: admin\nPriority: optional\nHomepage: {HOMEPAGE}\nDescription: {SYNOPSIS}\n",
        bytes.div_ceil(1024),
    );
    for line in DESCRIPTION {
        if line.is_empty() {
            text.push_str(" .\n");
        } else {
            text.push_str(&format!(" {line}\n"));
        }
    }
    text
}

/// `md5sums`: the MD5 of each file, in path order, as `md5sum` writes them.
pub fn md5sums(files: &[File]) -> String {
    let mut sorted: Vec<&File> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    sorted
        .iter()
        .map(|(path, _, content)| format!("{}  {path}\n", hex::encode(Md5::digest(content))))
        .collect()
}

/// What an entry of a tar is: a directory, a file and its content, or a symbolic link and what
/// it points at.
enum Body {
    Directory,
    File(Vec<u8>),
    Link(String),
}

/// One entry of a tar: path, mode and what it is.
type Entry = (String, u32, Body);

/// The directories above `files` and `links` (every prefix of a path, each once, mode 0755) as
/// `./a/b/` entries, the files as `./a/b/c` and the links as `./a/b/l` (mode 0777, as `ln -s`
/// makes them), sorted by path, each directory before what is in it.
fn data_entries(files: &[File], links: &[Link]) -> Vec<Entry> {
    let mut dirs = BTreeSet::new();
    let paths = files.iter().map(|(path, _, _)| path);
    for path in paths.chain(links.iter().map(|(path, _)| path)) {
        let mut end = 0;
        while let Some(slash) = path[end..].find('/') {
            end += slash;
            dirs.insert(path[..end].to_owned());
            end += 1;
        }
    }
    let mut entries: Vec<Entry> = vec![("./".to_owned(), 0o755, Body::Directory)];
    for dir in dirs {
        entries.push((format!("./{dir}/"), 0o755, Body::Directory));
    }
    for (path, mode, content) in files {
        entries.push((format!("./{path}"), *mode, Body::File(content.clone())));
    }
    for (path, target) in links {
        entries.push((format!("./{path}"), 0o777, Body::Link(target.clone())));
    }
    entries.sort_by(|a, b| a.0.trim_end_matches('/').cmp(b.0.trim_end_matches('/')));
    entries
}

/// The gzip-compressed tar of `entries`, in order, each owned by `root` and dated [`MTIME`].
///
/// # Errors
/// A path, or the target of a link, is longer than its field of a tar header.
fn tar_gz(entries: &[Entry]) -> Result<Vec<u8>, Error> {
    let gzip = flate2::GzBuilder::new()
        .mtime(MTIME)
        .write(Vec::new(), Compression::best());
    let mut tar = tar::Builder::new(gzip);
    for (path, mode, body) in entries {
        let mut header = tar::Header::new_ustar();
        // The name is written as it is, with its `./`, which `set_path` would drop. Its field
        // is 100 bytes and the prefix field is not used.
        put_field(&mut header.as_old_mut().name, path, "a tar entry name")?;
        let (kind, bytes) = match body {
            Body::Directory => (tar::EntryType::Directory, &[][..]),
            Body::File(content) => (tar::EntryType::Regular, content.as_slice()),
            Body::Link(target) => {
                // As written, like the name: `set_link_name` would normalize it.
                put_field(
                    &mut header.as_old_mut().linkname,
                    target,
                    "the target of a tar link",
                )?;
                (tar::EntryType::Symlink, &[][..])
            }
        };
        header.set_entry_type(kind);
        header.set_size(bytes.len() as u64);
        header.set_mode(*mode);
        header.set_uid(0);
        header.set_gid(0);
        // "root" always fits the 32 bytes ustar has for a name, so these cannot fail.
        let _ = header.set_username("root");
        let _ = header.set_groupname("root");
        header.set_mtime(u64::from(MTIME));
        header.set_cksum();
        tar.append(&header, bytes)
            .map_err(Error::spawn(format!("write the tar entry {path:?}")))?;
    }
    tar.into_inner()
        .and_then(flate2::write::GzEncoder::finish)
        .map_err(Error::spawn("finish the tar archive".to_owned()))
}

/// `text` written at the start of the tar header field `field`, named `what` in the refusal.
///
/// # Errors
/// `text` is longer than the field.
fn put_field(field: &mut [u8], text: &str, what: &str) -> Result<(), Error> {
    if text.len() > field.len() {
        return Err(Error::Failed(format!(
            "{text:?} is longer than the {} bytes of {what}",
            field.len()
        )));
    }
    field[..text.len()].copy_from_slice(text.as_bytes());
    Ok(())
}

/// The 60-byte header of an `ar` member `name` holding `len` bytes.
///
/// # Errors
/// `len` does not fit the header's 10 digits.
pub fn ar_header(name: &str, len: u64) -> Result<String, Error> {
    if len > 9_999_999_999 {
        return Err(Error::Failed(format!(
            "{name} is {len} bytes, more than an ar header holds"
        )));
    }
    Ok(format!(
        "{name:<16}{MTIME:<12}{:<6}{:<6}{:<8}{len:<10}`\n",
        0, 0, "100644"
    ))
}

/// The `ar` archive of the members `(name, content)`, in order, each padded to an even length.
///
/// # Errors
/// A member does not fit an `ar` header.
pub fn ar(members: &[(&str, &[u8])]) -> Result<Vec<u8>, Error> {
    let mut out = b"!<arch>\n".to_vec();
    for (name, content) in members {
        out.extend_from_slice(ar_header(name, content.len() as u64)?.as_bytes());
        out.extend_from_slice(content);
        if content.len() % 2 == 1 {
            out.push(b'\n');
        }
    }
    Ok(out)
}

/// The package file of `version` for `architecture` holding `files`.
///
/// # Errors
/// A path is longer than the name field of a tar header, or a member does not fit an `ar`
/// header.
pub fn build(version: &str, architecture: &str, files: &[File]) -> Result<Vec<u8>, Error> {
    build_with(version, architecture, files, &[], glibc::FLOOR)
}

/// The package file of `version` for `architecture` holding `files` and `links`, depending on
/// `libc6 (>= <glibc>)` ([`control_with`]). `md5sums` and `Installed-Size` count the files
/// alone, as `dpkg` does: a link has no content.
///
/// # Errors
/// As [`build`], and a link's target longer than its field of a tar header.
pub fn build_with(
    version: &str,
    architecture: &str,
    files: &[File],
    links: &[Link],
    glibc: &str,
) -> Result<Vec<u8>, Error> {
    let script = |text: &str| Body::File(text.as_bytes().to_vec());
    let control_tar = tar_gz(&[
        ("./".to_owned(), 0o755, Body::Directory),
        (
            "./control".to_owned(),
            0o644,
            script(&control_with(version, architecture, files, glibc)),
        ),
        ("./md5sums".to_owned(), 0o644, script(&md5sums(files))),
        ("./postinst".to_owned(), 0o755, script(&postinst())),
        ("./postrm".to_owned(), 0o755, script(POSTRM)),
    ])?;
    let data_tar = tar_gz(&data_entries(files, links))?;
    ar(&[
        ("debian-binary", b"2.0\n"),
        ("control.tar.gz", &control_tar),
        ("data.tar.gz", &data_tar),
    ])
}

/// The `release deb` verb: the line to print.
///
/// # Errors
/// A version that is not `<major>.<minor>.<patch>`, a platform without a package, a binary or
/// notice that cannot be read (or a notice that is empty), an `out` that cannot be created, a
/// package that is there already or that the sums file lists already.
pub fn deb(
    binary: &Path,
    version: &str,
    platform: Platform,
    licenses: &Path,
    out: &Path,
) -> Result<Vec<String>, Error> {
    let architecture = checked(version, platform)?;
    let bytes = read(binary)?;
    let notice = notice(licenses)?;
    let package = build(version, architecture, &files(&bytes, &notice))?;
    publish(&package, version, architecture, platform, out)
}

/// The architecture of `platform`, once `version` is a release's.
///
/// # Errors
/// A version that is not `<major>.<minor>.<patch>`, or a platform without a package.
fn checked(version: &str, platform: Platform) -> Result<&'static str, Error> {
    if !is_plain_version(version) {
        return Err(Error::Usage(format!(
            "--version {version:?} is not <major>.<minor>.<patch>"
        )));
    }
    architecture(platform).ok_or_else(|| {
        Error::Usage(format!(
            "--platform {}: only the Linux platforms have a Debian package",
            platform.name()
        ))
    })
}

/// The licence notice at `licenses`.
///
/// # Errors
/// It cannot be read, or it is empty.
fn notice(licenses: &Path) -> Result<Vec<u8>, Error> {
    let notice = read(licenses)?;
    if notice.is_empty() {
        return Err(Error::Failed("the licence notice is empty".to_owned()));
    }
    Ok(notice)
}

/// Writes `package`, the package of `version` for `architecture`, to `out` and its line to the
/// sums file of `platform`: the line to print.
///
/// # Errors
/// An `out` that cannot be created, a package that is there already or that the sums file lists
/// already.
fn publish(
    package: &[u8],
    version: &str,
    architecture: &str,
    platform: Platform,
    out: &Path,
) -> Result<Vec<String>, Error> {
    let name = file_name(version, architecture);
    let (sums_path, mut lines) = open_sums(out, platform)?;
    if lines.iter().any(|l| l.name == name) {
        return Err(Error::Failed(format!(
            "{} already lists {name}",
            sums_path.display()
        )));
    }
    write_new(&out.join(&name), package)?;
    let sha256 = Sha256::of(package);
    lines.push(sums::Line {
        sha256,
        name: name.clone(),
    });
    write_sums(&sums_path, &lines)?;
    Ok(vec![format!(
        "{name}: sha256 {sha256}, {} bytes",
        package.len()
    )])
}

pub mod runnable;
pub mod takeover;

#[cfg(test)]
mod tests;
