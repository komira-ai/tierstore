//! The table has a unit for every target Cargo builds, and no unit of a target Cargo no longer has.
//!
//! Cargo finds most targets by their file (`tests/*.rs`, `src/bin/*.rs`, `examples/*.rs`), so a
//! new test file changes no `Cargo.toml` and none of the digests the table records, and a table
//! written before the file was added leaves it out of the farm's build without a word. So the
//! units of the table's `UNITS` that are built from this repository are compared with the targets
//! `cargo metadata` lists (which compiles nothing, needs no network with `--no-deps`, and applies
//! Cargo's own rules of discovery, `autotests` and `[[test]]` included).
//!
//! `buildrules sync` writes the units of `cargo build` and `cargo test` of each member. Those build
//! every library, binary, example and build script, and every test and benchmark whose `test` is on
//! (a benchmark's is off unless its manifest turns it on), so the others are expected in no table.
//! A target whose `required-features` are off in both is not in the table either: it is reported,
//! since the farm does not build it.
//!
//! Catches:
//! - a target with no unit in the table: a new test file, binary, example, build script or member;
//! - a unit whose target is gone: a file removed or renamed;
//! - a target whose file moved under the same name, as one of each;
//! - a table whose units this test cannot read as `buildrules sync` writes them: no `UNITS` block,
//!   an unterminated one, a line of another shape between its units, a unit with no source, or one
//!   of this repository that lacks a field compared here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::process::Command;

use super::{TABLE, root};

const UNITS_LINE: &str = "UNITS = {";

/// The farm lane builds a table that only lacks a target, so it is green and offers no patch.
const FIX: &str = "a target Cargo finds by its file changes no manifest, so the farm lane stays green and offers no patch: run `buildrules sync`, or build `//:sync_patch` on the farm (docs/farm.md, \"A stale table in a pull request\"), and commit the regenerated table";

/// One Cargo target of a member: what both Cargo and the table say of it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Target {
    /// The member's directory, relative to the workspace root (empty for the root itself).
    member: String,
    /// The target's kind as Cargo names it (`test`, `bin`), several joined with `+`.
    kind: String,
    name: String,
    /// The target's root file, relative to the member's directory.
    file: String,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            member,
            kind,
            name,
            file,
        } = self;
        write!(f, "{kind} `{name}` of {member} ({file})")
    }
}

/// The value of a unit's field, which the table writes as JSON also is written.
fn field<T: serde::de::DeserializeOwned>(
    unit: &str,
    fields: &BTreeMap<&str, &str>,
    name: &str,
) -> Result<T, String> {
    let value = fields
        .get(name)
        .ok_or_else(|| format!("{TABLE}: the unit {unit} has no `{name}`"))?;
    serde_json::from_str(value)
        .map_err(|e| format!("{TABLE}: the unit {unit} has `{name}` {value}: {e}"))
}

/// The targets of the table's units that are built from this repository (`"source": "path"`). A
/// target has a unit for each way it is built, so several units are one target here.
fn table_targets(table: &str) -> Result<BTreeSet<Target>, String> {
    let mut lines = table.lines().skip_while(|l| *l != UNITS_LINE);
    if lines.next().is_none() {
        return Err(format!("{TABLE} has no `{UNITS_LINE}` line"));
    }
    let mut out = BTreeSet::new();
    loop {
        let line = lines
            .next()
            .ok_or_else(|| format!("{TABLE}: {UNITS_LINE} has no closing `}}` line"))?;
        if line == "}" {
            return Ok(out);
        }
        let unit = line
            .strip_prefix("    \"")
            .and_then(|l| l.strip_suffix("\": {"))
            .ok_or_else(|| {
                format!("{TABLE}: `{line}` in {UNITS_LINE}...}} does not start a unit")
            })?;
        let mut fields = BTreeMap::new();
        loop {
            let line = lines
                .next()
                .ok_or_else(|| format!("{TABLE}: the unit {unit} has no closing `}},` line"))?;
            if line == "    }," {
                break;
            }
            let (name, value) = line
                .strip_prefix("        \"")
                .and_then(|l| l.strip_suffix(','))
                .and_then(|l| l.split_once("\": "))
                .ok_or_else(|| {
                    format!("{TABLE}: `{line}` in the unit {unit} is not `\"field\": value,`")
                })?;
            fields.insert(name, value);
        }
        if field::<String>(unit, &fields, "source")? == "path" {
            out.insert(Target {
                member: field(unit, &fields, "path")?,
                kind: field::<Vec<String>>(unit, &fields, "target_kind")?.join("+"),
                name: field(unit, &fields, "target_name")?,
                file: field(unit, &fields, "crate_root")?,
            });
        }
    }
}

/// The part of `cargo metadata`'s answer read here.
#[derive(serde::Deserialize)]
struct Metadata {
    workspace_root: String,
    packages: Vec<Package>,
}

#[derive(serde::Deserialize)]
struct Package {
    manifest_path: String,
    targets: Vec<CargoTarget>,
}

#[derive(serde::Deserialize)]
struct CargoTarget {
    kind: Vec<String>,
    name: String,
    src_path: String,
    test: bool,
}

/// `path` relative to `base`, both as Cargo wrote them.
fn relative(path: &Path, base: &Path) -> Result<String, String> {
    path.strip_prefix(base)
        .map(|p| p.display().to_string())
        .map_err(|_| {
            format!(
                "cargo metadata names {}, which is not below {}",
                path.display(),
                base.display()
            )
        })
}

/// The targets of `metadata` (the answer of `cargo metadata --no-deps`) that `cargo build` and
/// `cargo test` build.
fn cargo_targets(metadata: &str) -> Result<BTreeSet<Target>, String> {
    let metadata: Metadata =
        serde_json::from_str(metadata).map_err(|e| format!("read cargo metadata's answer: {e}"))?;
    let mut out = BTreeSet::new();
    for package in &metadata.packages {
        let manifest = Path::new(&package.manifest_path);
        let dir = manifest.parent().unwrap_or(manifest);
        for target in &package.targets {
            let kind = target.kind.join("+");
            if !target.test && (kind == "test" || kind == "bench") {
                continue;
            }
            out.insert(Target {
                member: relative(dir, Path::new(&metadata.workspace_root))?,
                kind,
                name: target.name.clone(),
                file: relative(Path::new(&target.src_path), dir)?,
            });
        }
    }
    Ok(out)
}

/// One line per target that only one of the two has; nothing when the table is current.
fn differences(cargo: &BTreeSet<Target>, table: &BTreeSet<Target>) -> Vec<String> {
    let missing = cargo
        .difference(table)
        .map(|t| format!("MISSING {t}: Cargo has this target, {TABLE} has no unit for it"));
    let gone = table
        .difference(cargo)
        .map(|t| format!("GONE {t}: {TABLE} has a unit for it, Cargo has no such target"));
    missing.chain(gone).collect()
}

#[test]
fn the_buildrules_table_has_a_unit_for_every_target_cargo_has_and_no_other() {
    let out = Command::new("cargo")
        .args(["metadata", "--no-deps", "--offline", "--format-version=1"])
        .current_dir(root())
        .output()
        .expect("run cargo metadata");
    assert!(
        out.status.success(),
        "cargo metadata: {}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let cargo = cargo_targets(&String::from_utf8(out.stdout).expect("cargo metadata is UTF-8"))
        .unwrap_or_else(|e| panic!("{e}"));
    let table = std::fs::read_to_string(root().join(TABLE)).expect("read buildrules.lock.bzl");
    let table = table_targets(&table).unwrap_or_else(|e| panic!("{e}"));
    let bad = differences(&cargo, &table);
    assert!(bad.is_empty(), "{}\n{FIX}", bad.join("\n"));
}

// ---- the table's units ---------------------------------------------------------------------

fn target(member: &str, kind: &str, name: &str, file: &str) -> Target {
    Target {
        member: member.to_owned(),
        kind: kind.to_owned(),
        name: name.to_owned(),
        file: file.to_owned(),
    }
}

/// A unit as `buildrules sync` writes it, of the fields compared here and one that is not.
fn unit(id: &str, member: &str, kind: &str, name: &str, file: &str) -> String {
    format!(
        "    \"{id}\": {{\n        \"source\": \"path\",\n        \"target_kind\": [{kind}],\n        \"target_name\": \"{name}\",\n        \"crate_root\": \"{file}\",\n        \"profile\": {{\"lto\": \"false\", \"split_debuginfo\": None, \"rpath\": False}},\n        \"path\": \"{member}\",\n    }},\n"
    )
}

/// A unit of a crates.io crate, which has no `path`.
const REGISTRY: &str = "    \"hex-0.4.3:1\": {\n        \"source\": \"registry\",\n        \"target_kind\": [\"lib\"],\n        \"target_name\": \"hex\",\n        \"crate_root\": \"src/lib.rs\",\n    },\n";

fn units(entries: &str) -> String {
    format!(
        "SCHEMA = 2\nMEMBERS = {{\n    \"x\": {{\n    }},\n}}\n\nUNITS = {{\n{entries}}}\nAFTER = {{\n"
    )
}

#[test]
fn the_units_of_this_repository_are_read_once_per_target_and_no_crates_io_unit_is() {
    let table = units(
        &[
            unit("x:1", "crates/x", "\"lib\"", "x", "src/lib.rs"),
            unit("x:2", "crates/x", "\"lib\"", "x", "src/lib.rs"),
            REGISTRY.to_owned(),
            unit("x:3", "crates/x", "\"test\"", "a", "tests/a.rs"),
            unit("y:1", "y", "\"cdylib\", \"rlib\"", "y", "src/lib.rs"),
        ]
        .concat(),
    );
    assert_eq!(
        table_targets(&table),
        Ok(BTreeSet::from([
            target("crates/x", "lib", "x", "src/lib.rs"),
            target("crates/x", "test", "a", "tests/a.rs"),
            target("y", "cdylib+rlib", "y", "src/lib.rs"),
        ]))
    );
    assert_eq!(table_targets(&units("")), Ok(BTreeSet::new()));
}

#[test]
fn units_that_cannot_be_read_as_the_generated_ones_are_refused() {
    let good = unit("x:1", "crates/x", "\"test\"", "a", "tests/a.rs");
    let without = |name: &str| {
        let kept: Vec<&str> = good
            .lines()
            .filter(|l| !l.starts_with(&format!("        \"{name}\": ")))
            .collect();
        units(&format!("{}\n", kept.join("\n")))
    };
    let cases = [
        (
            "SCHEMA = 2\n".to_owned(),
            "buildrules.lock.bzl has no `UNITS = {` line",
        ),
        (
            format!("UNITS = {{\n{good}"),
            "buildrules.lock.bzl: UNITS = { has no closing `}` line",
        ),
        (
            "UNITS = {\n    \"x:1\": {\n        \"source\": \"path\",\n".to_owned(),
            "buildrules.lock.bzl: the unit x:1 has no closing `},` line",
        ),
        (
            units("    x:1: {\n    },\n"),
            "buildrules.lock.bzl: `    x:1: {` in UNITS = {...} does not start a unit",
        ),
        (
            units("    \"x:1\": {\n        source,\n    },\n"),
            "buildrules.lock.bzl: `        source,` in the unit x:1 is not `\"field\": value,`",
        ),
        (
            without("source"),
            "buildrules.lock.bzl: the unit x:1 has no `source`",
        ),
        (
            without("path"),
            "buildrules.lock.bzl: the unit x:1 has no `path`",
        ),
        (
            without("target_kind"),
            "buildrules.lock.bzl: the unit x:1 has no `target_kind`",
        ),
        (
            without("target_name"),
            "buildrules.lock.bzl: the unit x:1 has no `target_name`",
        ),
        (
            without("crate_root"),
            "buildrules.lock.bzl: the unit x:1 has no `crate_root`",
        ),
    ];
    for (table, want) in cases {
        assert_eq!(
            table_targets(&table),
            Err(want.to_owned()),
            "table:\n{table}"
        );
    }
    let bare = units(&good.replace("[\"test\"]", "\"test\""));
    let error = table_targets(&bare).expect_err("a kind that is not a list");
    assert!(
        error.starts_with("buildrules.lock.bzl: the unit x:1 has `target_kind` \"test\": "),
        "{error}"
    );
}

// ---- Cargo's targets -----------------------------------------------------------------------

/// `cargo metadata`'s answer for one member, `/w/crates/x`, with these targets: kind, name, file
/// and `test`.
fn metadata(targets: &[(&str, &str, &str, bool)]) -> String {
    let targets: Vec<serde_json::Value> = targets
        .iter()
        .map(|(kind, name, src_path, test)| {
            serde_json::json!({
                "kind": [kind], "name": name, "src_path": src_path, "test": test, "edition": "2024",
            })
        })
        .collect();
    serde_json::json!({
        "workspace_root": "/w",
        "packages": [{"manifest_path": "/w/crates/x/Cargo.toml", "targets": targets}],
        "resolve": null,
    })
    .to_string()
}

#[test]
fn a_target_is_expected_in_the_table_when_cargo_build_or_cargo_test_builds_it() {
    let answer = metadata(&[
        ("lib", "x", "/w/crates/x/src/lib.rs", false),
        ("bin", "tool", "/w/crates/x/src/bin/tool.rs", false),
        ("example", "e", "/w/crates/x/examples/e.rs", false),
        (
            "custom-build",
            "build-script-build",
            "/w/crates/x/build.rs",
            false,
        ),
        ("test", "on", "/w/crates/x/tests/on.rs", true),
        ("test", "off", "/w/crates/x/tests/off.rs", false),
        ("bench", "tested", "/w/crates/x/benches/tested.rs", true),
        ("bench", "speed", "/w/crates/x/benches/speed.rs", false),
    ]);
    assert_eq!(
        cargo_targets(&answer),
        Ok(BTreeSet::from([
            target("crates/x", "lib", "x", "src/lib.rs"),
            target("crates/x", "bin", "tool", "src/bin/tool.rs"),
            target("crates/x", "example", "e", "examples/e.rs"),
            target("crates/x", "custom-build", "build-script-build", "build.rs"),
            target("crates/x", "test", "on", "tests/on.rs"),
            target("crates/x", "bench", "tested", "benches/tested.rs"),
        ]))
    );
}

#[test]
fn an_answer_of_cargo_that_cannot_be_read_is_refused() {
    let error = cargo_targets("{}").expect_err("an answer with no packages");
    assert!(
        error.starts_with("read cargo metadata's answer: missing field `workspace_root`"),
        "{error}"
    );
    assert_eq!(
        cargo_targets(&metadata(&[("test", "a", "/elsewhere/a.rs", true)])),
        Err("cargo metadata names /elsewhere/a.rs, which is not below /w/crates/x".to_owned())
    );
}

// ---- the comparison ------------------------------------------------------------------------

#[test]
fn a_table_with_cargos_targets_is_current() {
    let both = BTreeSet::from([target("crates/x", "test", "a", "tests/a.rs")]);
    assert_eq!(differences(&both, &both), Vec::<String>::new());
}

#[test]
fn a_new_test_file_and_a_unit_whose_file_is_gone_are_each_named() {
    let kept = target("crates/x", "lib", "x", "src/lib.rs");
    let cargo = BTreeSet::from([
        kept.clone(),
        target("crates/x", "test", "new", "tests/new.rs"),
        target("crates/x", "test", "moved", "tests/moved/main.rs"),
    ]);
    let table = BTreeSet::from([
        kept,
        target("crates/x", "test", "old", "tests/old.rs"),
        target("crates/x", "test", "moved", "tests/moved.rs"),
    ]);
    assert_eq!(
        differences(&cargo, &table),
        vec![
            "MISSING test `moved` of crates/x (tests/moved/main.rs): Cargo has this target, buildrules.lock.bzl has no unit for it",
            "MISSING test `new` of crates/x (tests/new.rs): Cargo has this target, buildrules.lock.bzl has no unit for it",
            "GONE test `moved` of crates/x (tests/moved.rs): buildrules.lock.bzl has a unit for it, Cargo has no such target",
            "GONE test `old` of crates/x (tests/old.rs): buildrules.lock.bzl has a unit for it, Cargo has no such target",
        ]
    );
}
