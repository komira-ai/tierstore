//! The examples of `examples/`, compiled into the program, for a run where the repository is not
//! there ([`crate::installed`], a check of a clean install): each example's files by name, with
//! the text they have in the repository. [`differences`] compares them with a directory, so a test
//! holds [`EXAMPLES`] to `examples/` as it is.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::error::{Error, io_at};

/// An example compiled into the program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bundled {
    /// The name of its directory in `examples/`.
    pub name: &'static str,
    /// Its files, each name and text, in name order.
    pub files: &'static [(&'static str, &'static str)],
}

/// Every example of `examples/`, in name order.
pub const EXAMPLES: &[Bundled] = &[Bundled {
    name: "build-cache",
    files: &[
        (
            "Makefile",
            include_str!("../../../examples/build-cache/Makefile"),
        ),
        (
            "example.toml",
            include_str!("../../../examples/build-cache/example.toml"),
        ),
        (
            "expected.txt",
            include_str!("../../../examples/build-cache/expected.txt"),
        ),
        (
            "page.md",
            include_str!("../../../examples/build-cache/page.md"),
        ),
        (
            "tierstore.toml",
            include_str!("../../../examples/build-cache/tierstore.toml"),
        ),
        (
            "unit.c.in",
            include_str!("../../../examples/build-cache/unit.c.in"),
        ),
    ],
}];

/// Writes the files of `example` into `dir`, which is made and must not exist.
///
/// # Errors
/// `dir` exists, or it or a file cannot be written.
pub fn write(example: &Bundled, dir: &Path) -> Result<(), Error> {
    fs::create_dir(dir).map_err(io_at(dir))?;
    for (name, text) in example.files {
        let path = dir.join(name);
        fs::write(&path, text).map_err(io_at(&path))?;
    }
    Ok(())
}

/// The names of the entries of `dir`, in order.
fn names(dir: &Path) -> Result<BTreeSet<String>, Error> {
    let mut found = BTreeSet::new();
    for entry in fs::read_dir(dir).map_err(io_at(dir))? {
        let entry = entry.map_err(io_at(dir))?;
        found.insert(entry.file_name().to_string_lossy().into_owned());
    }
    Ok(found)
}

/// One line per way `bundled` differs from the examples in `dir` (the repository's `examples/`,
/// one directory per example): an example or a file that is in one and not the other, and a file
/// whose text differs.
///
/// # Errors
/// `dir`, an example's directory or one of its files cannot be read.
pub fn differences(dir: &Path, bundled: &[Bundled]) -> Result<Vec<String>, Error> {
    let mut lines = Vec::new();
    let on_disk = names(dir)?;
    let held: BTreeSet<String> = bundled.iter().map(|e| e.name.to_owned()).collect();
    for name in on_disk.difference(&held) {
        lines.push(format!("{name}: in {} and not compiled in", dir.display()));
    }
    for name in held.difference(&on_disk) {
        lines.push(format!("{name}: compiled in and not in {}", dir.display()));
    }
    for example in bundled.iter().filter(|e| on_disk.contains(e.name)) {
        let path = dir.join(example.name);
        let files = names(&path)?;
        let compiled: BTreeSet<String> = example.files.iter().map(|f| f.0.to_owned()).collect();
        for file in files.difference(&compiled) {
            lines.push(format!("{}/{file}: not compiled in", example.name));
        }
        for file in compiled.difference(&files) {
            lines.push(format!(
                "{}/{file}: compiled in and not there",
                example.name
            ));
        }
        for (file, text) in example.files.iter().filter(|f| files.contains(f.0)) {
            let file_path = path.join(file);
            let there = fs::read(&file_path).map_err(io_at(&file_path))?;
            if there != text.as_bytes() {
                lines.push(format!(
                    "{}/{file}: compiled in with other text",
                    example.name
                ));
            }
        }
    }
    Ok(lines)
}
