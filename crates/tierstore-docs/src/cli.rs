//! `tierstore-docs-cli PAGE EXE`, the check of the command reference the build writes from the
//! `--help` of `tierstore` (`crates/tierstore/docs.toml`'s `[api] cli`; the page is buildrules'
//! cli_reference's, `:docs_cli_reference`): each command of `PAGE` is run as `EXE <words> --help`,
//! as cli_reference runs it (an environment of `LC_ALL=C` and `NO_COLOR=1` alone, no standard
//! input), and its help must be the one the page holds, byte for byte. So the page the build puts
//! on the site is the help of the program built from the same commit: a flag whose help changed
//! is a page that changed, and a page made from another build is refused.
//!
//! The page is read as cli_reference writes it: `# NAME command reference` on its first line,
//! then for each command a heading `## NAME <words>`, a blank line, a fence of three backticks or
//! more and `text`, the help, and the same fence. Text between the commands is passed over.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::{read, say};

/// What `tierstore-docs-cli --help` prints.
pub const HELP: &str = "\
Holds the command reference the build wrote to the help the program prints now

Usage: tierstore-docs-cli PAGE EXE

Arguments:
  PAGE  The page cli_reference wrote: each command and its help in a text fence
  EXE   The program, run as EXE <words> --help for each command of the page

Options:
  --help  Print this help and exit
";

/// A command of the page: its words after the program's name (none for the program itself) and
/// the help the page holds for it.
struct Section {
    words: Vec<String>,
    help: String,
}

/// `tierstore-docs-cli PAGE EXE`, or `tierstore-docs-cli --help`, which writes [`HELP`] to `out`.
/// Writes each command whose help on the page is not the one `EXE` prints, and why a page cannot
/// be read, to `err`. The exit status is 0 when every command's help is the page's (or for
/// `--help`), 1 when one is not or the page is not one cli_reference writes, 2 when the arguments
/// are not `PAGE EXE` or the page cannot be read.
pub fn cli_reference(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let [page, exe] = args else {
        if args == ["--help"] {
            say(out, HELP);
            return 0;
        }
        say(err, "usage: tierstore-docs-cli PAGE EXE\n");
        return 2;
    };
    let text = match read(Path::new(page)) {
        Ok(text) => text,
        Err(why) => {
            say(err, &why);
            return 2;
        }
    };
    let (name, sections) = match sections(&text) {
        Ok(read) => read,
        Err(why) => {
            say(err, &format!("{}: {why}\n", Path::new(page).display()));
            return 1;
        }
    };
    let mut failed = false;
    for section in sections {
        let command = std::iter::once(name.as_str())
            .chain(section.words.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        let wrong = match help(Path::new(exe), &section.words) {
            Ok(help) if help == section.help => None,
            Ok(help) => Some(format!(
                "{command}: the page holds\n{}and the program prints\n{help}",
                section.help
            )),
            Err(why) => Some(format!("{command}: {why}\n")),
        };
        if let Some(wrong) = wrong {
            say(err, &wrong);
            failed = true;
        }
    }
    u8::from(failed)
}

/// The program's name (the H1's) and the commands of `page`, in its order.
fn sections(page: &str) -> Result<(String, Vec<Section>), String> {
    let mut lines = page.lines();
    let name = lines
        .next()
        .and_then(|line| line.strip_prefix("# "))
        .and_then(|line| line.strip_suffix(" command reference"))
        .ok_or("the first line is not `# NAME command reference`")?;
    let mut sections = Vec::new();
    while let Some(line) = lines.next() {
        let Some(heading) = line.strip_prefix("## ") else {
            continue;
        };
        let words = heading
            .strip_prefix(name)
            .filter(|rest| rest.is_empty() || rest.starts_with(' '))
            .ok_or_else(|| format!("`## {heading}` is not a command of `{name}`"))?;
        let fence = lines
            .next()
            .filter(|line| line.is_empty())
            .and_then(|_| lines.next())
            .and_then(|line| line.strip_suffix("text"))
            .filter(|fence| fence.len() >= 3 && fence.bytes().all(|b| b == b'`'))
            .ok_or_else(|| {
                format!("`## {heading}` is not followed by a blank line and a text fence")
            })?;
        let mut help = String::new();
        loop {
            let line = lines
                .next()
                .ok_or_else(|| format!("the fence of `## {heading}` is not closed"))?;
            if line == fence {
                break;
            }
            help.push_str(line);
            help.push('\n');
        }
        let words = words.split_whitespace().map(str::to_owned).collect();
        sections.push(Section { words, help });
    }
    if sections.is_empty() {
        return Err("the page lists no command".to_owned());
    }
    Ok((name.to_owned(), sections))
}

/// What `exe <words> --help` prints on stdout, run as cli_reference runs it (in the scratch
/// directory, so that nothing it writes lands beside the page), with a newline at its end as the
/// page has; or why it printed no help.
fn help(exe: &Path, words: &[String]) -> Result<String, String> {
    let cannot = |why: std::io::Error| format!("cannot run {}: {why}", exe.display());
    // Absolute, as the build gives the program by a path from the working directory of the check.
    let run = Command::new(std::path::absolute(exe).map_err(cannot)?)
        .args(words)
        .arg("--help")
        .env_clear()
        .env("LC_ALL", "C")
        .env("NO_COLOR", "1")
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .output()
        .map_err(cannot)?;
    if !run.status.success() {
        return Err(format!("--help ended with {}", run.status));
    }
    let help = String::from_utf8_lossy(&run.stdout);
    Ok(format!("{}\n", help.strip_suffix('\n').unwrap_or(&help)))
}
