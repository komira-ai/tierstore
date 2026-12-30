//! The help of the verbs `attachments`, `gc`, `gc legacy`, `mount` and `unmount`, held to the
//! sections of the command reference in `tests/command_reference.md`: the file the tests of the
//! Mojo verbs hold their help to as well, so that both programs print the same words.

use std::ffi::OsString;

use super::testing::{args, status};
use super::{attachments, gc_legacy};

/// The command reference the Mojo verbs are held to.
const PAGE: &str = include_str!("../../../tests/command_reference.md");

/// The commands of the page, in its order, as the words after `tierstore`.
const COMMANDS: [&[&str]; 5] = [
    &["attachments"],
    &["gc"],
    &["gc", "legacy"],
    &["mount"],
    &["unmount"],
];

/// A command of the page: its words after `tierstore` and the help in its text fence.
struct Section {
    words: Vec<String>,
    help: String,
}

/// The commands of `page` and their help, read as `tierstore-docs-cli` reads a page: `## <words>`
/// headings, each followed by a blank line and a `text` fence that holds the help.
fn sections(page: &str) -> Vec<Section> {
    let mut lines = page.lines();
    let mut found = Vec::new();
    while let Some(line) = lines.next() {
        let Some(heading) = line.strip_prefix("## tierstore") else {
            continue;
        };
        assert_eq!(
            lines.next(),
            Some(""),
            "`{line}` is not followed by a blank line"
        );
        let fence = lines.next().and_then(|fence| fence.strip_suffix("text"));
        assert!(fence.is_some(), "`{line}` is not followed by a text fence");
        let fence = fence.unwrap_or_default();
        let mut help = String::new();
        for text in lines.by_ref().take_while(|text| *text != fence) {
            help.push_str(text);
            help.push('\n');
        }
        let words = heading.split_whitespace().map(str::to_owned).collect();
        found.push(Section { words, help });
    }
    found
}

/// What each command of `commands` prints for `--help` (status 0, nothing on stderr) against its
/// section of `page`: the commands whose help differs or whose section is missing, each named
/// with both texts; empty when every help is its section's.
fn mismatches(
    page: &str,
    commands: &[&[&str]],
    printed: &dyn Fn(&[&str]) -> String,
) -> Vec<String> {
    let sections = sections(page);
    commands
        .iter()
        .filter_map(|words| {
            let name = format!("tierstore {}", words.join(" "));
            let Some(section) = sections.iter().find(|section| section.words == *words) else {
                return Some(format!("{name}: the page has no section"));
            };
            let help = printed(words);
            (help != section.help).then(|| {
                format!(
                    "{name}: the page holds\n{}and the program prints\n{help}",
                    section.help
                )
            })
        })
        .collect()
}

/// What `tierstore <words> --help` prints, run as the binary runs it: asserts the status is 0 and
/// that nothing is written to stderr, and gives stdout.
fn printed(words: &[&str]) -> String {
    let mut all = words.to_vec();
    all.push("--help");
    let args = args(&all);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(words, &args, &mut out, &mut err);
    assert_eq!(
        format!("{code:?}"),
        status(0),
        "tierstore {}",
        words.join(" ")
    );
    assert_eq!(err, b"", "tierstore {}", words.join(" "));
    String::from_utf8_lossy(&out).into_owned()
}

/// The entry point of the verb that `words` name, with the knobs of a run that never starts.
fn run(
    words: &[&str],
    args: &[OsString],
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> std::process::ExitCode {
    match words[0] {
        "attachments" => attachments::run(args, out, err),
        "gc" => gc_legacy::run(args, out, err),
        "mount" => {
            let knobs = super::mount::Knobs {
                mounter: super::mount_system::system(),
                sleeper: &crate::TokioSleeper,
                stop: std::future::pending::<()>(),
            };
            super::mount::run_mount_with(args, out, err, knobs)
        }
        _ => super::mount::run_unmount_with(args, out, err, super::mount_system::system()),
    }
}

/// Asserts that the page holds exactly the sections of the five verbs, in order, each fenced.
///
/// Catches a section added, dropped or renamed in the page without this test, and the Mojo verbs
/// being held to a page that lacks one of them.
#[test]
fn the_page_holds_the_five_sections_in_order() {
    let found: Vec<Vec<String>> = sections(PAGE).into_iter().map(|s| s.words).collect();
    let expected: Vec<Vec<String>> = COMMANDS
        .iter()
        .map(|words| words.iter().map(|word| (*word).to_owned()).collect())
        .collect();
    assert_eq!(found, expected);
}

/// Asserts that the help each verb prints for `--help`, with status 0 and nothing on stderr, is
/// the text of its section of the page, byte for byte.
///
/// Catches a flag or a description whose help changed without the page (which the Mojo verbs are
/// held to) changing with it, and the other way round.
#[test]
fn the_help_of_each_verb_is_its_section_of_the_page() {
    let wrong = mismatches(PAGE, &COMMANDS, &printed);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Asserts that a page whose section differs by one byte is reported as a mismatch that names the
/// command, and that a page without a section is reported as missing it.
///
/// Catches a comparison that passes whatever the page holds.
#[test]
fn a_section_that_differs_by_one_byte_or_is_missing_is_reported() {
    let changed = PAGE.replacen("Print help", "Print helP", 1);
    assert_ne!(changed, PAGE);
    let wrong = mismatches(&changed, &COMMANDS, &printed);
    assert!(!wrong.is_empty());
    assert!(
        wrong.iter().all(|line| line.starts_with("tierstore ")),
        "{wrong:?}"
    );
    assert!(wrong[0].contains("the page holds"), "{wrong:?}");
    let without = PAGE.replacen("## tierstore unmount", "## tierstore unmounted", 1);
    assert_eq!(
        mismatches(&without, &COMMANDS, &printed),
        ["tierstore unmount: the page has no section"]
    );
}
