//! The programs the build of the documentation runs over the files it shows
//! (`crates/tierstore/docs.toml`, built by `crates/tierstore/BUCK`'s `docs_site`). The two over
//! configuration files load a file as a start loads it, through [`Cli::check_config_text`], and
//! read none of the files it names, so a page's file may name key files and directories of a real
//! host; the test of the cookbook runs its programs against a `tierstore` it starts, and the check
//! of the command reference runs the `--help` of the `tierstore` it is given.
//!
//! - [`config_block`] (`tierstore-docs-config FILE DIR`) is the runner the build binds to the
//!   TOML blocks of the pages (`[code.runner] toml = "tierstore-config"`): docblocks writes a
//!   block's text to `FILE` and runs it in `DIR`. It exits 0 and prints nothing when the file
//!   loads and has no key this release does not know; else it prints what a start prints (the
//!   warnings, or the refusal) on stderr and exits 1 for warnings, 2 for a refusal. A block a page
//!   shows is a file an operator may copy: a key this release would ignore is a fault there.
//! - [`examples`] (`tierstore-docs-examples FILE...`) is the test of the example files
//!   (`crates/tierstore/config-examples`, the `doc_examples` target `examples`): each `FILE` is a
//!   `tierstore.toml`, and its [`verdict`] must equal the `expected.txt` beside it, written by
//!   hand. It prints each difference on stderr and exits 1 if there is one.
//! - [`cli::cli_reference`] (`tierstore-docs-cli PAGE EXE`) is the check of the command reference
//!   the build writes from the `--help` of `tierstore` (the `doc_examples` target
//!   `cli_reference`): the help of each command of the page must be the one the program prints.
//! - [`cookbook()`] (`tierstore-docs-cookbook NODE PAGE DIR`) is the test of one example of the
//!   cookbook (`crates/tierstore/examples/cookbook`, the `doc_examples` targets `cookbook_*`): the
//!   node `NODE` started on the node file of the page `PAGE`, the program of the page run against
//!   it, and what it printed compared with the `expected.txt` of `DIR`, written by hand.
//!
//! The real `tierstore --config FILE --check-config`, which also reads the key files, runs in a
//! block of `docs/configure.md`, on a file whose key file the block before it writes.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use tierstore::server::cli::Cli;

pub mod cli;
mod cookbook;

pub use cookbook::cookbook;

/// The name of the expected file of each example, beside its `tierstore.toml` or its program.
pub const EXPECTED: &str = "expected.txt";

/// What the loader says of the file `text`, as an expected file holds it: `exit 0` and the
/// warning of each key this release does not know, one to a line, or `exit 2` and the refusal a
/// start prints (`tierstore: <message>`); each line ends in a newline.
#[must_use]
pub fn verdict(text: &str) -> String {
    let (status, said) = checked(text);
    format!("exit {status}\n{said}")
}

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

/// `tierstore-docs-examples FILE...`: each `FILE` an example's `tierstore.toml`, whose
/// [`verdict`] must equal the [`EXPECTED`] file beside it byte for byte. Writes each difference,
/// and each file that cannot be read, to `out`; the exit status is 0 when every example matched,
/// 1 when one did not, 2 when no file is given.
pub fn examples(args: &[OsString], out: &mut dyn Write) -> u8 {
    if args.is_empty() {
        say(out, "usage: tierstore-docs-examples FILE...\n");
        return 2;
    }
    let mut failed = false;
    for file in args {
        let file = Path::new(file);
        let expected_file = file.with_file_name(EXPECTED);
        let wrong = match (read(file), read(&expected_file)) {
            (Ok(text), Ok(expected)) => {
                let found = verdict(&text);
                (found != expected).then(|| {
                    format!(
                        "{}: the loader says\n{found}and {} holds\n{expected}",
                        file.display(),
                        expected_file.display()
                    )
                })
            }
            (Err(why), _) | (_, Err(why)) => Some(why),
        };
        if let Some(wrong) = wrong {
            say(out, &wrong);
            failed = true;
        }
    }
    u8::from(failed)
}

/// The text of the file at `path`, or the line that says why it cannot be read.
fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|why| format!("cannot read {}: {why}\n", path.display()))
}

/// Writes `text` to `out`; a stream that cannot be written to has no one to tell.
fn say(out: &mut dyn Write, text: &str) {
    out.write_all(text.as_bytes()).ok();
}
