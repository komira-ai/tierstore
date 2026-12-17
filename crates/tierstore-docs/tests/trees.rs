//! The page of trees (`crates/tierstore/docs/trees.md`) run by the test the build runs it with
//! (`tierstore_docs::trees`), against `tierstore-docs-node`, which is `tierstore` under another
//! name, started on the package's node file with the loopback S3 store in place of its store; and
//! the ways the page fails: a command that prints other lines, a `kept until` time that is not
//! the root the put wrote, a command that fails, a transcript no test runs, a page with no
//! `tierstore tree` transcript, a node file the test cannot start a node on, a node that does not
//! start, folders that are not there and bad arguments. Each runs in a scratch directory of its
//! own and binds loopback only.

#![allow(
    clippy::unwrap_used,
    reason = "an integration test: a failed unwrap is the failure it reports"
)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use tierstore_docs::trees;
use tierstore_testkit::dir::TestDir;

/// The node the page's commands run against.
const NODE: &str = env!("CARGO_BIN_EXE_tierstore-docs-node");

/// A path of the repository.
fn repo(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path)
}

/// The page of trees.
fn page() -> PathBuf {
    repo("crates/tierstore/docs/trees.md")
}

/// The package's node file, which the page's commands read.
fn packaged() -> PathBuf {
    repo("packaging/config.toml")
}

/// The folders the page puts.
fn folders() -> PathBuf {
    repo("crates/tierstore/examples/trees")
}

/// A scratch directory of this test.
fn scratch(name: &str) -> TestDir {
    TestDir::under(env!("CARGO_TARGET_TMPDIR"), name)
}

/// The text of the file at `path`.
fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|why| panic!("{}: {why}", path.display()))
}

/// A file of the scratch directory `dir` called `name`, holding `text`, and its path.
fn scratch_file(dir: &TestDir, name: &str, text: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    path
}

/// The status of the test of the page on `node`, `page`, `file` and `folders` in the scratch
/// directory `dir`, and what it wrote.
fn run_with(node: &Path, page: &Path, file: &Path, folders: &Path, dir: &TestDir) -> (u8, String) {
    let args: Vec<OsString> = [node, page, file, folders]
        .map(|p| p.as_os_str().to_owned())
        .into();
    let mut out = Vec::new();
    let status = trees(&args, dir.path(), &mut out);
    (status, String::from_utf8(out).unwrap())
}

/// The status of the test of the page `page` against the package's node file and folders, in a
/// scratch directory of its own called `name`, and what it wrote.
fn run(page: &Path, name: &str) -> (u8, String) {
    run_with(
        Path::new(NODE),
        page,
        &packaged(),
        &folders(),
        &scratch(name),
    )
}

/// The page with its text changed by `change`, in a scratch directory of its own called `name`:
/// the status of its test and what it wrote, the path the page had, and its text (the directory
/// is gone once this returns).
fn run_changed(
    name: &str,
    change: impl FnOnce(String) -> String,
) -> ((u8, String), PathBuf, String) {
    let dir = scratch(&format!("{name}-page"));
    let changed = change(text(&page()));
    let page = scratch_file(&dir, "trees.md", &changed);
    (run(&page, name), page, changed)
}

/// The first line of the page that starts with `start` and holds `holds`.
fn page_line(start: &str, holds: &str) -> String {
    let text = text(&page());
    let line = text
        .lines()
        .find(|line| line.starts_with(start) && line.contains(holds));
    line.unwrap_or_else(|| panic!("the page has no line starting {start:?} with {holds:?}"))
        .to_owned()
}

/// Asserts that every `tierstore tree` command of the page, run as the page writes it against a
/// node started on the package's node file, prints what the page shows: the id and the counts of
/// each put, a second put that sends nothing, a put with `--ttl 7d` kept until the time of its
/// root, the delete, and the collection without and with `--apply`. Catches a change of what
/// these commands print, of the package's node file or of the folders, that the page does not
/// show.
#[test]
fn the_trees_page_prints_what_it_shows() {
    assert_eq!(run(&page(), "the-page"), (0, String::new()));
}

/// Asserts that a command that prints other lines than the page shows fails the page, naming
/// the page line of the command and the command, and giving both texts in full, and that the
/// commands after it still run, each that differs named too: the report of the second put of
/// `./model` shown with one byte uploaded, and the last collection's shown with one key more.
#[test]
fn a_line_other_than_the_page_shows_fails() {
    let report = page_line("files 2, folders 1, ", "uploaded 0 bytes in 0 objects");
    let changed = report.replace(
        "uploaded 0 bytes in 0 objects",
        "uploaded 1 bytes in 1 objects",
    );
    let summary = page_line("trees ", "; deleted ");
    let (head, keys) = summary.rsplit_once("; deleted ").unwrap();
    let keys: u64 = keys.trim_end_matches(" keys").parse().unwrap();
    let more = format!("{head}; deleted {} keys", keys + 1);
    let ((status, said), page, page_text) = run_changed("other-line", |text| {
        let at = text.rfind(&report).unwrap();
        let text = format!("{}{changed}{}", &text[..at], &text[at + report.len()..]);
        text.replace(&summary, &more)
    });
    let numbered = || page_text.lines().zip(1..);
    let put = numbered()
        .filter(|(line, _)| *line == "$ tierstore tree put ./model")
        .nth(1)
        .unwrap()
        .1;
    let gc = numbered()
        .find(|(line, _)| *line == "$ tierstore tree gc --apply")
        .unwrap()
        .1;
    let head = format!(
        "{}: line {put}: `tierstore tree put ./model` printed\n",
        page.display()
    );
    assert_eq!(status, 1, "{said}");
    assert!(said.starts_with(&head), "{said}");
    let (printed, shown) = said.split_once("and the page shows\n").unwrap();
    assert!(printed.ends_with(&format!("{report}\n")), "{said}");
    assert!(shown.contains(&format!("\n{changed}\n")), "{said}");
    let gc = format!("line {gc}: `tierstore tree gc --apply` printed\n");
    let (_, last) = said.split_once(&gc).unwrap();
    assert!(
        last.contains(&format!("{summary}\nand the page shows\n")),
        "{said}"
    );
    assert!(said.ends_with(&format!("{more}\n")), "{said}");
}

/// Asserts that the time of a `kept until` line is held to the root the put wrote, not to the
/// time the page shows, which is that of one run: the line of the put with `--ttl` showing another
/// time passes, while `deleted` there fails the page, as does a time on the line of a put without
/// `--ttl`, which wrote the root `never`.
#[test]
fn a_kept_until_line_is_held_to_the_root_the_put_wrote() {
    let ttl = page_line("files 1, folders 0, ", "kept until ");
    let (head, time) = ttl.split_once("kept until ").unwrap();
    assert_eq!(time.len(), "2026-12-24T00:00:00Z".len(), "{ttl}");
    let other = format!("{head}kept until 2027-02-03T04:05:06Z");
    let (ran, _, _) = run_changed("kept-other-time", |text| text.replacen(&ttl, &other, 1));
    assert_eq!(ran, (0, String::new()));

    let never = page_line("files 2, folders 1, ", "kept until deleted");
    let changes = [
        (
            "tierstore tree put --ttl 7d ./rollouts/run-42",
            ttl.clone(),
            format!("{head}kept until deleted"),
        ),
        (
            "tierstore tree put ./model",
            never.clone(),
            never.replace("kept until deleted", &format!("kept until {time}")),
        ),
    ];
    for (index, (command, from, to)) in changes.into_iter().enumerate() {
        let ((status, said), _, _) = run_changed(&format!("kept-{index}"), |text| {
            text.replacen(&from, &to, 1)
        });
        assert_eq!(status, 1, "{to}: {said}");
        assert!(
            said.contains(&format!("`{command}` printed\n")),
            "{to}: {said}"
        );
        let (_, shown) = said.split_once("and the page shows\n").unwrap();
        assert!(shown.ends_with(&format!("{to}\n")), "{to}: {said}");
    }
}

/// Asserts that a command that exits with a status other than 0 fails the page, naming the page
/// line, the command and its status, and giving what it printed: a put of a folder that is not
/// there.
#[test]
fn a_command_that_fails_fails_the_page() {
    let dir = scratch("fails-page");
    let page = scratch_file(
        &dir,
        "trees.md",
        "# Trees\n\n```text\n$ tierstore tree put ./missing\nan id\n```\n",
    );
    let (status, said) = run(&page, "fails");
    let head = format!(
        "{}: line 4: `tierstore tree put ./missing` ended with exit status: 1, printing\ntierstore tree put: ",
        page.display()
    );
    assert_eq!(status, 1, "{said}");
    assert!(said.starts_with(&head), "{said}");
    assert!(said.contains("missing"), "{said}");
}

/// Asserts that a transcript whose commands are not all `tierstore tree` commands nor all the
/// commands of the mount is refused before anything runs, naming its line, so that no transcript
/// of the page is left that no test runs: one of another program, and one that mixes a put with
/// a mount. Blocks of other languages, and `text` blocks that do not start with a command, are not
/// transcripts.
#[test]
fn a_transcript_no_test_runs_is_refused() {
    let refusal = "a transcript whose commands are not all `tierstore tree ...` nor all `sudo tierstore mount ...` or `sudo tierstore unmount ...`, so no test runs it";
    let pages = [
        (
            "other",
            "```sh\n$ ls\n```\n\n```text\nls\n```\n\n```text\n$ ls\nmodel\n```\n",
            10,
        ),
        (
            "mixed",
            "```text\n$ tierstore tree put ./model\n$ sudo tierstore mount 00 /mnt/model\n```\n",
            2,
        ),
    ];
    for (name, body, line) in pages {
        let dir = scratch(&format!("refused-{name}"));
        let page = scratch_file(&dir, "trees.md", &format!("# Trees\n\n{body}"));
        let said = format!("{}: line {}: {refusal}\n", page.display(), line + 2);
        assert_eq!(run(&page, name), (1, said), "{name}");
    }
}

/// Asserts that a page with no transcript of `tierstore tree` commands fails: one whose only
/// transcripts are the mount's, which another test runs, and one with none.
#[test]
fn a_page_with_no_tree_transcript_fails() {
    let pages = [
        (
            "mount-only",
            "```text\n$ sudo tierstore mount 00 /mnt/model\nmounted\n$ sudo tierstore unmount /mnt/model\nunmounted\n```\n",
        ),
        ("none", "No commands.\n"),
    ];
    for (name, body) in pages {
        let dir = scratch(&format!("no-tree-{name}"));
        let page = scratch_file(&dir, "trees.md", &format!("# Trees\n\n{body}"));
        let said = format!(
            "{}: the page has no transcript of `tierstore tree` commands\n",
            page.display()
        );
        assert_eq!(run(&page, name), (1, said), "{name}");
    }
}

/// Asserts that a node file the test cannot start the page's node on fails the page, naming
/// what is wrong, before a node starts: one that is not TOML, one with no `s3` interface, one
/// with two, one whose cold store has no `credentials_file`, and one that is not there.
#[test]
fn a_node_file_the_test_cannot_use_fails() {
    let packaged = text(&packaged());
    let s3 = "[[interface]]\ntype   = \"s3\"\n";
    let files = [
        ("not-toml", "[server\n".to_owned(), None),
        (
            "no-s3",
            packaged.replace("type   = \"s3\"", "type   = \"oci\""),
            Some("the node file has not one s3 interface"),
        ),
        (
            "two-s3",
            packaged.replace(
                s3,
                &format!("{s3}params = {{ addresses = [\"127.0.0.1:0\"] }}\n\n{s3}"),
            ),
            Some("the node file has not one s3 interface"),
        ),
        (
            "no-credentials",
            packaged.replace("credentials_file", "# credentials_file"),
            Some("the node file gives its cold_store no credentials_file"),
        ),
    ];
    for (name, file, why) in files {
        let dir = scratch(&format!("file-{name}"));
        let file = scratch_file(&dir, "config.toml", &file);
        let (status, said) = run_with(Path::new(NODE), &page(), &file, &folders(), &dir);
        let head = format!("{}: ", page().display());
        assert_eq!(status, 1, "{name}: {said}");
        assert!(said.starts_with(&head), "{name}: {said}");
        let expected = why.map_or_else(
            || format!("{}: TOML parse error", file.display()),
            str::to_owned,
        );
        assert!(said.contains(&expected), "{name}: {said}");
    }

    let dir = scratch("file-missing");
    let missing = dir.path().join("config.toml");
    let (status, said) = run_with(Path::new(NODE), &page(), &missing, &folders(), &dir);
    let head = format!("{}: cannot read {}: ", page().display(), missing.display());
    assert_eq!(status, 1, "{said}");
    assert!(said.starts_with(&head), "{said}");
}

/// Asserts that a node that is not there fails the page before any command runs, naming it, and
/// that folders that are not there fail it before the node starts.
#[test]
fn a_node_or_folders_that_are_not_there_fail_the_page() {
    let dir = scratch("no-node");
    let node = dir.path().join("no-tierstore");
    let (status, said) = run_with(&node, &page(), &packaged(), &folders(), &dir);
    assert_eq!(status, 1, "{said}");
    assert!(said.contains(&format!("{}: ", node.display())), "{said}");

    let dir = scratch("no-folders");
    let missing = dir.path().join("no-folders");
    let (status, said) = run_with(Path::new(NODE), &page(), &packaged(), &missing, &dir);
    assert_eq!(status, 1, "{said}");
    assert!(said.contains(&format!("{}: ", missing.display())), "{said}");
}

/// Asserts that the binary forwards its arguments and status: it refuses arguments that are not
/// four with its usage and status 2.
#[test]
fn the_binary_refuses_other_than_four_arguments() {
    let output = Command::new(env!("CARGO_BIN_EXE_tierstore-docs-trees"))
        .arg("only-one")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "usage: tierstore-docs-trees NODE PAGE FILE FOLDERS\n"
    );
    assert!(output.stdout.is_empty());
}
