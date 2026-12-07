//! The reference generator crate was deleted from the workspace: no tracked file names it, in
//! its text or in its path, so no manifest, BUCK file, workflow, doc or generated table still
//! builds, runs or describes it. Its name is built from parts here, and this file, which has to
//! name it in its test's name, is the one file the scan leaves out.
//!
//! The name is matched in any ASCII case, with a hyphen (the package, its directory) or an
//! underscore (the Rust crate) between its two words.
//!
//! Catches:
//! - a tracked file whose text names the crate: a `Cargo.toml` member or dependency, a
//!   `Cargo.lock` package, a BUCK target, a workflow step, a doc, a generated table;
//! - a tracked path that names it, such as a file left under the crate's directory;
//! - a scan that cannot see a defect: the same match, run on texts that hold the name in each
//!   spelling, finds it with its line, and finds nothing in texts that hold only one of its
//!   two words, or the two with another separator;
//! - an exemption that went stale: the one file the scan leaves out is still tracked.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::Command;

/// This file: it names the crate in its test's name, so the scan leaves it out.
const THIS_FILE: &str = "crates/xtask/tests/docgen_gone.rs";

/// The crate's name in its two spellings: the package's, with a hyphen, and the Rust crate's,
/// with an underscore.
fn names() -> [String; 2] {
    let (a, b) = ("tierstore", "docgen");
    [format!("{a}-{b}"), format!("{a}_{b}")]
}

/// Whether `haystack` holds `needle`, in any ASCII case. `needle` is not empty.
fn holds(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// The findings for `text` read from `label`: one per line that names the crate, as
/// `label:line`.
fn findings(label: &str, text: &str) -> Vec<String> {
    let names = names();
    text.lines()
        .enumerate()
        .filter(|(_, line)| names.iter().any(|n| holds(line.as_bytes(), n.as_bytes())))
        .map(|(i, _)| format!("{label}:{}", i + 1))
        .collect()
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The output of `git ls-files -z` with `args`, run at the root, as paths.
fn git_ls_files(args: &[&str]) -> Vec<String> {
    let out = Command::new("git")
        .args(["ls-files", "-z"])
        .args(args)
        .current_dir(root())
        .output()
        .unwrap_or_else(|e| panic!("run git ls-files {args:?}: {e}"));
    assert!(
        out.status.success(),
        "git ls-files {args:?} failed: {}",
        out.status
    );
    String::from_utf8(out.stdout)
        .unwrap_or_else(|e| panic!("git ls-files wrote a path that is not UTF-8: {e}"))
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Asserts that no tracked path and no tracked file but this one names the crate. A file that
/// is not UTF-8 is read lossily, so its text parts are scanned too; a tracked file deleted in
/// the work tree has only its path scanned, and any other file that cannot be read is a finding.
#[test]
fn tierstore_docgen_is_gone() {
    let gone: HashSet<String> = git_ls_files(&["--deleted"]).into_iter().collect();
    let mut found = Vec::new();
    for rel in git_ls_files(&[]) {
        found.extend(findings(&format!("path {rel}"), &rel));
        if rel == THIS_FILE {
            continue;
        }
        match std::fs::read(root().join(&rel)) {
            Ok(bytes) => found.extend(findings(&rel, &String::from_utf8_lossy(&bytes))),
            Err(e) if e.kind() == ErrorKind::NotFound && gone.contains(&rel) => {}
            Err(e) => found.push(format!("cannot read {rel}: {e}")),
        }
    }
    assert_eq!(found, Vec::<String>::new());
}

/// Asserts that the file the scan leaves out is this one and is tracked, so the exemption
/// cannot outlive a rename or hide another file.
#[test]
fn the_one_exempt_file_is_this_tracked_test() {
    assert!(
        git_ls_files(&[]).iter().any(|p| p == THIS_FILE),
        "{THIS_FILE} is not tracked"
    );
    assert!(
        root().join(THIS_FILE).is_file(),
        "{THIS_FILE} is not a file"
    );
    let text = std::fs::read_to_string(root().join(THIS_FILE)).expect("read this file");
    assert!(
        text.contains("fn tierstore_docgen_is_gone()"),
        "{THIS_FILE}"
    );
}

/// Asserts that the name is found in each spelling and in any case, alone, in a path, in a
/// TOML string, in a BUCK label and at the start and end of a line, each with its line number.
#[test]
fn the_name_is_found_in_every_spelling() {
    let [hyphen, underscore] = names();
    let text = format!(
        "clean line\n\
         members = [\"crates/{hyphen}\"]\n\
         use {underscore}::spec;\n\
         //crates/{}:test\n\
         {underscore}\n\
         ends with x{}\n\
         another clean line\n",
        hyphen.to_uppercase(),
        underscore.to_ascii_uppercase(),
    );
    assert_eq!(
        findings("f", &text),
        ["f:2", "f:3", "f:4", "f:5", "f:6"].map(str::to_owned)
    );
}

/// Asserts that a text with only one of the two words, the two with no separator or another
/// one, or nothing, has no finding.
#[test]
fn text_without_the_name_has_no_finding() {
    let text = "the tierstore crate\n\
        a docgen tool\n\
        tierstoredocgen\n\
        tierstore docgen\n\
        tierstore/docgen\n\
        tierstore-doc gen\n\
        \n";
    assert_eq!(findings("f", text), Vec::<String>::new());
    assert_eq!(findings("f", ""), Vec::<String>::new());
}
