//! `release deb-runnable --dir <dir> --version <X.Y.Z> --platform <platform> --licenses <path>
//! --out <dir>`: the Debian package of a program that runs from a directory of its own, the
//! directory komira's `mojo_binary` makes (its `[runnable]`: the binary, `tierstore`, and `lib/`,
//! the runtime libraries the binary loads through its run path, `$ORIGIN/lib`). It is the
//! package of [`deb`](super::deb) with the binary's one file replaced by the whole directory:
//!
//! | path | mode | what |
//! |---|---|---|
//! | `/usr/lib/tierstore/` ([`DIR`]) | as given | every file of the directory at its own path below it, 0755 when the file is executable and 0644 when not |
//! | `/usr/libexec/tierstore/tierstore` ([`BINARY_PATH`]) | link | `../../lib/tierstore/tierstore`, the path the units' `ExecStart=` and the black-box driver run |
//! | `/usr/bin/tierstore` ([`BIN_LINK`]) | link | `../lib/tierstore/tierstore` |
//!
//! and every other file of [`files`] as it is. The loader expands `$ORIGIN` from the real path of
//! the binary, so the program started through either link loads the libraries of
//! `/usr/lib/tierstore/lib`. The directory is copied as it is, sorted by path: a file in it that
//! is neither a regular file nor a directory (a link, a device) is refused, since the directory
//! holds copies and a link in it would point outside the package. The package depends on
//! `libc6 (>= <v>)` where `<v>` is the highest `GLIBC_` version any ELF file of the directory
//! needs, and never below [`glibc::FLOOR`] ([`glibc_floor`]): a program whose runtime libraries
//! need a newer glibc than the Rust release's is not installed where it cannot start.
//!
//! The package's name, file name, sums line, control fields and maintainer scripts are those of
//! [`deb`](super::deb), so it takes the place of the release's package on a host.

use std::path::Path;

use super::{BINARY_PATH, File, Link, build_with, checked, files, notice, publish};
use crate::Error;
use crate::package::{Platform, read};
use crate::release::glibc;

/// Where the package puts the program's directory (below the root).
pub const DIR: &str = "usr/lib/tierstore";

/// The program of the directory: the file the links point at.
pub const PROGRAM: &str = "tierstore";

/// The link on the `PATH` (below the root).
pub const BIN_LINK: &str = "usr/bin/tierstore";

/// What a link at `link` (a path below the root) holds to point at `to` (another path below
/// the root): up to the root from the link's directory, then `to`.
pub fn target(link: &str, to: &str) -> String {
    format!("{}{to}", "../".repeat(link.matches('/').count()))
}

/// The files of the directory `dir`, each at its path below `under`, in path order: mode 0755
/// for an executable file and 0644 for another.
///
/// # Errors
/// A directory or file that cannot be read, a name that is not UTF-8, or an entry that is
/// neither a regular file nor a directory.
pub fn tree(dir: &Path, under: &str) -> Result<Vec<File>, Error> {
    let mut out = Vec::new();
    walk(dir, under, &mut out)?;
    Ok(out)
}

fn walk(dir: &Path, under: &str, out: &mut Vec<File>) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;

    let entries =
        std::fs::read_dir(dir).map_err(Error::spawn(format!("read {}", dir.display())))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(Error::spawn(format!("read {}", dir.display())))?;
        let name = entry.file_name().into_string().map_err(|name| {
            Error::Failed(format!("{name:?} in {} is not a UTF-8 name", dir.display()))
        })?;
        names.push(name);
    }
    names.sort();
    for name in names {
        let path = dir.join(&name);
        let at = format!("{under}/{name}");
        let kind = std::fs::symlink_metadata(&path)
            .map_err(Error::spawn(format!("read {}", path.display())))?;
        if kind.is_dir() {
            walk(&path, &at, out)?;
        } else if kind.is_file() {
            let mode = if kind.permissions().mode() & 0o111 == 0 {
                0o644
            } else {
                0o755
            };
            out.push((at, mode, read(&path)?));
        } else {
            return Err(Error::Failed(format!(
                "{} is neither a file nor a directory: the program's directory holds copies",
                path.display()
            )));
        }
    }
    Ok(())
}

/// The glibc the package depends on: the highest `GLIBC_` version an ELF file of `files` needs,
/// and [`glibc::FLOOR`] when none needs more.
///
/// # Errors
/// An ELF file that is not 64-bit little-endian, or whose tables point outside it.
pub fn glibc_floor(files: &[File]) -> Result<String, Error> {
    let mut floor = glibc::FLOOR.to_owned();
    let mut highest = glibc::numbers(glibc::FLOOR);
    for (path, _, content) in files {
        if !content.starts_with(b"\x7fELF") {
            continue;
        }
        let needs = glibc::glibc_versions(content)
            .map_err(|why| Error::Failed(format!("{path}: {why}")))?;
        for need in needs {
            let version = need.trim_start_matches("GLIBC_");
            let numbers = glibc::numbers(version);
            if numbers > highest {
                highest = numbers;
                floor = version.to_owned();
            }
        }
    }
    Ok(floor)
}

/// The files and links of the package of the program's directory `dir`, with `notice` as the
/// third-party licence notice (the module header).
///
/// # Errors
/// As [`tree`], and a directory with no executable file [`PROGRAM`] at its top.
pub fn contents(dir: &Path, notice: &[u8]) -> Result<(Vec<File>, Vec<Link>), Error> {
    let program = format!("{DIR}/{PROGRAM}");
    let mut package = tree(dir, DIR)?;
    if !package
        .iter()
        .any(|(path, mode, _)| *path == program && *mode == 0o755)
    {
        return Err(Error::Failed(format!(
            "{} holds no executable file {PROGRAM}",
            dir.display()
        )));
    }
    package.extend(
        files(&[], notice)
            .into_iter()
            .filter(|(path, _, _)| path != BINARY_PATH),
    );
    let links = [BINARY_PATH, BIN_LINK]
        .iter()
        .map(|link| ((*link).to_owned(), target(link, &program)))
        .collect();
    Ok((package, links))
}

/// The `release deb-runnable` verb: the line to print.
///
/// # Errors
/// As [`deb`](super::deb), with the directory in the binary's place ([`contents`]), and an ELF
/// file of it that [`glibc_floor`] cannot read.
pub fn deb_runnable(
    dir: &Path,
    version: &str,
    platform: Platform,
    licenses: &Path,
    out: &Path,
) -> Result<Vec<String>, Error> {
    let architecture = checked(version, platform)?;
    let notice = notice(licenses)?;
    let (package, links) = contents(dir, &notice)?;
    let glibc = glibc_floor(&package)?;
    let bytes = build_with(version, architecture, &package, &links, &glibc)?;
    publish(&bytes, version, architecture, platform, out)
}

#[cfg(test)]
mod tests;
