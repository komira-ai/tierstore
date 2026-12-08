//! `tierstore-examples-check <root>`: every example of `examples/` compiled into the program
//! ([`EXAMPLES`]; those of [`bundled::LEFT_OUT`] are not) run by [`run`] against the `tierstore`
//! a release's package put below `<root>`. It is the driver of the black-box test of a clean
//! install (crates/tierstore-blackbox, README.md, "The examples on a clean install"): the runner
//! of that test unpacks the release's package and the example's client onto a clean system and
//! runs this program with the root it unpacked them onto, `/` in a container of a bare Linux
//! image, a fresh directory of the job's on a Mac.
//!
//! What it takes from the root:
//!
//! - `tierstore` at the path the release's package of the system puts it ([`installed_binary`]):
//!   `usr/libexec/tierstore/tierstore` on Linux (the Debian package), `tierstore` on macOS (the
//!   top of the release's tarball);
//! - the client and its tools: `<root>/usr/bin` is searched before the program's own `PATH`
//!   (`run::Options::path_before`), where the test puts the client; a program started with no
//!   `PATH`, as a farm Mac's job is, searches the system's default (`steps::DEFAULT_PATH`) after
//!   it, where the Mac's `make` and `cc` are;
//! - `cc`: Debian's `gcc` makes `/usr/bin/cc` with `update-alternatives` in its maintainer
//!   script, which unpacking a package does not run. When `<root>/usr/bin` has `gcc` and no `cc`,
//!   the check makes the link the script makes, `<root>/e/alternatives/cc` to that `gcc`, and
//!   searches that directory first.
//!
//! It writes below `<root>/e` alone, which must not exist (a fresh root): each example's files
//! in `e/examples/<name>`, its work directory `e/work/<name>`, and `e/t`, the commands' `TMPDIR`,
//! short enough for the Unix socket a client binds there (at most 104 bytes on macOS).
//!
//! It prints `PASS <name>` and the example's report on standard output for each example that
//! passed, `FAIL <name>` and what differs, or why the run ended, on standard error for each that
//! did not, and goes on to the next. It exits 0 when every example passed, 1 when one did not or
//! the root cannot be used (no `tierstore` there, `e` there already), and 2 when its arguments are
//! not one absolute path or the system is one no release is packaged for.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::bundled::{self, Bundled, EXAMPLES};
use crate::error::{Error, io_at};
use crate::run::{Options, run};

/// The directory below the root the check writes to.
pub const WORK: &str = "e";

/// Where the release's package of the system `os` (`std::env::consts::OS`) puts `tierstore`,
/// relative to the root; `None` for a system no release is packaged for.
pub fn installed_binary(os: &str) -> Option<&'static str> {
    match os {
        "linux" => Some("usr/libexec/tierstore/tierstore"),
        "macos" => Some("tierstore"),
        _ => None,
    }
}

/// The program's command line: the root, when it is the one argument and an absolute path.
fn root_of(args: impl IntoIterator<Item = OsString>) -> Option<PathBuf> {
    let mut args = args.into_iter().skip(1);
    let root = PathBuf::from(args.next()?);
    (args.next().is_none() && root.is_absolute()).then_some(root)
}

/// Makes `<work>/alternatives/cc`, a link to `<root>/usr/bin/gcc`, when `<root>/usr/bin` has
/// `gcc` and no `cc`, and gives the directory to search first; `None` when no link is wanted.
///
/// # Errors
/// The directory or the link cannot be made.
pub fn cc_alternative(root: &Path, work: &Path) -> Result<Option<PathBuf>, Error> {
    let bin = root.join("usr/bin");
    let gcc = bin.join("gcc");
    if bin.join("cc").exists() || !gcc.exists() {
        return Ok(None);
    }
    let dir = work.join("alternatives");
    fs::create_dir(&dir).map_err(io_at(&dir))?;
    let link = dir.join("cc");
    std::os::unix::fs::symlink(&gcc, &link).map_err(io_at(&link))?;
    Ok(Some(dir))
}

/// Runs `example` from the files written below `work`, against `tierstore`, with `first`
/// searched before the program's `PATH`: what it printed, and whether it passed.
fn check_one(
    example: &Bundled,
    tierstore: &Path,
    work: &Path,
    first: &[PathBuf],
) -> (String, bool) {
    let dir = work.join("examples").join(example.name);
    let options = Options {
        example: dir.clone(),
        tierstore: tierstore.to_path_buf(),
        work: work.join("work").join(example.name),
        tmp: Some(work.join("t")),
        config: None,
        path_before: first.to_vec(),
    };
    let report = bundled::write(example, &dir).and_then(|()| run(&options));
    match report {
        Ok(report) if report.passed() => {
            (format!("PASS {}\n{}", example.name, report.actual), true)
        }
        Ok(report) => (
            format!("FAIL {}\n{}", example.name, report.describe()),
            false,
        ),
        Err(error) => (format!("FAIL {}: {error}\n", example.name), false),
    }
}

/// The check of the root `root`, whose `tierstore` is at `installed` below it, with `examples`:
/// whether every example passed.
///
/// # Errors
/// The root has no `tierstore` at `installed`, or the directory the check writes to cannot be
/// made (it is there already).
pub fn check(
    root: &Path,
    installed: &str,
    examples: &[Bundled],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<bool, Error> {
    let binary = root.join(installed);
    if !binary.is_file() {
        return Err(Error::Invalid {
            file: binary,
            why: "the release's package did not put tierstore here".to_owned(),
        });
    }
    let work = root.join(WORK);
    fs::create_dir(&work).map_err(io_at(&work))?;
    let sources = work.join("examples");
    fs::create_dir(&sources).map_err(io_at(&sources))?;
    let mut first = vec![root.join("usr/bin")];
    if let Some(dir) = cc_alternative(root, &work)? {
        let _ = writeln!(
            out,
            "cc: {} -> {}",
            dir.join("cc").display(),
            root.join("usr/bin/gcc").display()
        );
        first.insert(0, dir);
    }
    let mut passed = true;
    for example in examples {
        let (text, ok) = check_one(example, &binary, &work, &first);
        let _ = if ok {
            out.write_all(text.as_bytes())
        } else {
            err.write_all(text.as_bytes())
        };
        passed &= ok;
    }
    Ok(passed)
}

/// The program with the examples `examples`: the exit status of the command line `args` (the
/// program's name first) on the system `os`.
pub fn main_with(
    args: impl IntoIterator<Item = OsString>,
    os: &str,
    examples: &[Bundled],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let Some(root) = root_of(args) else {
        let _ = writeln!(
            err,
            "usage: tierstore-examples-check <root>, the root an absolute path"
        );
        return 2;
    };
    let Some(installed) = installed_binary(os) else {
        let _ = writeln!(
            err,
            "tierstore-examples-check: no release of tierstore is packaged for {os}"
        );
        return 2;
    };
    match check(&root, installed, examples, out, err) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(error) => {
            let _ = writeln!(err, "tierstore-examples-check: {error}");
            1
        }
    }
}

/// The program: [`main_with`] with every example compiled in ([`EXAMPLES`]).
pub fn main(
    args: impl IntoIterator<Item = OsString>,
    os: &str,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    main_with(args, os, EXAMPLES, out, err)
}
