//! The programs the build of the documentation runs over the files it shows
//! (`crates/tierstore/docs.toml`, built by `crates/tierstore/BUCK`'s `docs_site`).
//!
//! - [`config_block`] (`tierstore-docs-config FILE DIR`) loads a file as a start loads it,
//!   through [`Cli::check_config_text`], and reads none of the files it names, so a page's file
//!   may name key files and directories of a real host. It is the runner the build binds to the
//!   TOML blocks of the pages (`[code.runner] toml = "tierstore-config"`): docblocks writes a
//!   block's text to `FILE` and runs it in `DIR`. It exits 0 and prints nothing when the file
//!   loads and has no key this release does not know; else it prints what a start prints (the
//!   warnings, or the refusal) on stderr and exits 1 for warnings, 2 for a refusal. A block a page
//!   shows is a file an operator may copy: a key this release would ignore is a fault there.
//! - [`examples`] (`tierstore-docs-examples --sh SH --tierstore TIERSTORE CHECK...`) is the test of
//!   the example files (`crates/tierstore/config-examples`, the `doc_examples` target `examples`):
//!   each `CHECK` is an example's `check.sh`, run by the shell `SH` in a copy of its directory with
//!   the node `TIERSTORE` as the one `tierstore` on its `PATH`, and what it prints (stdout and
//!   stderr as they came) and then its exit status must equal the [`EXPECTED`] file beside it,
//!   written by hand. It prints each difference on stderr and exits 1 if there is one.
//! - [`cli::cli_reference`] (`tierstore-docs-cli PAGE EXE`) is the check of the command reference
//!   the build writes from the `--help` of `tierstore` (the `doc_examples` target
//!   `cli_reference`): the help of each command of the page must be the one the program prints.
//! - [`cookbook()`] (`tierstore-docs-cookbook NODE PAGE DIR`) is the test of one example of the
//!   cookbook (`crates/tierstore/examples/cookbook`, the `doc_examples` targets `cookbook_*`): the
//!   node `NODE` started on the node file of the page `PAGE` (and, where that file reads a bucket
//!   of an S3 store, the loopback S3 service of `objstore_s3::s3::fake` in place of the store),
//!   the program of the page run against it with the arguments of the page's command line, and
//!   what it printed compared with the [`EXPECTED`] file of `DIR`, written by hand.
//! - [`trees()`] (`tierstore-docs-trees NODE PAGE FILE FOLDERS`) is the test of the page of trees
//!   (`crates/tierstore/docs/trees.md`, the `doc_examples` target `trees_page`): the node `NODE`
//!   started on the package's node file `FILE` (with the loopback S3 service of
//!   `objstore_s3::s3::fake` in place of its store), and the page's `tierstore tree` commands run
//!   against it as the page writes them, in a copy of the folders `FOLDERS`, each printing what
//!   the page shows.
//!
//! The `check.sh` of an example runs the real `tierstore --config FILE --check-config`, which also
//! reads the key files, as a block of `docs/configure.md` does.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use tierstore::server::cli::Cli;

pub mod cli;
mod cookbook;
mod trees;

pub use cookbook::cookbook;
pub use trees::trees;

/// The name of the expected file of each example, written by hand: beside a configuration
/// example's [`CHECK`], what the script prints and then its exit status; beside a program of the
/// cookbook, what the program prints.
pub const EXPECTED: &str = "expected.txt";

/// The name of each example's script: it checks the example's file with the real `tierstore`.
pub const CHECK: &str = "check.sh";

/// The status of a start's check of `text` (0 when it loads, 2 when it is refused) and what the
/// start prints for it, one line each, each ending in a newline.
fn checked(text: &str) -> (u8, String) {
    let (status, lines) = match Cli::check_config_text(text) {
        Ok(warnings) => (0, warnings),
        Err(why) => (2, vec![format!("tierstore: {why}")]),
    };
    (
        status,
        lines.iter().map(|line| format!("{line}\n")).collect(),
    )
}

/// `tierstore-docs-config FILE DIR`: the runner of a TOML block, whose text docblocks wrote to
/// `FILE` (`DIR` is the block's directory, which it does not use). Writes what a start would
/// print to `stderr`; the exit status is 0 for a file that loads with no warning, 1 for one with a
/// warning, 2 for a refused file, a file that cannot be read, or arguments that are not two.
pub fn config_block(args: &[OsString], stderr: &mut dyn Write) -> u8 {
    let [file, _dir] = args else {
        say(stderr, "usage: tierstore-docs-config FILE DIR\n");
        return 2;
    };
    let text = match read(Path::new(file)) {
        Ok(text) => text,
        Err(why) => {
            say(stderr, &why);
            return 2;
        }
    };
    let (status, said) = checked(&text);
    say(stderr, &said);
    match status {
        0 if said.is_empty() => 0,
        0 => 1,
        _ => 2,
    }
}

/// The usage line of [`examples`].
const EXAMPLES_USAGE: &str =
    "usage: tierstore-docs-examples --sh SH --tierstore TIERSTORE CHECK...\n";

/// `tierstore-docs-examples --sh SH --tierstore TIERSTORE CHECK...`: each `CHECK` an example's
/// [`CHECK`] script, run in a directory of its own under `scratch`
/// (`tierstore-docs-example.<process id>.<index>`, removed after) as `SH check.sh` in a copy of
/// the script's directory, with `TIERSTORE` the one `tierstore` on its `PATH`; what it
/// printed and then its exit status must equal the [`EXPECTED`] file beside it, byte for byte.
/// An example whose expected file is not there fails, whatever the script prints. Writes each
/// difference, and each example that could not be run, to `out`; the exit status is 0 when every
/// example matched, 1 when one did not, 2 when the flags are not the two above, in that order,
/// followed by at least one script.
pub fn examples(args: &[OsString], scratch: &Path, out: &mut dyn Write) -> u8 {
    let [sh_flag, sh, tierstore_flag, tierstore, checks @ ..] = args else {
        say(out, EXAMPLES_USAGE);
        return 2;
    };
    if sh_flag != "--sh" || tierstore_flag != "--tierstore" || checks.is_empty() {
        say(out, EXAMPLES_USAGE);
        return 2;
    }
    let mut failed = false;
    for (index, check) in checks.iter().enumerate() {
        let check = Path::new(check);
        let expected_file = check.with_file_name(EXPECTED);
        let work = scratch.join(format!(
            "tierstore-docs-example.{}.{index}",
            std::process::id()
        ));
        let wrong = match read(&expected_file).and_then(|expected| {
            run_check(check, Path::new(sh), Path::new(tierstore), &work)
                .map(|found| (found, expected))
        }) {
            Ok((found, expected)) => (found != expected).then(|| {
                format!(
                    "{}: it prints\n{found}and {} holds\n{expected}",
                    check.display(),
                    expected_file.display()
                )
            }),
            Err(why) => Some(why),
        };
        if let Some(wrong) = wrong {
            say(out, &wrong);
            failed = true;
        }
    }
    u8::from(failed)
}

/// Runs the example script `check` as [`examples`] does, in `work`, a directory that is not there
/// yet: `work/files` holds a copy of each file of the script's directory but [`EXPECTED`], and is
/// where the script runs, as `SH check.sh`, with an empty environment but `PATH`, which is
/// `work/bin`, where `sh` and `tierstore` are links to `sh` and `tierstore`. Returns what the
/// script printed, stdout and stderr in the order they came, and then the line
/// `exit status: <status>`; `work` is removed after. The error is the line that says what could
/// not be done.
fn run_check(check: &Path, sh: &Path, tierstore: &Path, work: &Path) -> Result<String, String> {
    let ran = run_in(check, sh, tierstore, work);
    std::fs::remove_dir_all(work).ok();
    ran
}

/// [`run_check`] without the removal of `work`.
fn run_in(check: &Path, sh: &Path, tierstore: &Path, work: &Path) -> Result<String, String> {
    // Absolute, as the script runs in another directory and finds its programs by `PATH`.
    let work = &std::path::absolute(work).map_err(cannot("find", work))?;
    let bin = work.join("bin");
    let files = work.join("files");
    let output = work.join("output");
    for dir in [work, &bin, &files] {
        std::fs::create_dir(dir).map_err(cannot("make", dir))?;
    }
    for (name, target) in [("sh", sh), ("tierstore", tierstore)] {
        let target = std::path::absolute(target).map_err(cannot("find", target))?;
        let link = bin.join(name);
        std::os::unix::fs::symlink(&target, &link).map_err(cannot("link", &link))?;
    }
    let from = check.with_file_name(".");
    for entry in std::fs::read_dir(&from).map_err(cannot("list", &from))? {
        let source = entry.map_err(cannot("list", &from))?.path();
        if source.is_file() && source.file_name() != Some(EXPECTED.as_ref()) {
            let copy = files.join(source.file_name().unwrap_or_default());
            std::fs::copy(&source, &copy).map_err(cannot("copy", &source))?;
        }
    }
    let said = std::fs::File::create(&output).map_err(cannot("make", &output))?;
    let said_too = said.try_clone().map_err(cannot("make", &output))?;
    let status = std::process::Command::new(bin.join("sh"))
        .arg(CHECK)
        .current_dir(&files)
        .env_clear()
        .env("PATH", &bin)
        .stdin(std::process::Stdio::null())
        .stdout(said)
        .stderr(said_too)
        .status()
        .map_err(cannot("run", sh))?;
    let printed = read(&output)?;
    Ok(format!("{printed}{status}\n"))
}

/// The line that says the action `what` could not be done to `path`, and why.
fn cannot(what: &str, path: &Path) -> impl FnOnce(std::io::Error) -> String {
    let path = path.display().to_string();
    let what = what.to_owned();
    move |why| format!("cannot {what} {path}: {why}\n")
}

/// The text of the file at `path`, or the line that says why it cannot be read.
fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|why| format!("cannot read {}: {why}\n", path.display()))
}

/// Writes `text` to `out`; a stream that cannot be written to has no one to tell.
fn say(out: &mut dyn Write, text: &str) {
    out.write_all(text.as_bytes()).ok();
}
