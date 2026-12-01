//! The program: its flags, writing the pages and finding the stale ones, and the pages of this
//! repository.

use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use tierstore_testkit::dir::TestDir;

use super::{Error, OUT_DIR, Page, main, pages, report, run, stale, write};
use crate::Repo;
use crate::testing::root;

/// `run` of `args` after the program name: its exit status, and what it wrote on each stream.
fn ran(args: &[&str]) -> (String, String, String) {
    let args: Vec<OsString> = std::iter::once("tierstore-docgen")
        .chain(args.iter().copied())
        .map(OsString::from)
        .collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(&args, &mut out, &mut err);
    (
        format!("{code:?}"),
        String::from_utf8(out).expect("utf-8"),
        String::from_utf8(err).expect("utf-8"),
    )
}

/// The debug text of an exit status, which has no equality of its own.
fn status(code: u8) -> String {
    format!("{:?}", ExitCode::from(code))
}

/// A page named `name` holding `text`.
fn page(name: &str, text: &str) -> Page {
    Page {
        name: name.to_owned(),
        text: text.to_owned(),
    }
}

/// Asserts that `--help` is printed on the output with status 0, and that flags that are not
/// valid (none of `--write` and `--check`, both, an unknown one) are status 2 with the usage on
/// the error stream.
#[test]
fn the_flags_are_checked() {
    let (code, out, err) = ran(&["--help"]);
    assert_eq!((code, err.as_str()), (status(0), ""));
    assert!(out.contains("--root <PATH>"), "{out}");
    for args in [
        &["--root", "."][..],
        &["--root", ".", "--write", "--check"],
        &["--root", ".", "--check", "--bogus"],
    ] {
        let (code, out, err) = ran(args);
        assert_eq!((code, out.as_str()), (status(2), ""), "{args:?}");
        assert!(err.contains("Usage: tierstore-docgen"), "{args:?}: {err}");
    }
}

/// Asserts that the program's `main` answers `--help` with status 0.
#[test]
fn main_answers_help() {
    let code = main(vec!["tierstore-docgen".into(), "--help".into()]);
    assert_eq!(format!("{code:?}"), status(0));
}

/// Asserts that pages that cannot be made are status 1 with the reason.
#[test]
fn a_repository_the_pages_cannot_be_made_of_is_status_1() {
    let dir = TestDir::under(std::env::temp_dir(), "docgen-empty");
    let root = dir.path().display().to_string();
    let (code, out, err) = ran(&["--root", &root, "--check"]);
    assert_eq!((code, out.as_str()), (status(1), ""));
    assert!(err.starts_with("tierstore-docgen: reading "), "{err}");
}

/// Asserts that the report of a run is status 0 for no stale page, and status 1 naming the
/// directory, each stale page and the command that writes them, or the reason of a failure.
#[test]
fn the_report_names_the_stale_pages() {
    let said = |done: Result<Vec<String>, Error>| {
        let mut err = Vec::new();
        let code = report(Path::new("d"), done, &mut err);
        (format!("{code:?}"), String::from_utf8(err).expect("utf-8"))
    };
    assert_eq!(said(Ok(Vec::new())), (status(0), String::new()));
    assert_eq!(
        said(Ok(vec!["a.md".to_owned(), "b.md".to_owned()])),
        (
            status(1),
            "tierstore-docgen: these pages of d differ from what the code gives: a.md, b.md; run \
             `cargo run -p tierstore-docgen -- --root . --write`\n"
                .to_owned()
        )
    );
    let failed = Error::Undocumented {
        what: "x".to_owned(),
    };
    assert_eq!(
        said(Err(failed)),
        (
            status(1),
            "tierstore-docgen: x has no documentation: document it in the code, and the page \
             takes it\n"
                .to_owned()
        )
    );
}

/// Asserts that writing makes the directory, writes each page, removes a page no longer made and
/// leaves a file that is no page; that the written pages are not stale; and that a changed page,
/// a missing one and an extra one are.
#[test]
fn written_pages_are_not_stale_and_changed_ones_are() {
    let dir = TestDir::under(std::env::temp_dir(), "docgen-write");
    let out = dir.path().join("reference");
    std::fs::create_dir_all(&out).expect("mkdir");
    std::fs::write(out.join("gone.md"), "old").expect("write");
    std::fs::write(out.join("notes.txt"), "kept").expect("write");
    let pages = [page("a.md", "A\n"), page("b.md", "B\n")];
    write(&out, &pages).expect("written");
    assert!(!out.join("gone.md").exists());
    assert!(out.join("notes.txt").exists());
    assert_eq!(
        std::fs::read_to_string(out.join("a.md")).expect("read"),
        "A\n"
    );
    assert_eq!(stale(&out, &pages).expect("read"), Vec::<String>::new());
    std::fs::write(out.join("a.md"), "edited by hand").expect("write");
    std::fs::remove_file(out.join("b.md")).expect("remove");
    std::fs::write(out.join("extra.md"), "x").expect("write");
    assert_eq!(
        stale(&out, &pages).expect("read"),
        ["a.md", "b.md", "extra.md"]
    );
    // A directory that does not exist holds no page: every page is stale.
    assert_eq!(
        stale(&dir.path().join("none"), &pages).expect("read"),
        ["a.md", "b.md"]
    );
}

/// Asserts that a page that cannot be read, a directory that cannot be listed, a directory that
/// cannot be made and an old page that cannot be removed are errors that name the path.
#[test]
fn what_cannot_be_read_or_written_is_an_error() {
    let dir = TestDir::under(std::env::temp_dir(), "docgen-unwritable");
    let pages = [page("a.md", "A\n")];
    // A page that is a directory cannot be read.
    let out = dir.path().join("out");
    std::fs::create_dir_all(out.join("a.md")).expect("mkdir");
    let why = stale(&out, &pages).expect_err("refused").to_string();
    assert!(
        why.starts_with(&format!("reading {}", out.join("a.md").display())),
        "{why}"
    );
    // A file where the directory should be cannot be listed, or made.
    let file = dir.path().join("file");
    std::fs::write(&file, "x").expect("write");
    let why = stale(&file, &[]).expect_err("refused").to_string();
    assert!(
        why.starts_with(&format!("reading {}", file.display())),
        "{why}"
    );
    let why = write(&file.join("sub"), &pages)
        .expect_err("refused")
        .to_string();
    assert!(
        why.starts_with(&format!("writing {}", file.join("sub").display())),
        "{why}"
    );
    // An old page that is a directory cannot be removed.
    let old = dir.path().join("old");
    std::fs::create_dir_all(old.join("gone.md")).expect("mkdir");
    let why = write(&old, &pages).expect_err("refused").to_string();
    assert!(
        why.starts_with(&format!("writing {}", old.join("gone.md").display())),
        "{why}"
    );
    // A page that cannot be written (its name is a directory).
    let blocked = dir.path().join("blocked");
    std::fs::create_dir_all(blocked.join("a.md").join("x")).expect("mkdir");
    std::fs::write(blocked.join("keep.txt"), "x").expect("write");
    let why = write(&blocked, &[page("a.md", "A\n"), page("keep.md", "K\n")])
        .expect_err("refused")
        .to_string();
    assert!(
        why.starts_with(&format!("writing {}", blocked.join("a.md").display())),
        "{why}"
    );
}

/// Asserts that the pages of this repository are made, each valid for the site, and that the
/// program writes them into another directory and then finds none stale there, and finds a page
/// edited by hand.
#[test]
fn the_pages_of_this_repository_are_written_and_checked() {
    let made = pages(&Repo::new(&root())).expect("the pages of this repository");
    let names: Vec<&str> = made.iter().map(|page| page.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "cli.md",
            "crates.md",
            "handover.md",
            "mount-provider.md",
            "request-paths.md",
            "rust-api.md",
            "s3-front.md"
        ]
    );
    let dir = TestDir::under(std::env::temp_dir(), "docgen-real");
    let out = dir.path().display().to_string();
    let root = root().display().to_string();
    let (code, _, err) = ran(&["--root", &root, "--out", &out, "--write"]);
    assert_eq!((code, err.as_str()), (status(0), ""));
    let (code, _, err) = ran(&["--root", &root, "--out", &out, "--check"]);
    assert_eq!((code, err.as_str()), (status(0), ""));
    std::fs::write(dir.path().join("cli.md"), "edited").expect("write");
    let (code, _, err) = ran(&["--root", &root, "--out", &out, "--check"]);
    assert_eq!(code, status(1));
    assert!(err.contains(": cli.md; run `"), "{err}");
    // With no `--out`, the pages are those of the repository.
    assert!(OUT_DIR.starts_with("crates/tierstore/"));
}
