//! `package --binary <path> [--also <path>]... [--sbom <path>] [--licenses <path>] [--dir
//! <prefix>] --platform <platform> --commit <sha> --out <dir>`: one binary as a release asset.
//!
//! It writes, in `<out>`:
//!
//! - `<name>-<commit>-<platform>.tar.gz`: the binary, named `<name>` (the file name of
//!   `--binary`), the exact bytes given (on macOS, the signed binary), and, when `--licenses` is
//!   given, the third-party licence notice ([`crate::licenses`]) as a second entry named
//!   [`LICENSES_NAME`] (mode 0644). A host extracts the binary by its name, so the second entry
//!   changes nothing for it;
//! - `<name>-<commit>-<platform>.cdx.json`: a copy of `--sbom`, written when `--sbom` is given
//!   (a program that is not shipped to hosts, the Mac check, has none);
//!
//! and appends the lines of the files it wrote to `<out>/SHA256SUMS.<platform>` ([`crate::sums`]).
//! Neither asset may exist already, and the sums file may not list either yet.
//!
//! Each `--also` is one more program in the tarball, after the binary and before the notice, named
//! by its file name, with the binary's mode: a tarball of the programs of a test that runs them
//! from one archive (the Mac check's, whose archive also holds the check of the examples). The
//! asset is named after `--binary` alone. A name that two entries would have is refused.
//!
//! With `--dir <prefix>` the entries of the tarball are `<prefix>/<name>` and
//! `<prefix>/THIRD-PARTY-LICENSES.txt`, so a tarball that is unpacked beside another one (the
//! black-box runner refuses two packages that ship the same path) does not collide with it.
//!
//! The tarball is the same bytes for the same binary (and notice) on every runner: ustar
//! entries, the binary with mode 0755, owner and group 0 and no owner names (so an extraction as
//! root leaves the binary owned by root, not by the CI runner's uid), modification time 0 (the
//! epoch), no extended attributes, in a gzip stream with no file name and time 0
//! ([`tarball`]). After writing it, `package` reads the file back and refuses it unless
//! it holds exactly those entries ([`check_tarball`], [`check_entries`]).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use flate2::Compression;

use crate::fetch::Sha256;
use crate::{Error, build_commit, sums};

/// The mode of the binary in the tarball.
pub const MODE: u32 = 0o755;

/// The name of the third-party licence notice in a tarball.
pub const LICENSES_NAME: &str = "THIRD-PARTY-LICENSES.txt";

/// The mode of the licence notice in the tarball: a text file, not executable.
pub const LICENSES_MODE: u32 = 0o644;

/// One file of a tarball: its name, mode and content.
pub type Entry<'a> = (&'a str, u32, &'a [u8]);

/// The modification time of the binary in the tarball, and of the gzip stream: the
/// epoch, so the bytes do not depend on when or where the binary was built.
pub const MTIME: u32 = 0;

/// A platform an asset is built for: the last part of its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Platform {
    #[value(name = "linux-x86_64")]
    LinuxX86_64,
    #[value(name = "linux-arm64")]
    LinuxArm64,
    #[value(name = "macos-arm64")]
    MacosArm64,
}

impl Platform {
    /// Every platform a release is built for.
    pub const ALL: [Platform; 3] = [
        Platform::LinuxX86_64,
        Platform::LinuxArm64,
        Platform::MacosArm64,
    ];

    /// The name assets and sums files use.
    pub fn name(self) -> &'static str {
        match self {
            Platform::LinuxX86_64 => "linux-x86_64",
            Platform::LinuxArm64 => "linux-arm64",
            Platform::MacosArm64 => "macos-arm64",
        }
    }

    /// The platform named `name`, if any.
    pub fn named(name: &str) -> Option<Platform> {
        Platform::ALL.into_iter().find(|p| p.name() == name)
    }
}

/// `<name>-<commit>-<platform>`: what every asset `package` writes for the binary `name`
/// is named by, before its extension.
pub fn asset_stem(name: &str, commit: &str, platform: Platform) -> String {
    format!("{name}-{commit}-{}", platform.name())
}

/// The gzip-compressed tar holding `bytes` as the one file `name`, mode [`MODE`], owner
/// and group 0, time [`MTIME`].
///
/// # Errors
/// `name` does not fit a ustar header.
pub fn tarball(name: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    tarball_to(Vec::new(), name, bytes)
}

/// [`tarball`], written to `sink`, which is given back.
///
/// # Errors
/// `name` does not fit a ustar header, or `sink` cannot be written.
fn tarball_to<W: Write>(sink: W, name: &str, bytes: &[u8]) -> Result<W, String> {
    entries_to(sink, &[(name, MODE, bytes)])
}

/// The tar of `entries`, in order, each with owner and group 0 and time [`MTIME`], gzipped
/// and written to `sink`, which is given back.
///
/// # Errors
/// A name does not fit a ustar header, or `sink` cannot be written.
fn entries_to<W: Write>(sink: W, entries: &[Entry]) -> Result<W, String> {
    let gzip = flate2::GzBuilder::new()
        .mtime(MTIME)
        .write(sink, Compression::best());
    let mut tar = tar::Builder::new(gzip);
    for &(name, mode, bytes) in entries {
        let mut header = tar::Header::new_ustar();
        header
            .set_path(name)
            .map_err(|e| format!("{name:?} cannot be a tar entry name: {e}"))?;
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(bytes.len() as u64);
        header.set_mode(mode);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(u64::from(MTIME));
        header.set_cksum();
        tar.append(&header, bytes).map_err(sink_failed)?;
    }
    tar.into_inner()
        .and_then(flate2::write::GzEncoder::finish)
        .map_err(sink_failed)
}

/// The error of a tarball whose sink could not be written.
fn sink_failed(e: std::io::Error) -> String {
    format!("cannot write the tarball: {e}")
}

/// What is wrong with `tgz` as the tarball of the binary `name` holding `bytes`: one
/// line per problem, none when it is exactly what [`tarball`] writes for them.
pub fn check_tarball(tgz: &[u8], name: &str, bytes: &[u8]) -> Vec<String> {
    check_entries(tgz, &[(name, MODE, bytes)])
}

/// What is wrong with `tgz` as the tarball of exactly `expected`, in order: one line per
/// problem, none when it is what [`entries_to`] writes for them. An entry past the expected
/// ones is only counted.
pub fn check_entries(tgz: &[u8], expected: &[Entry]) -> Vec<String> {
    let mut tar = Vec::new();
    if let Err(e) = flate2::read::GzDecoder::new(tgz).read_to_end(&mut tar) {
        return vec![format!("not a gzip stream: {e}")];
    }
    let mut problems = Vec::new();
    let mut archive = tar::Archive::new(&tar[..]);
    // Only an archive already read from has no entries to list, and this one is fresh.
    let mut entries = 0;
    for entry in archive.entries().into_iter().flatten() {
        let mut entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                problems.push(format!("not a tar: {e}"));
                break;
            }
        };
        entries += 1;
        let Some(&(name, mode, bytes)) = expected.get(entries - 1) else {
            continue;
        };
        let h = entry.header();
        let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let mut wrong = |what: &str, got: String| {
            problems.push(format!("{path}: {what} is {got}"));
        };
        if path != name {
            wrong("the name", format!("not {name:?}"));
        }
        if h.entry_type() != tar::EntryType::Regular {
            wrong(
                "the type",
                format!("{:?}, not a regular file", h.entry_type()),
            );
        }
        let unreadable = || "unreadable".to_owned();
        let fields = [
            (
                "the mode",
                h.mode().map_or_else(|_| unreadable(), |m| format!("{m:o}")),
                format!("{mode:o}"),
            ),
            (
                "the owner",
                h.uid().map_or_else(|_| unreadable(), |v| v.to_string()),
                "0".to_owned(),
            ),
            (
                "the group",
                h.gid().map_or_else(|_| unreadable(), |v| v.to_string()),
                "0".to_owned(),
            ),
            (
                "the time",
                h.mtime().map_or_else(|_| unreadable(), |v| v.to_string()),
                "0".to_owned(),
            ),
        ];
        for (what, got, want) in fields {
            if got != want {
                wrong(what, format!("{got}, not {want}"));
            }
        }
        let names = (h.username_bytes(), h.groupname_bytes());
        if names != (Some(&[][..]), Some(&[][..])) {
            wrong("the owner name", "not empty".to_owned());
        }
        let mut held = Vec::new();
        let read = entry.read_to_end(&mut held);
        if read.is_err() | (held != bytes) {
            wrong("the content", "not the bytes given".to_owned());
        }
    }
    if entries != expected.len() {
        problems.push(format!("{entries} entries, not {}", expected.len()));
    }
    problems
}

/// Reads `path`, with the path in the error.
pub(crate) fn read(path: &Path) -> Result<Vec<u8>, Error> {
    std::fs::read(path).map_err(Error::spawn(format!("read {}", path.display())))
}

/// Writes `bytes` to the new file `path`; a file already there is an error.
pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    std::fs::File::create_new(path)
        .and_then(|mut f| f.write_all(bytes))
        .map_err(Error::spawn(format!("write {}", path.display())))
}

/// Writes the tarball `tgz` to the new file `path`, then reads it back as a node would
/// and refuses it unless [`check_tarball`] finds it holds exactly the binary `name`
/// with `bytes`.
pub fn write_tarball(path: &Path, tgz: &[u8], name: &str, bytes: &[u8]) -> Result<(), Error> {
    write_entries(path, tgz, &[(name, MODE, bytes)])
}

/// [`write_tarball`] for a tarball of `expected`, which [`check_entries`] checks.
pub fn write_entries(path: &Path, tgz: &[u8], expected: &[Entry]) -> Result<(), Error> {
    write_new(path, tgz)?;
    let problems = check_entries(&read(path)?, expected);
    if problems.is_empty() {
        return Ok(());
    }
    Err(Error::Refused(
        problems
            .into_iter()
            .map(|p| format!("{}: {p}", path.display()))
            .collect(),
    ))
}

/// Creates `out` when missing and reads its `SHA256SUMS.<platform>`: its path and the
/// lines already there (none when the file is missing).
pub(crate) fn open_sums(
    out: &Path,
    platform: Platform,
) -> Result<(std::path::PathBuf, Vec<sums::Line>), Error> {
    std::fs::create_dir_all(out).map_err(Error::spawn(format!("create {}", out.display())))?;
    let path = out.join(format!("{}.{}", sums::SUMS, platform.name()));
    let lines = match std::fs::read_to_string(&path) {
        Ok(text) => sums::parse(&text).map_err(Error::Refused)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(Error::spawn(format!("read {}", path.display()))(e)),
    };
    Ok((path, lines))
}

/// Writes `lines` to the sums file `path` and returns the text written.
pub(crate) fn write_sums(path: &Path, lines: &[sums::Line]) -> Result<String, Error> {
    let text = sums::render(lines);
    std::fs::write(path, &text).map_err(Error::spawn(format!("write {}", path.display())))?;
    Ok(text)
}

/// The `package` verb without a licence notice: the lines to print.
pub fn package(
    binary: &Path,
    sbom: &Path,
    platform: Platform,
    commit: &str,
    out: &Path,
) -> Result<Vec<String>, Error> {
    package_with(binary, Some(sbom), None, None, platform, commit, out)
}

/// `dir` as the prefix of the entries of a tarball: one name, not a path.
fn check_prefix(dir: &str) -> Result<(), Error> {
    if dir.is_empty() || dir == "." || dir == ".." || dir.contains(['/', '\\']) {
        return Err(Error::Failed(format!(
            "--dir {dir:?} is not one directory name"
        )));
    }
    Ok(())
}

/// The programs of a tarball: `binary`, which names the asset, then each of `also`.
#[derive(Clone, Copy, Debug)]
pub struct Programs<'a> {
    /// The binary the asset is named after.
    pub binary: &'a Path,
    /// The programs beside it (`--also`).
    pub also: &'a [PathBuf],
}

/// The file name of `program`, which is its name in the tarball.
fn name_of(program: &Path) -> Result<&str, Error> {
    program.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        Error::Failed(format!(
            "{} has no file name to package it as",
            program.display()
        ))
    })
}

/// The `package` verb with one binary: the lines to print. `sbom` is the SBOM to copy beside the
/// tarball, when given. `licenses` is the notice file to put in the tarball beside the binary,
/// when given. `dir` is the directory the entries of the tarball are below, when given.
pub fn package_with(
    binary: &Path,
    sbom: Option<&Path>,
    licenses: Option<&Path>,
    dir: Option<&str>,
    platform: Platform,
    commit: &str,
    out: &Path,
) -> Result<Vec<String>, Error> {
    let programs = Programs { binary, also: &[] };
    package_programs(programs, sbom, licenses, dir, platform, commit, out)
}

/// The `package` verb: the lines to print. [`package_with`], with `programs.also` in the tarball
/// after the binary.
pub fn package_programs(
    programs: Programs<'_>,
    sbom: Option<&Path>,
    licenses: Option<&Path>,
    dir: Option<&str>,
    platform: Platform,
    commit: &str,
    out: &Path,
) -> Result<Vec<String>, Error> {
    if !build_commit::is_commit(commit) {
        return Err(Error::NotACommit(commit.to_owned()));
    }
    let binary = programs.binary;
    let name = name_of(binary)?;
    let mut also: Vec<(&str, Vec<u8>)> = Vec::new();
    for program in programs.also {
        let named = name_of(program)?;
        let taken =
            named == name || named == LICENSES_NAME || also.iter().any(|(n, _)| *n == named);
        if taken {
            return Err(Error::Failed(format!(
                "--also {}: the tarball has an entry named {named} already",
                program.display()
            )));
        }
        also.push((named, read(program)?));
    }
    if let Some(dir) = dir {
        check_prefix(dir)?;
    }
    let bytes = read(binary)?;
    let sbom_bytes = match sbom {
        Some(path) => {
            let held = read(path)?;
            if held.is_empty() {
                return Err(Error::Failed(format!(
                    "the SBOM {} is empty",
                    path.display()
                )));
            }
            Some(held)
        }
        None => None,
    };
    let notice = licenses.map(read).transpose()?;
    if notice.as_ref().is_some_and(Vec::is_empty) {
        return Err(Error::Failed("the licence notice is empty".to_owned()));
    }
    let stem = asset_stem(name, commit, platform);
    let tgz_name = format!("{stem}.tar.gz");
    let sbom_name = format!("{stem}.cdx.json");
    let (sums_path, mut lines) = open_sums(out, platform)?;
    let written: Vec<&String> = if sbom_bytes.is_some() {
        vec![&tgz_name, &sbom_name]
    } else {
        vec![&tgz_name]
    };
    if let Some(l) = lines.iter().find(|l| written.contains(&&l.name)) {
        return Err(Error::Failed(format!(
            "{} already lists {}",
            sums_path.display(),
            l.name
        )));
    }
    let entry_name = |file: &str| dir.map_or_else(|| file.to_owned(), |d| format!("{d}/{file}"));
    let binary_entry = entry_name(name);
    let licenses_entry = entry_name(LICENSES_NAME);
    let also_entries: Vec<String> = also.iter().map(|(n, _)| entry_name(n)).collect();
    let mut expected = vec![(binary_entry.as_str(), MODE, &bytes[..])];
    for (entry, (_, held)) in also_entries.iter().zip(&also) {
        expected.push((entry.as_str(), MODE, &held[..]));
    }
    if let Some(notice) = &notice {
        expected.push((licenses_entry.as_str(), LICENSES_MODE, &notice[..]));
    }
    let tgz = entries_to(Vec::new(), &expected).map_err(Error::Failed)?;
    write_entries(&out.join(&tgz_name), &tgz, &expected)?;
    lines.push(sums::Line {
        sha256: Sha256::of(&tgz),
        name: tgz_name,
    });
    if let Some(sbom_bytes) = &sbom_bytes {
        write_new(&out.join(&sbom_name), sbom_bytes)?;
        lines.push(sums::Line {
            sha256: Sha256::of(sbom_bytes),
            name: sbom_name,
        });
    }
    let text = write_sums(&sums_path, &lines)?;
    let mut printed = vec![format!("packaged {stem}:")];
    printed.extend(text.lines().map(str::to_owned));
    Ok(printed)
}

#[cfg(test)]
mod tests;
