//! The check of the command reference (`tierstore-docs-cli PAGE EXE`), with this crate's own
//! program as `EXE`: the pages of `tests/cli/`, written by hand as cli_reference writes the page of
//! that program (`page.md` from its help now, `changed_flag.md` from its help before the text of
//! its flag `--help` changed), pages in a scratch directory that cli_reference does not write, a
//! command whose help cannot be had, and the arguments the check refuses.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use tierstore_docs::cli::{HELP, cli_reference};
use tierstore_testkit::dir::TestDir;

/// This crate's check, which also answers `--help`: the program of the pages here.
const BIN: &str = env!("CARGO_BIN_EXE_tierstore-docs-cli");

/// The heading and the sentence on top of every page cli_reference writes of `BIN`.
const TOP: &str = "# tierstore-docs-cli command reference\n\nEach command of `tierstore-docs-cli` \
                   and the help it prints with `--help`.\n";

/// The path of the fixture `name` under `tests/cli/`.
fn fixture(name: &str) -> OsString {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/cli")
        .join(name)
        .into_os_string()
}

/// The page `text` written as `name` in `dir`, by its path.
fn write(dir: &Path, name: &str, text: &str) -> OsString {
    let path = dir.join(name);
    std::fs::write(&path, text)
        .unwrap_or_else(|why| panic!("cannot write {}: {why}", path.display()));
    path.into_os_string()
}

/// The check run on `args`: its status, what it wrote to stdout, and to stderr.
fn checked(args: &[OsString]) -> (u8, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = cli_reference(args, &mut out, &mut err);
    (
        status,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

/// Asserts that the page of the program's help as it is now passes, with nothing said, and that
/// the page written while its flag `--help` had another text (`changed_flag.md`, which differs
/// from `page.md` in that one line) is refused with status 1, naming the command and showing the
/// help the page holds and the one the program prints. Catches a page that is not remade when
/// the help of a flag changes: the page the build puts on the site must be the help of the
/// program built beside it.
#[test]
fn a_changed_flag_help_changes_the_page() {
    let page = std::fs::read_to_string(fixture("page.md")).unwrap();
    assert_eq!(
        page,
        format!("{TOP}\n## tierstore-docs-cli\n\n```text\n{HELP}```\n")
    );
    assert_eq!(
        checked(&[fixture("page.md"), BIN.into()]),
        (0, String::new(), String::new())
    );
    let before = HELP.replace(
        "  --help  Print this help and exit\n",
        "  --help  Print help\n",
    );
    assert_ne!(before, HELP);
    let changed = std::fs::read_to_string(fixture("changed_flag.md")).unwrap();
    assert_eq!(changed, page.replace(HELP, &before));
    assert_eq!(
        checked(&[fixture("changed_flag.md"), BIN.into()]),
        (
            1,
            String::new(),
            format!("tierstore-docs-cli: the page holds\n{before}and the program prints\n{HELP}")
        )
    );
}

/// Asserts that a page cli_reference does not write is refused with status 1 and one line that
/// names the page and what is wrong with it: a first line that is not the H1, a heading of
/// another program, a heading followed by no fence, one followed by a line that is not blank, a fence of two backticks, a fence of tildes,
/// a fence that is not closed, and a page of no command. Catches a page read as fewer commands
/// than it lists, which would check less than the site shows.
#[test]
fn a_page_not_written_by_cli_reference_is_refused() {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "cli-reference-pages");
    let section =
        |heading: &str, fence: &str| format!("\n{heading}\n\n{fence}text\n{HELP}{fence}\n");
    let cases = [
        (
            format!(
                "# tierstore-docs-cli\n{}",
                section("## tierstore-docs-cli", "```")
            ),
            "the first line is not `# NAME command reference`",
        ),
        (
            format!("{TOP}{}", section("## tierstore-docs-clix", "```")),
            "`## tierstore-docs-clix` is not a command of `tierstore-docs-cli`",
        ),
        (
            format!("{TOP}\n## tierstore-docs-cli\n\n{HELP}"),
            "`## tierstore-docs-cli` is not followed by a blank line and a text fence",
        ),
        (
            format!("{TOP}\n## tierstore-docs-cli\nnot blank\n```text\n{HELP}```\n"),
            "`## tierstore-docs-cli` is not followed by a blank line and a text fence",
        ),
        (
            format!("{TOP}{}", section("## tierstore-docs-cli", "``")),
            "`## tierstore-docs-cli` is not followed by a blank line and a text fence",
        ),
        (
            format!("{TOP}{}", section("## tierstore-docs-cli", "~~~")),
            "`## tierstore-docs-cli` is not followed by a blank line and a text fence",
        ),
        (
            format!("{TOP}\n## tierstore-docs-cli\n\n```text\n{HELP}"),
            "the fence of `## tierstore-docs-cli` is not closed",
        ),
        (TOP.to_owned(), "the page lists no command"),
    ];
    for (n, (text, why)) in cases.iter().enumerate() {
        let page = write(&dir, &format!("page-{n}.md"), text);
        let said = format!("{}: {why}\n", Path::new(&page).display());
        assert_eq!(
            checked(&[page, BIN.into()]),
            (1, String::new(), said),
            "{text}"
        );
    }
}

/// Asserts that a command whose help the program does not print fails the check with status 1,
/// naming the command: one whose `--help` exits other than 0 (`tierstore-docs-cli extra --help` is
/// a usage error of the check, status 2), beside one whose help is the page's; a program that
/// cannot be run; and an empty path for it, which has no absolute path. Catches a page passed while its program prints no help for one of its commands.
#[test]
fn a_command_whose_help_cannot_be_had_fails() {
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "cli-reference-runs");
    let extra = format!(
        "{TOP}\n## tierstore-docs-cli\n\n```text\n{HELP}```\n\n## tierstore-docs-cli extra\n\n```text\n{HELP}```\n"
    );
    let page = write(&dir, "extra.md", &extra);
    assert_eq!(
        checked(&[page, BIN.into()]),
        (
            1,
            String::new(),
            "tierstore-docs-cli extra: --help ended with exit status: 2\n".to_owned()
        )
    );
    let missing = dir.join("no-such-program");
    assert_eq!(
        checked(&[fixture("page.md"), missing.clone().into_os_string()]),
        (
            1,
            String::new(),
            format!(
                "tierstore-docs-cli: cannot run {}: No such file or directory (os error 2)\n",
                missing.display()
            )
        )
    );
    let (status, out, err) = checked(&[fixture("page.md"), OsString::new()]);
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(
        err.starts_with("tierstore-docs-cli: cannot run : "),
        "{err}"
    );
    assert_eq!(err.lines().count(), 1, "{err}");
}

/// Asserts the arguments: `--help` alone prints the help on stdout with status 0; no argument,
/// one, or three are a usage error with status 2; a page that cannot be read is status 2 and says
/// so. Catches the check passing when the build gives it no page.
#[test]
fn the_check_refuses_bad_arguments_and_a_missing_page() {
    assert_eq!(
        checked(&["--help".into()]),
        (0, HELP.to_owned(), String::new())
    );
    let usage = "usage: tierstore-docs-cli PAGE EXE\n".to_owned();
    for args in [
        vec![],
        vec![fixture("page.md")],
        vec![fixture("page.md"), BIN.into(), BIN.into()],
    ] {
        assert_eq!(
            checked(&args),
            (2, String::new(), usage.clone()),
            "{args:?}"
        );
    }
    let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), "cli-reference-missing");
    let gone = dir.join("gone.md");
    let (status, out, err) = checked(&[gone.clone().into_os_string(), BIN.into()]);
    assert_eq!((status, out.as_str()), (2, ""));
    assert!(
        err.starts_with(&format!("cannot read {}: ", gone.display())),
        "{err}"
    );
}

/// Asserts that the binary forwards its arguments and its status: `--help` prints the help with
/// status 0, and the page of its help passes; no argument is status 2 with the usage on stderr.
#[test]
fn the_binary_forwards_its_arguments_and_status() {
    let out = Command::new(BIN).arg("--help").output().unwrap();
    assert_eq!(
        (out.status.code(), String::from_utf8(out.stdout).unwrap()),
        (Some(0), HELP.to_owned())
    );
    let out = Command::new(BIN)
        .arg(fixture("page.md"))
        .arg(BIN)
        .output()
        .unwrap();
    assert_eq!((out.status.code(), out.stderr), (Some(0), Vec::new()));
    let out = Command::new(BIN).output().unwrap();
    assert_eq!(
        (out.status.code(), String::from_utf8(out.stderr).unwrap()),
        (Some(2), "usage: tierstore-docs-cli PAGE EXE\n".to_owned())
    );
}
