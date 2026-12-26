//! The generated table of the Buck2 build (`buildrules.lock.bzl`, written by `buildrules sync`)
//! is current: every file it was generated from has the SHA-256 the table records for it. This
//! is the comparison buildrules' `//:check` makes on the farm (its `check digest` action over the
//! table's `MANIFEST_SHA256` and `CARGO_LOCK_SHA256`), made here on the runner without Buck2, so
//! that a pull request that changes a `Cargo.toml`, `Cargo.lock` or `rust-toolchain.toml`
//! without the regenerated table is red in a required check (CI's `lint` runs this test as a step
//! of its own), not first in a release's Linux build. The fix it names is the farm lane's patch
//! (docs/farm.md, "A stale table in a pull request") or `buildrules sync`.
//!
//! The digests do not change when a target Cargo finds by its file is added or removed, so
//! `buildrules_table/targets.rs` compares the table's units with Cargo's targets as well.
//!
//! The checks are pure functions of the table's text and of a reader of files, so each is tested
//! against edited texts and files as well as against the real ones.
//!
//! Catches:
//! - a file the table was generated from that changed since: `Cargo.lock`, or any `Cargo.toml`
//!   or `rust-toolchain.toml` of `MANIFEST_SHA256`, named with both digests, every such file in
//!   one run;
//! - a file the table names that is not there;
//! - a table this test cannot read as the one `buildrules sync` writes, which would otherwise
//!   pass by comparing nothing: no `CARGO_LOCK_SHA256` line, no `MANIFEST_SHA256` block or an
//!   empty or unterminated one, an entry that is not `"path": "<64 lowercase hex>",`, a path
//!   named twice; the toolchain's own digests, in a later block, are not read as files.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::path::PathBuf;

use sha2::{Digest, Sha256};

#[path = "buildrules_table/targets.rs"]
mod targets;

const TABLE: &str = "buildrules.lock.bzl";
const LOCK: &str = "Cargo.lock";
const LOCK_LINE: &str = "CARGO_LOCK_SHA256 = ";
const MANIFESTS_LINE: &str = "MANIFEST_SHA256 = {";
const FIX: &str = "run `buildrules sync`, or apply the sync patch of the farm lane's run (docs/farm.md, \"A stale table in a pull request\"), and commit the regenerated table";

/// A 64-character lowercase hex SHA-256, between double quotes, as the table writes it.
fn quoted_digest(s: &str) -> Option<&str> {
    let hex = s.strip_prefix('"')?.strip_suffix('"')?;
    (hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then_some(hex)
}

/// The files the table was generated from, each with the digest it records: `Cargo.lock` first,
/// then the entries of `MANIFEST_SHA256` in the table's order. Paths are relative to the
/// workspace root, which is this repository's root.
fn table_digests(table: &str) -> Result<Vec<(String, String)>, String> {
    let lines: Vec<&str> = table.lines().collect();
    let lock = lines
        .iter()
        .find_map(|l| l.strip_prefix(LOCK_LINE))
        .ok_or_else(|| format!("{TABLE} has no `{LOCK_LINE}\"<sha256>\"` line"))?;
    let lock = quoted_digest(lock)
        .ok_or_else(|| format!("{TABLE}: `{LOCK_LINE}{lock}` is not a quoted lowercase sha256"))?;
    let mut out = vec![(LOCK.to_owned(), lock.to_owned())];
    let start = lines
        .iter()
        .position(|l| *l == MANIFESTS_LINE)
        .ok_or_else(|| format!("{TABLE} has no `{MANIFESTS_LINE}` line"))?;
    let mut closed = false;
    for line in &lines[start + 1..] {
        if *line == "}" {
            closed = true;
            break;
        }
        let entry = line
            .trim_start()
            .strip_suffix(',')
            .and_then(|e| e.split_once(": "))
            .and_then(|(path, digest)| {
                let path = path.strip_prefix('"')?.strip_suffix('"')?;
                Some((path, quoted_digest(digest)?))
            })
            .filter(|(path, _)| !path.is_empty());
        let Some((path, digest)) = entry else {
            return Err(format!(
                "{TABLE}: `{line}` in {MANIFESTS_LINE}...}} is not `\"path\": \"<sha256>\",`"
            ));
        };
        if out.iter().any(|(p, _)| p == path) {
            return Err(format!("{TABLE}: {MANIFESTS_LINE}...}} names {path} twice"));
        }
        out.push((path.to_owned(), digest.to_owned()));
    }
    if !closed {
        return Err(format!(
            "{TABLE}: {MANIFESTS_LINE} has no closing `}}` line"
        ));
    }
    if out.len() == 1 {
        return Err(format!("{TABLE}: {MANIFESTS_LINE}...}} names no file"));
    }
    Ok(out)
}

/// One line per file of `digests` whose content (by `read`) is not the recorded digest or that
/// cannot be read; nothing when the table is current.
fn stale(
    digests: &[(String, String)],
    read: impl Fn(&str) -> Result<Vec<u8>, String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (path, want) in digests {
        match read(path) {
            Ok(bytes) => {
                let got = hex::encode(Sha256::digest(&bytes));
                if got != *want {
                    out.push(format!(
                        "STALE {path}: {TABLE} has sha256 {want}, the file has {got}"
                    ));
                }
            }
            Err(e) => out.push(format!(
                "STALE {path}: {TABLE} has sha256 {want}, and the file cannot be read: {e}"
            )),
        }
    }
    out
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn the_buildrules_table_is_current_with_every_manifest_and_the_lock() {
    let table = std::fs::read_to_string(root().join(TABLE)).expect("read buildrules.lock.bzl");
    let digests = table_digests(&table).unwrap_or_else(|e| panic!("{e}"));
    let bad = stale(&digests, |p| {
        std::fs::read(root().join(p)).map_err(|e| e.to_string())
    });
    assert!(bad.is_empty(), "{}\n{FIX}", bad.join("\n"));
}

// ---- the parser ----------------------------------------------------------------------------

const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

/// A table shaped as `buildrules sync` writes it, with the toolchain's digests after the files'.
fn table_with(lock: &str, manifests: &str) -> String {
    format!(
        "# Generated by `buildrules sync`.\nSCHEMA = 2\n{lock}\nMANIFEST_SHA256 = {{\n{manifests}}}\n\nTOOLCHAIN = {{\n    \"sha256\": {{\n        \"cargo\": \"{C}\",\n    }},\n}}\n"
    )
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(p, d)| ((*p).to_owned(), (*d).to_owned()))
        .collect()
}

#[test]
fn the_lock_and_every_manifest_entry_are_read_and_the_toolchain_digests_are_not() {
    let t = table_with(
        &format!("CARGO_LOCK_SHA256 = \"{A}\""),
        &format!("    \"Cargo.toml\": \"{B}\",\n    \"crates/x/Cargo.toml\": \"{C}\",\n"),
    );
    assert_eq!(
        table_digests(&t).unwrap(),
        pairs(&[
            ("Cargo.lock", A),
            ("Cargo.toml", B),
            ("crates/x/Cargo.toml", C)
        ])
    );
}

#[test]
fn a_table_that_cannot_be_read_as_the_generated_one_is_refused() {
    let ok_lock = format!("CARGO_LOCK_SHA256 = \"{A}\"");
    let ok_entry = format!("    \"Cargo.toml\": \"{B}\",\n");
    let cases: Vec<(String, String)> = vec![
        (
            table_with("", &ok_entry),
            "buildrules.lock.bzl has no `CARGO_LOCK_SHA256 = \"<sha256>\"` line".to_owned(),
        ),
        (
            table_with("CARGO_LOCK_SHA256 = \"ABC\"", &ok_entry),
            "buildrules.lock.bzl: `CARGO_LOCK_SHA256 = \"ABC\"` is not a quoted lowercase sha256"
                .to_owned(),
        ),
        (
            table_with(&format!("CARGO_LOCK_SHA256 = {A}"), &ok_entry),
            format!(
                "buildrules.lock.bzl: `CARGO_LOCK_SHA256 = {A}` is not a quoted lowercase sha256"
            ),
        ),
        (
            format!("{ok_lock}\n"),
            "buildrules.lock.bzl has no `MANIFEST_SHA256 = {` line".to_owned(),
        ),
        (
            format!("{ok_lock}\nMANIFEST_SHA256 = {{\n{ok_entry}"),
            "buildrules.lock.bzl: MANIFEST_SHA256 = { has no closing `}` line".to_owned(),
        ),
        (
            table_with(&ok_lock, ""),
            "buildrules.lock.bzl: MANIFEST_SHA256 = {...} names no file".to_owned(),
        ),
        (
            table_with(&ok_lock, &format!("    \"Cargo.toml\": \"{B}\"\n")),
            format!(
                "buildrules.lock.bzl: `    \"Cargo.toml\": \"{B}\"` in MANIFEST_SHA256 = {{...}} is not `\"path\": \"<sha256>\",`"
            ),
        ),
        (
            table_with(&ok_lock, &format!("    Cargo.toml: \"{B}\",\n")),
            format!(
                "buildrules.lock.bzl: `    Cargo.toml: \"{B}\",` in MANIFEST_SHA256 = {{...}} is not `\"path\": \"<sha256>\",`"
            ),
        ),
        (
            table_with(&ok_lock, "    \"Cargo.toml\": \"abc\",\n"),
            "buildrules.lock.bzl: `    \"Cargo.toml\": \"abc\",` in MANIFEST_SHA256 = {...} is not `\"path\": \"<sha256>\",`".to_owned(),
        ),
        (
            table_with(&ok_lock, &format!("    \"\": \"{B}\",\n")),
            format!(
                "buildrules.lock.bzl: `    \"\": \"{B}\",` in MANIFEST_SHA256 = {{...}} is not `\"path\": \"<sha256>\",`"
            ),
        ),
        (
            table_with(&ok_lock, "    \"Cargo.toml\",\n"),
            "buildrules.lock.bzl: `    \"Cargo.toml\",` in MANIFEST_SHA256 = {...} is not `\"path\": \"<sha256>\",`".to_owned(),
        ),
        (
            table_with(&ok_lock, &format!("{ok_entry}{ok_entry}")),
            "buildrules.lock.bzl: MANIFEST_SHA256 = {...} names Cargo.toml twice".to_owned(),
        ),
        (
            table_with(&ok_lock, &format!("    \"Cargo.lock\": \"{B}\",\n")),
            "buildrules.lock.bzl: MANIFEST_SHA256 = {...} names Cargo.lock twice".to_owned(),
        ),
    ];
    for (table, want) in cases {
        assert_eq!(table_digests(&table), Err(want), "table:\n{table}");
    }
}

#[test]
fn a_digest_is_64_lowercase_hex_digits_between_quotes() {
    assert_eq!(quoted_digest(&format!("\"{A}\"")), Some(A));
    assert_eq!(
        quoted_digest("\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\""),
        Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
    );
    for bad in [
        format!("\"{}\"", &A[1..]),
        format!("\"{A}a\""),
        format!("\"{}\"", A.to_uppercase()),
        format!("\"{}g\"", &A[1..]),
        format!("\"{A}"),
        format!("{A}\""),
    ] {
        assert_eq!(quoted_digest(&bad), None, "{bad}");
    }
}

// ---- the comparison ------------------------------------------------------------------------

fn sha(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// A reader over named contents; any other path is not found.
fn files(list: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Result<Vec<u8>, String> {
    let list = list.to_vec();
    move |p| {
        list.iter()
            .find(|(n, _)| *n == p)
            .map(|(_, text)| text.as_bytes().to_vec())
            .ok_or_else(|| "not found".to_owned())
    }
}

#[test]
fn files_with_the_recorded_digests_are_current() {
    let digests = pairs(&[
        ("Cargo.lock", sha("lock").as_str()),
        ("Cargo.toml", sha("root").as_str()),
        ("crates/x/Cargo.toml", sha("x").as_str()),
    ]);
    let read = files(&[
        ("Cargo.lock", "lock"),
        ("Cargo.toml", "root"),
        ("crates/x/Cargo.toml", "x"),
    ]);
    assert_eq!(stale(&digests, read), Vec::<String>::new());
}

#[test]
fn a_lock_edited_without_the_sync_is_named_with_both_digests() {
    let digests = pairs(&[
        ("Cargo.lock", sha("lock").as_str()),
        ("Cargo.toml", sha("root").as_str()),
    ]);
    let read = files(&[("Cargo.lock", "lock\n"), ("Cargo.toml", "root")]);
    assert_eq!(
        stale(&digests, read),
        vec![format!(
            "STALE Cargo.lock: buildrules.lock.bzl has sha256 {}, the file has {}",
            sha("lock"),
            sha("lock\n")
        )]
    );
}

#[test]
fn every_stale_or_missing_file_is_named_in_one_run() {
    let digests = pairs(&[
        ("Cargo.lock", sha("lock").as_str()),
        ("Cargo.toml", sha("root").as_str()),
        ("crates/gone/Cargo.toml", sha("gone").as_str()),
        ("crates/x/Cargo.toml", sha("x").as_str()),
        ("rust-toolchain.toml", sha("pin").as_str()),
    ]);
    let read = files(&[
        ("Cargo.lock", "lock"),
        ("Cargo.toml", "root, edited"),
        ("crates/x/Cargo.toml", "x"),
        ("rust-toolchain.toml", ""),
    ]);
    assert_eq!(
        stale(&digests, read),
        vec![
            format!(
                "STALE Cargo.toml: buildrules.lock.bzl has sha256 {}, the file has {}",
                sha("root"),
                sha("root, edited")
            ),
            format!(
                "STALE crates/gone/Cargo.toml: buildrules.lock.bzl has sha256 {}, and the file cannot be read: not found",
                sha("gone")
            ),
            format!(
                "STALE rust-toolchain.toml: buildrules.lock.bzl has sha256 {}, the file has {}",
                sha("pin"),
                sha("")
            ),
        ]
    );
}

#[test]
fn the_real_table_names_the_lock_the_root_manifest_and_the_toolchain_pin() {
    let table = std::fs::read_to_string(root().join(TABLE)).unwrap();
    let digests = table_digests(&table).unwrap();
    for want in ["Cargo.lock", "Cargo.toml", "rust-toolchain.toml"] {
        assert!(
            digests.iter().any(|(p, _)| p == want),
            "{TABLE} does not name {want}"
        );
    }
}
