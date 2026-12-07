//! Writes the generated reference of `crates/tierstore/docs/reference/`: the command line of
//! `tierstore`, the S3 operations of its front, its mount provider service, the public items of
//! the interface crates, and the diagrams of the crates, of the path of a GET and a PUT, and of
//! the hand-over (`docs/design/generated-reference.md`).
//!
//! Every fact on a page comes from the code: clap's command tree, the `.proto` with its comments,
//! the members' manifests and the Rust source as `syn` parses it. What the pages show (which
//! handler is which S3 operation, which functions make up a path) is the selection in `spec.rs`,
//! held to the code: a name it gives that the code does not have, a call it
//! claims that the code does not make, and an item without documentation are errors.
//!
//! `tierstore-docgen --root <repository> --write` writes the pages; `--check` says which differ
//! from what the code gives; `--out` names another directory for them. The pages are not checked
//! in: the test `tests/current.rs` fails while the directory they are written to by default is in
//! the source tree.

mod cli;
mod crates;
mod markdown;
mod proto;
mod repo;
mod rust_api;
mod s3;
mod source;
mod spec;
mod walks;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;

pub use repo::Repo;

/// Where the pages are, from the root of the repository.
pub const OUT_DIR: &str = "crates/tierstore/docs/reference";

/// The command that writes the pages again, as the pages and the errors name it.
pub const WRITE_COMMAND: &str = "cargo run -p tierstore-docgen -- --root . --write";

/// One generated page: its file name in [`OUT_DIR`] and its Markdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// The file name, `<name>.md`.
    pub name: String,
    /// The whole page.
    pub text: String,
}

/// Why the pages could not be made, or written.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file of the repository could not be read.
    #[error("reading {path}: {source}")]
    Read {
        /// The file, from the root of the repository.
        path: String,
        /// What the read said.
        source: std::io::Error,
    },
    /// A file does not parse as what it should be (Rust, TOML or protobuf).
    #[error("{path} does not parse: {why}")]
    Parse {
        /// The file, from the root of the repository.
        path: String,
        /// What the parser said.
        why: String,
    },
    /// Something a page lists has no documentation in the code.
    #[error("{what} has no documentation: document it in the code, and the page takes it")]
    Undocumented {
        /// What it is, and where.
        what: String,
    },
    /// A name the selection gives is not in the code.
    #[error("{path} has no {what}: the selection in crates/tierstore-docgen/src/spec.rs names it")]
    Missing {
        /// The item, as the selection names it.
        what: String,
        /// The file the selection says holds it.
        path: String,
    },
    /// A name the selection gives is more than one item of its file.
    #[error("{path} has more than one {what}")]
    Ambiguous {
        /// The item, as the selection names it.
        what: String,
        /// The file.
        path: String,
    },
    /// A call the selection claims is not in the code.
    #[error(
        "{callee} is called by none of {callers} before it: the code no longer takes this path"
    )]
    NotCalled {
        /// The function the step names.
        callee: String,
        /// The functions of the steps before it, any of which should call it.
        callers: String,
    },
    /// The code has something the selection does not place.
    #[error("{what}: add it to crates/tierstore-docgen/src/spec.rs")]
    Unlisted {
        /// What it is.
        what: String,
    },
    /// Text that the site's Markdown renderer would refuse or misread.
    #[error("{what} cannot be written as the site's Markdown: {why}")]
    Markup {
        /// Where the text comes from.
        what: String,
        /// What is wrong with it.
        why: String,
    },
    /// A page could not be written, or an old one removed.
    #[error("writing {path}: {source}")]
    Write {
        /// The file.
        path: String,
        /// What the write said.
        source: std::io::Error,
    },
}

/// Every page, made from the repository at `repo`.
///
/// # Errors
/// As [`Error`]: a file that cannot be read or parsed, an item without documentation, or a
/// selection the code no longer matches.
pub fn pages(repo: &Repo) -> Result<Vec<Page>, Error> {
    let mut sources = source::Sources::new(repo);
    let mut pages = vec![
        cli::page(&tierstore::server::cli::commands(), &mut sources)?,
        crates::page(repo, &mut sources)?,
        proto::page(repo, &spec::MOUNT_PROVIDER)?,
        rust_api::page(spec::API_CRATES, &mut sources)?,
        s3::page(&spec::FRONT, &mut sources)?,
    ];
    for walks in spec::WALK_PAGES {
        pages.push(walks::page(walks, &mut sources)?);
    }
    for page in &pages {
        markdown::validate(&page.name, &page.text)?;
    }
    pages.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(pages)
}

/// The start of a page: its title, and the note that it is made from `from` and is not to be
/// edited.
fn header(title: &str, from: &str) -> String {
    format!(
        "# {title}\n\n{NOTE}{from}. Do not edit this page: \
         `{WRITE_COMMAND}` writes it again, and the test of `tierstore-docgen` fails while it \
         differs from what the code gives.\n\n"
    )
}

/// The pages of the directory `dir` that differ from `pages`: each that is missing or holds other
/// text, and each `.md` file there that is not one of them, by file name.
///
/// # Errors
/// [`Error::Read`] when the directory or a page in it cannot be read (a missing page is not an
/// error: it is stale).
pub fn stale(dir: &Path, pages: &[Page]) -> Result<Vec<String>, Error> {
    let mut stale = Vec::new();
    for page in pages {
        let path = dir.join(&page.name);
        match std::fs::read_to_string(&path) {
            Ok(text) if text == page.text => {}
            Ok(_) => stale.push(page.name.clone()),
            Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
                stale.push(page.name.clone());
            }
            Err(source) => {
                return Err(Error::Read {
                    path: path.display().to_string(),
                    source,
                });
            }
        }
    }
    for name in written(dir)? {
        if !pages.iter().any(|page| page.name == name) {
            stale.push(name);
        }
    }
    Ok(stale)
}

/// Writes `pages` into the directory `dir`, making it if needed, and removes every other `.md`
/// file there that the generator wrote (its note says so): a page it no longer makes. Another
/// `.md` file is left where it is, and [`stale`] names it.
///
/// # Errors
/// [`Error::Write`] when a page cannot be written or an old one removed; [`Error::Read`] when the
/// directory cannot be listed or an old page read.
fn write(dir: &Path, pages: &[Page]) -> Result<(), Error> {
    let failed = |path: &Path| {
        let path = path.display().to_string();
        move |source| Error::Write { path, source }
    };
    std::fs::create_dir_all(dir).map_err(failed(dir))?;
    for name in written(dir)? {
        let old = dir.join(&name);
        if !pages.iter().any(|page| page.name == name) && was_generated(&old)? {
            std::fs::remove_file(&old).map_err(failed(&old))?;
        }
    }
    for page in pages {
        let path = dir.join(&page.name);
        std::fs::write(&path, &page.text).map_err(failed(&path))?;
    }
    Ok(())
}

/// The words of the note every page starts with, after its title.
const NOTE: &str = "> Generated by `tierstore-docgen` from ";

/// Whether the file `path` is a page this program wrote: its note follows its title.
fn was_generated(path: &Path) -> Result<bool, Error> {
    let text = std::fs::read_to_string(path).map_err(|source| Error::Read {
        path: path.display().to_string(),
        source,
    })?;
    Ok(text
        .lines()
        .nth(2)
        .is_some_and(|line| line.starts_with(NOTE)))
}

/// The `.md` files of `dir`, by name, in order; none when there is no such directory.
fn written(dir: &Path) -> Result<Vec<String>, Error> {
    let read = |source| Error::Read {
        path: dir.display().to_string(),
        source,
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(why) => return Err(read(why)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let name = entry.map_err(read)?.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".md") {
            names.push(name.into_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// The flags of the program.
#[derive(Debug, Parser)]
#[command(
    name = "tierstore-docgen",
    about = "Writes the generated reference of crates/tierstore/docs/reference, or checks it"
)]
struct Flags {
    /// The root of the repository.
    #[arg(long, value_name = "PATH")]
    root: PathBuf,
    /// The directory of the pages; `crates/tierstore/docs/reference` under the root if not given.
    #[arg(long, value_name = "PATH")]
    out: Option<PathBuf>,
    /// Write the pages, and remove a page that is no longer made.
    #[arg(long, conflicts_with = "check", required_unless_present = "check")]
    write: bool,
    /// Write nothing; exit with status 1 and name each page that differs from what the code gives.
    #[arg(long)]
    check: bool,
}

/// The program: `args` with the program name first. Exit status 0, 1 for pages that cannot be
/// made or written or that are stale (`--check`), 2 for flags that are not valid.
#[must_use]
pub fn main(args: Vec<OsString>) -> ExitCode {
    run(&args, &mut std::io::stdout(), &mut std::io::stderr())
}

/// [`main`], writing to `out` and `err`.
fn run(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> ExitCode {
    let flags = match Flags::try_parse_from(args) {
        Ok(flags) => flags,
        Err(usage) => {
            let text = usage.to_string();
            return if usage.use_stderr() {
                let _ = err.write_all(text.as_bytes());
                ExitCode::from(2)
            } else {
                let _ = out.write_all(text.as_bytes());
                ExitCode::SUCCESS
            };
        }
    };
    let dir = flags.out.unwrap_or_else(|| flags.root.join(OUT_DIR));
    let done = pages(&Repo::new(&flags.root)).and_then(|pages| {
        if flags.write {
            write(&dir, &pages).map(|()| Vec::new())
        } else {
            stale(&dir, &pages)
        }
    });
    report(&dir, done, err)
}

/// The exit status of a run that ended with `done` (the stale pages of `dir`, or why it failed),
/// with what it says on `err`.
fn report(dir: &Path, done: Result<Vec<String>, Error>, err: &mut dyn Write) -> ExitCode {
    match done {
        Ok(stale) if stale.is_empty() => ExitCode::SUCCESS,
        Ok(stale) => {
            let _ = writeln!(
                err,
                "tierstore-docgen: these pages of {} differ from what the code gives: {}; run \
                 `{WRITE_COMMAND}`",
                dir.display(),
                stale.join(", ")
            );
            ExitCode::from(1)
        }
        Err(why) => {
            let _ = writeln!(err, "tierstore-docgen: {why}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod testing;

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
