//! The cookbook (`crates/tierstore/examples/cookbook`): each example run by the test the build runs
//! it with (`tierstore_docs::cookbook`), against `tierstore-docs-node`, which is `tierstore` under
//! another name, and the loopback S3 store where a page's node reads a bucket; and the ways an
//! example fails: a program that prints something else or fails, a node that does not start, a
//! page with no program, no node file or no command line, a store with no key or a key file that
//! is not one, a request the store refuses, a missing expected file and bad arguments. Each runs in
//! a scratch directory of its own and binds loopback only.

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
    run_in(node, page, dir, &scratch(name))
}

/// The status of the test of the cookbook on `node`, `page` and `dir` in the scratch directory
/// `scratch`, and what it wrote.
fn run_in(node: &Path, page: &Path, dir: &Path, scratch: &TestDir) -> (u8, String) {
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

/// Asserts that the blobs of `content-addressed-cache.md` are stored under their digest, that a
/// second put is 412, that a body that is not its digest is 400 `BadDigest` and stores nothing,
/// and that a get hashes back to its key.
#[test]
fn cookbook_content_addressed_cache() {
    passes("content-addressed-cache");
}

/// Asserts that the node of `disk-in-front-of-a-bucket.md` copies a put to the bucket of its cold
/// tier, the loopback store, with the same bytes, and serves an object only the bucket holds.
#[test]
fn cookbook_disk_in_front_of_a_bucket() {
    passes("disk-in-front-of-a-bucket");
}

/// Asserts that `/healthz` and `/readyz` answer unsigned and that `/metricz` counts the hits,
/// misses and bytes of the requests of `metrics-scrape.md` as its expected file says.
#[test]
fn cookbook_metrics_scrape() {
    passes("metrics-scrape");
}

/// Asserts that the presigned GET and PUT of `presigned-urls.md` work with no key, and that a
/// repeated, a misplaced and an expired URL are refused with the statuses its expected file shows.
#[test]
fn cookbook_presigned_urls() {
    passes("presigned-urls");
}

/// Asserts that the node of `read-through-cache.md` reads a miss from the loopback store, keeps a
/// copy, serves the next read from it, passes an uncached key through and refuses a put.
#[test]
fn cookbook_read_through_cache() {
    passes("read-through-cache");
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

/// A directory of the scratch directory `dir` called `name`, holding the files of the example
/// `example` with the text of each file of `replaced` in place of its own.
fn scratch_example(dir: &TestDir, name: &str, example: &str, replaced: &[(&str, &str)]) -> PathBuf {
    let to = dir.path().join(name);
    std::fs::create_dir_all(&to).unwrap();
    for entry in std::fs::read_dir(self::dir(example)).unwrap() {
        let from = entry.unwrap().path();
        let file = from.file_name().unwrap().to_string_lossy().into_owned();
        let found = replaced.iter().find(|(name, _)| *name == file);
        let body = found.map_or_else(|| text(&from), |(_, body)| (*body).to_owned());
        std::fs::write(to.join(&file), body).unwrap();
    }
    to
}

/// Asserts that a page whose commands have no line that runs the program with `cargo run -- `
/// fails the example and says so: the program's arguments are that line's.
#[test]
fn a_page_with_no_command_line_fails_the_example() {
    let pages = scratch("no-command-page");
    let shown = text(&page("put-and-get"));
    let none = shown.replace("cargo run -- ", "cargo run ");
    assert_ne!(none, shown);
    let page = scratch_page(&pages, "put-and-get", &none);
    let ran = run(Path::new(NODE), &page, &dir("put-and-get"), "no-command");
    let said = format!(
        "{}: the page has no line with `cargo run -- `, the program's command\n",
        page.display()
    );
    assert_eq!(ran, (1, said));
}

/// Asserts that a node file that reads a bucket of the store at `http://127.0.0.1:9000` but gives
/// it no `credentials_file` fails the example before the node starts: the loopback store checks
/// every request against that file's key.
#[test]
fn a_store_with_no_credentials_file_fails_the_example() {
    let pages = scratch("no-key-page");
    let shown = text(&page("read-through-cache"));
    let none = shown.replace(
        "credentials_file = \"/srv/tierstore-example/upstream.key\"\n",
        "",
    );
    assert_ne!(none, shown);
    let page = scratch_page(&pages, "read-through-cache", &none);
    let ran = run(Path::new(NODE), &page, &dir("read-through-cache"), "no-key");
    let said = format!(
        "{}: the node file gives the store at http://127.0.0.1:9000 no credentials_file\n",
        page.display()
    );
    assert_eq!(ran, (1, said));
}

/// Asserts that a store key file that is not two lines, and one that is not there, fail the
/// example and name the file.
#[test]
fn a_store_key_file_that_is_not_a_key_fails_the_example() {
    let examples = scratch("bad-store-keys");
    let one_line = [("upstream.key", "upstream\n")];
    let bad = scratch_example(&examples, "one-line", "read-through-cache", &one_line);
    let page = page("read-through-cache");
    let ran_in = scratch("one-line");
    let ran = run_in(Path::new(NODE), &page, &bad, &ran_in);
    let key = ran_in.path().join("read-through-cache/upstream.key");
    let said = format!(
        "{}: {}: not two lines, a key id and a secret\n",
        page.display(),
        key.display()
    );
    assert_eq!(ran, (1, said));

    let missing = examples.path().join("missing");
    std::fs::create_dir_all(&missing).unwrap();
    for file in ["access.key", "expected.txt"] {
        let from = dir("read-through-cache").join(file);
        std::fs::write(missing.join(file), text(&from)).unwrap();
    }
    let ran_in = scratch("missing");
    let ran = run_in(Path::new(NODE), &page, &missing, &ran_in);
    let key = ran_in.path().join("read-through-cache/upstream.key");
    let said = format!(
        "{}: cannot read {}: No such file or directory (os error 2)\n",
        page.display(),
        key.display()
    );
    assert_eq!(ran, (1, said));
}

/// Asserts that the loopback store refuses a request not signed with the key of the node file's
/// `credentials_file`: with the node's file pointing the store at `access.key`, the program's
/// own client of the bucket, which signs with `cold.key`, is refused and the program fails.
#[test]
fn the_store_refuses_a_request_signed_with_another_key() {
    let pages = scratch("other-key-page");
    let shown = text(&page("disk-in-front-of-a-bucket"));
    let other = shown.replace(
        "credentials_file = \"/srv/tierstore-example/cold.key\"",
        "credentials_file = \"/srv/tierstore-example/access.key\"",
    );
    assert_ne!(other, shown);
    let page = scratch_page(&pages, "disk-in-front-of-a-bucket", &other);
    let example = dir("disk-in-front-of-a-bucket");
    let (status, said) = run(Path::new(NODE), &page, &example, "other-key");
    let start = format!("{}: the program failed: ", page.display());
    assert_eq!(status, 1);
    assert!(said.starts_with(&start), "{said}");
}
