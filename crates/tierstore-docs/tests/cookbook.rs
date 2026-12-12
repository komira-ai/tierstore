//! The cookbook (`crates/tierstore/examples/cookbook`): each example run by the test the build runs
//! it with (`tierstore_docs::cookbook`), against `tierstore-docs-node`, which is `tierstore` under
//! another name, and the ways an example fails: a program that prints something else or fails, a
//! node that does not start, a page with no program or no node file, a missing expected file and
//! bad arguments. Each runs in a scratch directory of its own and binds loopback only.

#![allow(
    clippy::unwrap_used,
    reason = "an integration test: a failed unwrap is the failure it reports"
)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use tierstore_docs::cookbook;
use tierstore_testkit::dir::TestDir;

/// The node the examples run against.
const NODE: &str = env!("CARGO_BIN_EXE_tierstore-docs-node");

/// A directory of the `tierstore` crate.
fn tierstore(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tierstore")
        .join(path)
}

/// The page of the example `name`.
fn page(name: &str) -> PathBuf {
    tierstore("docs/cookbook").join(format!("{name}.md"))
}

/// The directory of the example `name`: its program, key files and expected output.
fn dir(name: &str) -> PathBuf {
    tierstore("examples/cookbook").join(name)
}

/// A scratch directory of this test.
fn scratch(name: &str) -> TestDir {
    TestDir::under(env!("CARGO_TARGET_TMPDIR"), name)
}

/// The text of the file at `path`.
fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|why| panic!("{}: {why}", path.display()))
}

/// The status of the test of the cookbook on `node`, `page` and `dir` in a scratch directory of
/// its own called `name`, and what it wrote.
fn run(node: &Path, page: &Path, dir: &Path, name: &str) -> (u8, String) {
    let scratch = scratch(name);
    let args: Vec<OsString> = [node, page, dir].map(|p| p.as_os_str().to_owned()).into();
    let mut out = Vec::new();
    let status = cookbook(&args, scratch.path(), &mut out);
    (status, String::from_utf8(out).unwrap())
}

/// Asserts that the example `name` passes: the program printed its expected file.
fn passes(name: &str) {
    let ran = run(Path::new(NODE), &page(name), &dir(name), name);
    assert_eq!(ran, (0, String::new()), "{name}");
}

/// A page of a scratch directory called `name`, holding `text`, and its path.
fn scratch_page(dir: &TestDir, name: &str, text: &str) -> PathBuf {
    let path = dir.path().join(format!("{name}.md"));
    std::fs::write(&path, text).unwrap();
    path
}

/// Asserts that the program of `put-and-get.md` puts, gets, heads, lists and deletes objects as
/// its expected file says. Catches a change of the node's answers that the page does not show.
#[test]
fn cookbook_put_and_get() {
    passes("put-and-get");
}

/// Asserts that a create-only put writes a key once and is 412 after, as `create-only-puts.md`
/// shows, and that the forms the node does not serve are 501.
#[test]
fn cookbook_create_only_puts() {
    passes("create-only-puts");
}

/// Asserts that the ranges of `range-reads.md` are answered with the parts and statuses its
/// expected file shows: 206, the clamped end, the suffix, the 416 and the whole object.
#[test]
fn cookbook_range_reads() {
    passes("range-reads");
}

/// Asserts that the upload of `multipart-upload.md` in two parts is completed into one object,
/// read back whole, and that an aborted upload leaves nothing.
#[test]
fn cookbook_multipart_upload() {
    passes("multipart-upload");
}

/// Asserts that the scoped key of `ci-cache.md` misses, stores, hits and is refused the second
/// put, the write outside its prefix and the delete, as its expected file says.
#[test]
fn cookbook_ci_cache() {
    passes("ci-cache");
}

/// The functions that write a file.
const WRITES: &[&str] = &[
    "fs::copy(",
    "fs::rename(",
    "fs::write(",
    "File::create(",
    "OpenOptions",
];

/// The names an expected file goes by in the sources.
const EXPECTED_NAMES: &[&str] = &["EXPECTED", "expected.txt", ".out\""];

/// The lines of `text`, as `file:line`, that call a function of [`WRITES`] and name an expected
/// file ([`EXPECTED_NAMES`]).
fn writes_expected(file: &str, text: &str) -> Vec<String> {
    let names = |line: &str| EXPECTED_NAMES.iter().any(|n| line.contains(n));
    let writes = |line: &str| WRITES.iter().any(|w| line.contains(w));
    let lines = text.lines().enumerate();
    let found = lines.filter(|(_, line)| writes(line) && names(line));
    found.map(|(at, _)| format!("{file}:{}", at + 1)).collect()
}

/// The `.rs` files under `dir`, at any depth.
fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|e| e == "rs") {
            files.push(path);
        }
    }
}

/// Asserts that no Rust file of this crate (the test of the cookbook and its tests) and no program
/// of the cookbook writes an expected file: each expected file is written by hand, and a test that
/// wrote one would pass on whatever the program printed. Catches a test that writes a program's
/// output over its expected file; the scan finds such a line in a sample.
#[test]
fn cookbook_expected_files_not_written_by_tests() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    rust_files(&crate_dir.join("src"), &mut files);
    rust_files(&crate_dir.join("tests"), &mut files);
    rust_files(&tierstore("examples/cookbook"), &mut files);
    let programs = files.iter().filter(|f| f.ends_with("main.rs")).count();
    let examples = std::fs::read_dir(tierstore("examples/cookbook"))
        .unwrap()
        .count();
    assert_eq!(
        programs, examples,
        "a program in each directory of the cookbook"
    );
    let found: Vec<String> = files
        .iter()
        .flat_map(|f| writes_expected(&f.display().to_string(), &text(f)))
        .collect();
    assert_eq!(found, Vec::<String>::new());

    // Each piece on a line of its own, so that this file's own lines hold no write of one.
    let write = "fs::write(";
    let copy = "fs::copy(";
    let name = "EXPECTED";
    let out = ".out\"";
    let sample = format!("let found = run();\nstd::{write}dir.join({name}), found).unwrap();\n");
    assert_eq!(writes_expected("a.rs", &sample), vec!["a.rs:2"]);
    let copied = format!("std::{copy}\"run.log\", \"put_and_get{out})");
    assert_eq!(writes_expected("b.rs", &copied), vec!["b.rs:1"]);
    let read = format!("let expected = std::fs::read_to_string(dir.join({name}));");
    assert_eq!(writes_expected("c.rs", &read), Vec::<String>::new());
}

/// Asserts that a program that prints other lines than its expected file fails the example, and
/// that the message gives both texts in full: the program of `put-and-get.md` held to the
/// expected file of `range-reads`.
#[test]
fn output_other_than_the_expected_file_fails() {
    let (page, other) = (page("put-and-get"), dir("range-reads"));
    let ran = run(Path::new(NODE), &page, &other, "differs");
    let expected = other.join("expected.txt");
    let message = format!(
        "{}: the program printed\n{}and {} holds\n{}",
        page.display(),
        text(&dir("put-and-get").join("expected.txt")),
        expected.display(),
        text(&expected),
    );
    assert_eq!(ran, (1, message));
}

/// Asserts that a program that returns an error fails the example and says so: the program of
/// `put-and-get` against a node that serves another bucket.
#[test]
fn a_program_that_fails_fails_the_example() {
    let pages = scratch("failing-page");
    let shown = text(&page("put-and-get"));
    let other = shown.replace(
        "bucket          = \"cookbook\"",
        "bucket          = \"other\"",
    );
    assert_ne!(other, shown);
    let page = scratch_page(&pages, "put-and-get", &other);
    let (status, said) = run(Path::new(NODE), &page, &dir("put-and-get"), "failing");
    let start = format!("{}: the program failed: ", page.display());
    assert_eq!(status, 1);
    assert!(said.starts_with(&start), "{said}");
}

/// Asserts that a node that refuses its file, and a node that is not there, fail the example
/// before the program runs: the first ends without a start line, the second never starts. The
/// first is also the run of `tierstore-docs-node` that ends by itself, so it writes its coverage
/// profile; the passing examples stop their node with a kill.
#[test]
fn a_node_that_does_not_start_fails_the_example() {
    let pages = scratch("refused-page");
    let shown = text(&page("put-and-get"));
    let missing = shown.replace("/access.key\"", "/none.key\"");
    assert_ne!(missing, shown);
    let page = scratch_page(&pages, "put-and-get", &missing);
    let ran = run(Path::new(NODE), &page, &dir("put-and-get"), "refused");
    let said = format!(
        "{}: the node printed no start line with listen=, but \"\"\n",
        page.display()
    );
    assert_eq!(ran, (1, said));

    let none = pages.path().join("none");
    let page = self::page("put-and-get");
    let ran = run(&none, &page, &dir("put-and-get"), "absent");
    let said = format!(
        "{}: {}: No such file or directory (os error 2)\n",
        page.display(),
        none.display()
    );
    assert_eq!(ran, (1, said));
}

/// Asserts that a page with no program of the cookbook, a page with no node file and a directory
/// with no expected file fail the example and name what is missing.
#[test]
fn a_missing_program_node_file_or_expected_file_fails_the_example() {
    let pages = scratch("missing-pages");
    let nonesuch = scratch_page(&pages, "nonesuch", &text(&page("put-and-get")));
    let ran = run(Path::new(NODE), &nonesuch, &dir("put-and-get"), "nonesuch");
    let said = format!("{}: no program is called nonesuch\n", nonesuch.display());
    assert_eq!(ran, (1, said));

    let bare = scratch_page(&pages, "put-and-get", "# Put and get\n\nNo file.\n");
    let ran = run(Path::new(NODE), &bare, &dir("put-and-get"), "bare");
    let said = format!(
        "{}: the page has no ```toml block, the node file\n",
        bare.display()
    );
    assert_eq!(ran, (1, said));

    let empty = scratch("empty-example");
    let page = self::page("put-and-get");
    let ran = run(Path::new(NODE), &page, empty.path(), "empty");
    let said = format!(
        "{}: cannot read {}: No such file or directory (os error 2)\n",
        page.display(),
        empty.path().join("expected.txt").display()
    );
    assert_eq!(ran, (1, said));
}

/// Asserts that the binary forwards its arguments and status: it refuses arguments that are not
/// three with its usage and status 2.
#[test]
fn the_binary_refuses_other_than_three_arguments() {
    let out = Command::new(env!("CARGO_BIN_EXE_tierstore-docs-cookbook"))
        .arg(NODE)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "usage: tierstore-docs-cookbook NODE PAGE DIR\n"
    );
    assert!(out.stdout.is_empty());
}
