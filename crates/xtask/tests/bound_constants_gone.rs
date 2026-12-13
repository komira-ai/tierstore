//! The guessed bounds of the open entries were retired: the read path's ceiling of the count of
//! open entries, the count of them its evictor's pass kept open when unused, and the store's
//! builder that made a bound of a count. Every limit of the open entries is now the budget of the
//! process's resource manager (the descriptors and the memory each entry is charged), so no
//! tracked file under `crates/` names any of them: no code, test, doc or comment still uses or
//! describes them. Their names are built from parts here, and this file, which has to name them,
//! is the one file the scan leaves out.
//!
//! Catches:
//! - a constant or builder of a count bound kept, or brought back, in any crate;
//! - a doc, a comment or a test that still describes the retired bounds as the store's;
//! - a scan that cannot see a defect: the same match, run on texts that hold each name, finds it
//!   with its line, and finds nothing in texts that hold only parts of a name;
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

/// This file: it names the retired bounds, so the scan leaves it out.
const THIS_FILE: &str = "crates/xtask/tests/bound_constants_gone.rs";

/// The names of the retired bounds: the read path's ceiling of open entries, the count its pass
/// kept open, and the store's builder of a count bound.
fn names() -> [String; 3] {
    let (open, most, keep) = ("OPEN", "MOST", "KEEP");
    [
        format!("{open}_{most}"),
        format!("{keep}_{open}"),
        format!("with_{}_{}", open.to_lowercase(), most.to_lowercase()),
    ]
}

/// The findings for `text` read from `label`: one per line that names a retired bound, as
/// `label:line`.
fn findings(label: &str, text: &str) -> Vec<String> {
    let names = names();
    text.lines()
        .enumerate()
        .filter(|(_, line)| names.iter().any(|name| line.contains(name.as_str())))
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

/// Asserts that no tracked file under `crates/` but this one names a retired bound. A file that
/// is not UTF-8 is read lossily, so its text parts are scanned too; a tracked file deleted in the
/// work tree is skipped, and any other file that cannot be read is a finding.
#[test]
fn no_bound_constant_remains() {
    let gone: HashSet<String> = git_ls_files(&["--deleted"]).into_iter().collect();
    let mut found = Vec::new();
    for rel in git_ls_files(&["--", "crates"]) {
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

/// Asserts that the file the scan leaves out is this one and is tracked, so the exemption cannot
/// outlive a rename or hide another file.
#[test]
fn the_one_exempt_file_is_this_tracked_test() {
    assert!(
        git_ls_files(&[]).iter().any(|p| p == THIS_FILE),
        "{THIS_FILE} is not tracked"
    );
    let text = std::fs::read_to_string(root().join(THIS_FILE)).expect("read this file");
    assert!(
        text.contains("fn no_bound_constant_remains()"),
        "{THIS_FILE}"
    );
}

/// Asserts that each name is found, in code, in a doc's backticks and in a call, each with its
/// line number.
#[test]
fn each_name_is_found_with_its_line() {
    let [ceiling, kept, builder] = names();
    let text = format!(
        "clean line\n\
         pub(crate) const {ceiling}: usize = usize::MAX;\n\
         the pass keeps `{kept}` entries\n\
         store.{builder}(4)\n\
         another clean line\n"
    );
    assert_eq!(
        findings("f", &text),
        ["f:2", "f:3", "f:4"].map(str::to_owned)
    );
}

/// Asserts that a text with only parts of the names, other spellings, or nothing, has no
/// finding.
#[test]
fn text_without_a_name_has_no_finding() {
    let text = "OPEN MOST\n\
        KEEP OPEN\n\
        open_most\n\
        with_open\n\
        tierstore_cache_entries_open_limit\n\
        \n";
    assert_eq!(findings("f", text), Vec::<String>::new());
    assert_eq!(findings("f", ""), Vec::<String>::new());
}
