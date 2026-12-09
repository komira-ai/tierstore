//! The limits page (`crates/tierstore/docs/limits.md`): the one place that states how tierstore
//! bounds what it holds, and the table of every bound. These checks hold the parts of that page
//! a text can show against the code it describes (AGENTS.md P10). Each check is a pure function
//! of texts, so each is tested against edited texts as well as against the real files.
//!
//! Catches:
//! - a page that does not put the end state first: its sections are not, in this order, the
//!   policy, the table of bounds, how it works, the order of work, and then what tierstore does
//!   not do;
//! - a table whose columns are not the ones the policy needs (what one unit is, the real limit,
//!   our bound and where it is set, what happens at the bound, unused or in use, the gauges now
//!   and the resource of the manager the bound becomes);
//! - a row whose real limit says neither measured, inferred, estimated, fixed nor set, a row whose
//!   real limit says fixed (a protocol, a format or the kernel) whose kind is not `fixed`, or whose
//!   unused-or-in-use cell is not one of `unused`, `in use`, `both` or `fixed`;
//! - a row whose bound names no identifier in a tracked file, or names one the file no longer
//!   holds (a constant renamed or moved without the page);
//! - a gauge the table says exists that no production source file names. A name counts as named
//!   when the source holds it whole or without its `tierstore_` prefix, which the registry of
//!   `tierstore-metrics` adds when it renders a family;
//! - a resource of the manager the table names that the design (`DESIGN`) does not name;
//! - a page that drops the fact about macOS's 10,240 (a range check of `posix_spawn`, not a limit
//!   on open files) or about the mount commands that run from the helper, or that keeps the stale
//!   reason the code comments still give.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

/// The page, by its path from the root.
const PAGE: &str = "crates/tierstore/docs/limits.md";

/// The design of the resource-budget manager, whose resources the table names.
const DESIGN: &str = "docs/design/resource-budgets.md";

/// The sections of the page, in the order the page has them: the end state first.
const SECTIONS: &[&str] = &[
    "## The policy",
    "## The bounds",
    "## How it works",
    "## The order of work",
    "## What tierstore does not do",
];

/// The header of the table of bounds.
const COLUMNS: &[&str] = &[
    "Bound",
    "One unit",
    "Real limit it guards",
    "Our bound now, and where it is set",
    "At the bound",
    "Unused or in use",
    "Gauges now",
    "Resource of the manager",
];

/// The words one of which a cell of the real limit holds, to say how its number is known.
const EVIDENCE: &[&str] = &["(measured", "(inferred", "(estimate", "(fixed", "(set"];

/// The values a cell of the unused-or-in-use column starts with.
const KINDS: &[&str] = &["unused", "in use", "both", "fixed"];

/// Facts the page states, each with what it is about.
const FACTS: &[(&str, &str)] = &[
    (
        "a range check in `posix_spawn`",
        "macOS's 10,240 is a range check of posix_spawn",
    ),
    (
        "not a limit on open files",
        "macOS's 10,240 is not a limit on open files",
    ),
    (
        "mount commands run from the helper",
        "the mount commands run from the helper",
    ),
];

/// Reasons the page must not give: the code comments give them still, and they are wrong.
const STALE: &[&str] = &["past which macOS starts no program"];

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A file of the repository, by its path from the root.
fn read(rel: &str) -> String {
    let path = root().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

/// The tracked files the pathspec matches, by `git ls-files`.
fn tracked(pathspec: &str) -> Vec<String> {
    let out = Command::new("git")
        .args(["ls-files", "-z", "--", pathspec])
        .current_dir(root())
        .output()
        .unwrap_or_else(|e| panic!("run git ls-files: {e}"));
    assert!(out.status.success(), "git ls-files failed: {}", out.status);
    String::from_utf8(out.stdout)
        .unwrap_or_else(|e| panic!("git ls-files wrote a path that is not UTF-8: {e}"))
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether a source path is a test, bench or example, not production code.
fn is_test_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name == "tests.rs"
        || name.ends_with("_tests.rs")
        || ["/tests/", "/benches/", "/examples/"]
            .iter()
            .any(|d| path.contains(d))
}

/// Whether `text` holds `word` with no letter, digit or `_` on either side.
fn has_word(text: &str, word: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(word).any(|(at, _)| {
        !text[..at].chars().next_back().is_some_and(part)
            && !text[at + word.len()..].chars().next().is_some_and(part)
    })
}

/// The texts in backticks in `cell`, in order.
fn ticked(cell: &str) -> Vec<&str> {
    cell.split('`').skip(1).step_by(2).collect()
}

/// The words a gauge in backticks stands for: its name, and the value of each label it fixes
/// (`tierstore_fs_holder_held{holder="put_dirs"}` stands for the name and for `put_dirs`).
fn gauge_words(gauge: &str) -> Vec<String> {
    let (name, labels) = gauge.split_once('{').unwrap_or((gauge, ""));
    let mut words = vec![name.to_owned()];
    words.extend(
        labels
            .trim_end_matches('}')
            .split(',')
            .filter_map(|l| l.split_once('='))
            .map(|(_, v)| v.trim_matches('"').to_owned())
            .filter(|v| !v.is_empty()),
    );
    words
}

/// The headings of `SECTIONS` the page lacks or has out of order, as a message; `None` when all
/// are there in order.
fn section_order(page: &str) -> Option<String> {
    let lines: Vec<&str> = page.lines().collect();
    let mut last = None;
    for heading in SECTIONS {
        let Some(at) = lines.iter().position(|l| l.trim_end() == *heading) else {
            return Some(format!("no heading {heading:?}"));
        };
        if last.is_some_and(|l| at < l) {
            return Some(format!(
                "{heading:?} comes before the heading above it in the list"
            ));
        }
        last = Some(at);
    }
    None
}

/// The cells of a table row `| a | b |`, trimmed; `None` for a line that is not one.
fn cells(line: &str) -> Option<Vec<String>> {
    let inner = line.trim().strip_prefix('|')?.strip_suffix('|')?;
    Some(inner.split('|').map(|c| c.trim().to_owned()).collect())
}

/// The rows of the table of bounds: the table right after `## The bounds`, whose header is
/// `COLUMNS`; `Err` names what is wrong.
fn bound_rows(page: &str) -> Result<Vec<Vec<String>>, String> {
    let lines: Vec<&str> = page.lines().collect();
    let heading = lines
        .iter()
        .position(|l| l.trim_end() == SECTIONS[1])
        .ok_or_else(|| format!("no heading {:?}", SECTIONS[1]))?;
    let start = (heading + 1..lines.len())
        .find(|&i| lines[i].starts_with('|') || lines[i].starts_with("## "))
        .filter(|&i| lines[i].starts_with('|'))
        .ok_or("no table under the heading of the bounds")?;
    let header = cells(lines[start]).unwrap_or_default();
    if header != COLUMNS {
        return Err(format!(
            "the table's columns are {header:?}, not {COLUMNS:?}"
        ));
    }
    let rule = lines
        .get(start + 1)
        .and_then(|l| cells(l))
        .unwrap_or_default();
    if rule.is_empty()
        || !rule
            .iter()
            .all(|c| !c.is_empty() && c.chars().all(|ch| ch == '-'))
    {
        return Err("no rule line under the header of the bounds".to_owned());
    }
    let rows: Vec<Vec<String>> = lines
        .get(start + 2..)
        .unwrap_or_default()
        .iter()
        .map_while(|l| cells(l))
        .collect();
    if rows.is_empty() {
        return Err("the table of bounds has no rows".to_owned());
    }
    Ok(rows)
}

/// What is wrong with the rows, each as `bound: what`: a cell count, the evidence of the real
/// limit, the kind, and a bound that names no `` `ident` in `dir/file` `` pair (a path is a text
/// in backticks with a `/`), or names one `source` (a file's text by path, `None` when the file
/// is not tracked) does not hold.
fn row_faults(rows: &[Vec<String>], source: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut faults = Vec::new();
    for row in rows {
        let name = row.first().map_or("", String::as_str);
        if row.len() != COLUMNS.len() {
            faults.push(format!(
                "{name}: {} cells, not {}",
                row.len(),
                COLUMNS.len()
            ));
            continue;
        }
        if !EVIDENCE.iter().any(|e| row[2].contains(e)) {
            faults.push(format!(
                "{name}: the real limit says none of {EVIDENCE:?}: {:?}",
                row[2]
            ));
        }
        if row[2].contains("(fixed") && !row[5].starts_with("fixed") {
            faults.push(format!(
                "{name}: the real limit is fixed, but the kind is {:?}",
                row[5]
            ));
        }
        if !KINDS.iter().any(|k| row[5].starts_with(k)) {
            faults.push(format!(
                "{name}: unused or in use starts with none of {KINDS:?}: {:?}",
                row[5]
            ));
        }
        let ticks = ticked(&row[3]);
        let pairs: Vec<(&str, &str)> = ticks
            .windows(2)
            .filter(|w| w[1].contains('/') && !w[0].contains('/'))
            .map(|w| (w[0], w[1]))
            .collect();
        if pairs.is_empty() {
            faults.push(format!(
                "{name}: the bound names no `identifier` in `dir/file`: {:?}",
                row[3]
            ));
        }
        for (ident, path) in pairs {
            match source(path) {
                None => faults.push(format!("{name}: {path} is not a tracked file")),
                Some(text) if !has_word(&text, ident) => {
                    faults.push(format!("{name}: {path} does not hold {ident}"));
                }
                Some(_) => {}
            }
        }
    }
    faults
}

/// Whether `text` names the metric `name`: whole, or without its `tierstore_` prefix.
fn names_metric(text: &str, name: &str) -> bool {
    has_word(text, name)
        || name
            .strip_prefix("tierstore_")
            .is_some_and(|bare| has_word(text, bare))
}

/// What is wrong with the gauges of the rows, each as `bound: what`: a gauge of the column now
/// that `production` (the text of every production source) does not name.
fn gauge_faults(rows: &[Vec<String>], production: &str) -> Vec<String> {
    let mut faults = Vec::new();
    for row in rows.iter().filter(|r| r.len() == COLUMNS.len()) {
        for gauge in ticked(&row[6]) {
            for (i, word) in gauge_words(gauge).into_iter().enumerate() {
                let named = if i == 0 {
                    names_metric(production, &word)
                } else {
                    has_word(production, &word)
                };
                if !named {
                    faults.push(format!(
                        "{}: gauge now {gauge}: no production source names {word}",
                        row[0]
                    ));
                }
            }
        }
    }
    faults
}

/// What is wrong with the resources of the rows, each as `bound: what`: a resource in backticks
/// in the last column that `design` (the text of the design) does not name as a whole word.
fn resource_faults(rows: &[Vec<String>], design: &str) -> Vec<String> {
    rows.iter()
        .filter(|r| r.len() == COLUMNS.len())
        .flat_map(|row| {
            ticked(&row[7])
                .into_iter()
                .filter(|name| !has_word(design, name))
                .map(|name| format!("{}: the design names no resource {name}", row[0]))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The facts of `FACTS` the page does not state and the reasons of `STALE` it gives.
fn fact_faults(page: &str) -> Vec<String> {
    let flat = page.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut faults: Vec<String> = FACTS
        .iter()
        .filter(|(words, _)| !flat.contains(words))
        .map(|(words, about)| format!("does not say {words:?} ({about})"))
        .collect();
    faults.extend(
        STALE
            .iter()
            .filter(|words| flat.contains(*words))
            .map(|words| format!("gives the stale reason {words:?}")),
    );
    faults
}

/// The text of the tracked production Rust files.
fn production_sources() -> String {
    let mut production = String::new();
    for path in tracked("crates/*.rs") {
        if !is_test_path(&path) {
            production.push_str(&read(&path));
            production.push('\n');
        }
    }
    production
}

#[test]
fn the_limits_page_puts_the_end_state_first() {
    assert_eq!(section_order(&read(PAGE)), None);
}

#[test]
fn every_bound_of_the_limits_page_names_its_evidence_kind_and_source() {
    let rows = bound_rows(&read(PAGE)).unwrap_or_else(|e| panic!("{e}"));
    let files: BTreeSet<String> = tracked(".").into_iter().collect();
    let faults = row_faults(&rows, |path| files.contains(path).then(|| read(path)));
    assert!(faults.is_empty(), "rows of {PAGE}: {faults:#?}");
}

#[test]
fn the_gauges_of_the_limits_page_match_the_code() {
    let rows = bound_rows(&read(PAGE)).unwrap_or_else(|e| panic!("{e}"));
    let faults = gauge_faults(&rows, &production_sources());
    assert!(faults.is_empty(), "gauges of {PAGE}: {faults:#?}");
}

#[test]
fn the_resources_of_the_limits_page_are_the_design_s() {
    let rows = bound_rows(&read(PAGE)).unwrap_or_else(|e| panic!("{e}"));
    let faults = resource_faults(&rows, &read(DESIGN));
    assert!(faults.is_empty(), "resources of {PAGE}: {faults:#?}");
}

#[test]
fn the_limits_page_states_the_macos_spawn_fact_and_not_the_stale_reason() {
    assert_eq!(fact_faults(&read(PAGE)), Vec::<String>::new());
}

/// Asserts that a missing section, and sections out of order, are named.
#[test]
fn a_page_without_the_sections_in_order_is_named() {
    let in_order = SECTIONS.join("\n\nText.\n\n");
    assert_eq!(section_order(&in_order), None);
    let swapped = format!(
        "{}\n\n{}\n\n{}",
        SECTIONS[1],
        SECTIONS[0],
        SECTIONS[2..].join("\n\n")
    );
    assert_eq!(
        section_order(&swapped),
        Some("\"## The bounds\" comes before the heading above it in the list".to_owned())
    );
    assert_eq!(
        section_order("## The policy\n"),
        Some("no heading \"## The bounds\"".to_owned())
    );
}

/// The header and rule lines of the table, as the page writes them.
fn table_head() -> String {
    format!(
        "| {} |\n|{}\n",
        COLUMNS.join(" | "),
        "---|".repeat(COLUMNS.len())
    )
}

/// Asserts that the rows are read from the table under the heading of the bounds, and that a
/// missing heading, a missing table, other columns, a missing rule line (also at the end of the
/// page) or no rows (also at the end of the page) are named.
#[test]
fn the_table_of_bounds_is_read_from_under_its_heading() {
    let row = "| a | b | c | d | e | f | g | h |";
    let page = format!(
        "## The bounds\n\nText.\n\n{}{row}\n\nAfter.\n| x |\n",
        table_head()
    );
    assert_eq!(
        bound_rows(&page),
        Ok(vec![
            ["a", "b", "c", "d", "e", "f", "g", "h"]
                .map(str::to_owned)
                .to_vec()
        ])
    );
    assert_eq!(
        bound_rows("## The policy\n"),
        Err("no heading \"## The bounds\"".to_owned())
    );
    assert_eq!(
        bound_rows("## The bounds\n\nText.\n\n## How it works\n\n| a |\n"),
        Err("no table under the heading of the bounds".to_owned())
    );
    assert_eq!(
        bound_rows("## The bounds\n\n| Bound | Unit |\n|---|---|\n| a | b |\n"),
        Err(format!(
            "the table's columns are [\"Bound\", \"Unit\"], not {COLUMNS:?}"
        ))
    );
    assert_eq!(
        bound_rows(&format!("## The bounds\n\n{}\nText.\n", table_head())),
        Err("the table of bounds has no rows".to_owned())
    );
    let header = format!("| {} |", COLUMNS.join(" | "));
    assert_eq!(
        bound_rows(&format!("## The bounds\n\n{header}\n| a | b |\n")),
        Err("no rule line under the header of the bounds".to_owned())
    );
    assert_eq!(
        bound_rows(&format!("## The bounds\n\n{header}")),
        Err("no rule line under the header of the bounds".to_owned())
    );
    assert_eq!(
        bound_rows(&format!("## The bounds\n\n{}", table_head().trim_end())),
        Err("the table of bounds has no rows".to_owned())
    );
}

fn row(cells: [&str; 8]) -> Vec<String> {
    cells.map(str::to_owned).to_vec()
}

/// Asserts that a good row has no fault, and that each fault of a row is named: its cell count,
/// its evidence, its kind, a fixed limit on a row of another kind, a bound with no identifier, an untracked file, and an identifier the
/// file does not hold (a longer word that only contains it does not count).
#[test]
fn a_row_without_evidence_kind_or_a_held_identifier_is_named() {
    let source = |path: &str| match path {
        "d/a.rs" => {
            Some("const MAX_OPEN: usize = 1536;\nconst MAX_OPEN_ENTRIES: usize = 1;".to_owned())
        }
        _ => None,
    };
    let good = row([
        "open",
        "an entry",
        "1,048,576 (measured)",
        "1536, `MAX_OPEN` in `d/a.rs`",
        "refused",
        "in use: held",
        "none",
        "none",
    ]);
    assert_eq!(
        row_faults(std::slice::from_ref(&good), source),
        Vec::<String>::new()
    );
    let bad = [
        row(["short", "", "", "", "", "", "", ""])[..3].to_vec(),
        row([
            "vague",
            "u",
            "a lot",
            "`MAX_OPEN` in `d/a.rs`",
            "x",
            "sometimes",
            "",
            "",
        ]),
        row([
            "bare",
            "u",
            "1 (fixed)",
            "1536, set in `d/a.rs`",
            "x",
            "fixed",
            "",
            "",
        ]),
        row([
            "mislabelled",
            "u",
            "1 (fixed)",
            "`MAX_OPEN` in `d/a.rs`",
            "x",
            "unused",
            "",
            "",
        ]),
        row([
            "gone",
            "u",
            "1 (inferred)",
            "`MAX_OPEN` in `d/b.rs`",
            "x",
            "unused",
            "",
            "",
        ]),
        row([
            "renamed",
            "u",
            "1 (estimate)",
            "`MAX_OPE` in `d/a.rs`",
            "x",
            "both",
            "",
            "",
        ]),
    ];
    assert_eq!(
        row_faults(&bad, source),
        vec![
            "short: 3 cells, not 8".to_owned(),
            "vague: the real limit says none of [\"(measured\", \"(inferred\", \"(estimate\", \"(fixed\", \"(set\"]: \"a lot\"".to_owned(),
            "vague: unused or in use starts with none of [\"unused\", \"in use\", \"both\", \"fixed\"]: \"sometimes\"".to_owned(),
            "bare: the bound names no `identifier` in `dir/file`: \"1536, set in `d/a.rs`\"".to_owned(),
            "mislabelled: the real limit is fixed, but the kind is \"unused\"".to_owned(),
            "gone: d/b.rs is not a tracked file".to_owned(),
            "renamed: d/a.rs does not hold MAX_OPE".to_owned(),
        ]
    );
}

/// Asserts that a gauge now must be named by production code (a label value too), whole or
/// without its `tierstore_` prefix, and that a short row is skipped.
#[test]
fn a_gauge_the_code_does_not_match_is_named() {
    let production = "\"tierstore_x_held\" holder=\"put_dirs\" \"bare_bytes\"";
    let rows = [
        row([
            "fine",
            "",
            "",
            "",
            "",
            "",
            "`tierstore_x_held{holder=\"put_dirs\"}`, `tierstore_bare_bytes`",
            "",
        ]),
        row([
            "stale",
            "",
            "",
            "",
            "",
            "",
            "`tierstore_test_only`, `tierstore_x_held{holder=\"put_files\"}`, `tierstore_x`",
            "",
        ]),
        row(["skipped", "", "", "", "", "", "`nowhere`", ""])[..7].to_vec(),
    ];
    assert_eq!(
        gauge_faults(&rows, production),
        vec![
            "stale: gauge now tierstore_test_only: no production source names tierstore_test_only".to_owned(),
            "stale: gauge now tierstore_x_held{holder=\"put_files\"}: no production source names put_files".to_owned(),
            "stale: gauge now tierstore_x: no production source names tierstore_x".to_owned(),
        ]
    );
}

/// Asserts that a resource must be a whole word of the design, that several in one cell are each
/// checked, that a cell with none has no fault, and that a short row is skipped.
#[test]
fn a_resource_the_design_does_not_name_is_named() {
    let design = "`Descriptors`, `Memory`, `CacheDisk`";
    let rows = [
        row(["fine", "", "", "", "", "", "", "`Descriptors`, `CacheDisk`"]),
        row(["none", "", "", "", "", "", "", "none (fixed)"]),
        row([
            "typo",
            "",
            "",
            "",
            "",
            "",
            "",
            "`Descriptor`, `Memory`, `Disk`",
        ]),
        row(["skipped", "", "", "", "", "", "", "`Nowhere`"])[..7].to_vec(),
    ];
    assert_eq!(
        resource_faults(&rows, design),
        vec![
            "typo: the design names no resource Descriptor".to_owned(),
            "typo: the design names no resource Disk".to_owned(),
        ]
    );
}

/// Asserts that the facts are found across line breaks, and that a missing fact and a stale
/// reason are named.
#[test]
fn a_page_without_the_spawn_facts_or_with_the_stale_reason_is_named() {
    let good = "macOS's 10,240 is a range check in\n`posix_spawn`, not a limit on open files;\nthe mount commands run from the helper.";
    assert_eq!(fact_faults(good), Vec::<String>::new());
    let bad = "10,240 descriptors, past which macOS starts no program; mount commands run from the helper.";
    assert_eq!(
        fact_faults(bad),
        vec![
            "does not say \"a range check in `posix_spawn`\" (macOS's 10,240 is a range check of posix_spawn)".to_owned(),
            "does not say \"not a limit on open files\" (macOS's 10,240 is not a limit on open files)".to_owned(),
            "gives the stale reason \"past which macOS starts no program\"".to_owned(),
        ]
    );
}

/// Asserts which paths count as tests, and that a word is matched whole.
#[test]
fn test_paths_and_whole_words_are_told_apart() {
    assert!(is_test_path("crates/a/src/tests.rs"));
    assert!(is_test_path("crates/a/src/b_tests.rs"));
    assert!(is_test_path("crates/a/tests/c.rs"));
    assert!(is_test_path("crates/a/benches/c.rs"));
    assert!(is_test_path("crates/a/examples/c.rs"));
    assert!(!is_test_path("crates/a/src/b.rs"));
    assert!(has_word("x \"abc\" y", "abc"));
    assert!(has_word("abc", "abc"));
    assert!(!has_word("abc_d", "abc"));
    assert!(!has_word("zabc", "abc"));
    assert!(has_word("zabc abc", "abc"));
    assert_eq!(
        gauge_words("m{a=\"x\",b=\"\"}"),
        vec!["m".to_owned(), "x".to_owned()]
    );
}
