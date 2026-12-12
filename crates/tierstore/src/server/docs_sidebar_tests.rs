//! The sidebar of the documentation site held to the pages of `docs/`: the `[[section]]` lists of
//! `docs.toml`, which the docs tools build the sidebar from, name only pages that exist, each in
//! one section; the home page is one of them; and every page of `docs/` is in a section.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::said;

/// The manifest of the site, in the crate's directory.
const MANIFEST: &str = "docs.toml";

/// The root of the repository, which the paths of the manifest are read from.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The text of the manifest.
fn manifest() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(MANIFEST);
    std::fs::read_to_string(path).expect("the manifest of the site")
}

/// The `.md` files under `dir`, by their path from the repository's root (`rel` is `dir`'s).
fn pages_under(dir: &Path, rel: &str, out: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).expect("a directory of docs/") {
        let path = entry.expect("a directory entry").path();
        let name = path
            .file_name()
            .expect("a name")
            .to_string_lossy()
            .into_owned();
        let at = format!("{rel}/{name}");
        if path.is_dir() {
            pages_under(&path, &at, out);
        } else if name.ends_with(".md") {
            out.insert(at);
        }
    }
}

/// The pages of the crate's `docs/`.
fn pages_on_disk() -> BTreeSet<String> {
    let mut pages = BTreeSet::new();
    let rel = "crates/tierstore/docs";
    pages_under(&root().join(rel), rel, &mut pages);
    pages
}

/// What the sidebar of `manifest` says that is not so of the pages: `exists` says whether a path
/// from the repository's root is a file, `on_disk` are the pages of `docs/`. The second value is
/// the number of pages the sections name.
fn sidebar_problems(
    manifest: &str,
    exists: impl Fn(&str) -> bool,
    on_disk: &BTreeSet<String>,
) -> (Vec<String>, usize) {
    let table: toml::Table = match toml::from_str(manifest) {
        Ok(table) => table,
        Err(why) => {
            return (
                vec![format!("{MANIFEST} does not parse: {}", why.message())],
                0,
            );
        }
    };
    let mut problems = Vec::new();
    let mut named = BTreeSet::new();
    let sections = table
        .get("section")
        .and_then(toml::Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if sections.is_empty() {
        problems.push(format!("{MANIFEST} has no [[section]]"));
    }
    for section in sections {
        let name = section
            .get("name")
            .and_then(toml::Value::as_str)
            .unwrap_or("(no name)");
        let Some(pages) = section.get("pages").and_then(toml::Value::as_array) else {
            problems.push(format!("the section {name} lists no pages"));
            continue;
        };
        for page in pages {
            let Some(page) = page.as_str() else {
                problems.push(format!("the section {name} has a page that is not a path"));
                continue;
            };
            if !named.insert(page.to_owned()) {
                problems.push(format!("{page} is in two sections"));
            }
            if !exists(page) {
                problems.push(format!(
                    "the section {name} names {page}, which is not a page"
                ));
            }
        }
    }
    match table.get("home").and_then(toml::Value::as_str) {
        None => problems.push(format!("{MANIFEST} names no home page")),
        Some(home) if !named.contains(home) => {
            problems.push(format!("the home page {home} is in no section"));
        }
        Some(_) => {}
    }
    for page in on_disk.iter().filter(|page| !named.contains(*page)) {
        problems.push(format!("{page} is in no section of {MANIFEST}"));
    }
    (problems, named.len())
}

/// The problems of `manifest` against the repository.
fn checked(manifest: &str) -> Vec<String> {
    let root = root();
    sidebar_problems(manifest, |page| root.join(page).is_file(), &pages_on_disk()).0
}

/// The manifest with `from` replaced by `to`; `from` must be in it.
fn changed(from: &str, to: &str) -> String {
    let text = manifest();
    assert!(text.contains(from), "{MANIFEST} has no {from:?}");
    text.replacen(from, to, 1)
}

/// Asserts that each page a section of the sidebar names exists, once, that the home page is one
/// of them, and that every page of `docs/` is named. Catches a page renamed or deleted under a
/// sidebar that still names it, and a page added to `docs/` that no reader can reach.
#[test]
fn claims_sidebar_names_every_page_and_only_pages() {
    let on_disk = pages_on_disk();
    assert!(on_disk.len() >= 20, "docs/ has {} pages", on_disk.len());
    let root = root();
    let (problems, named) = sidebar_problems(&manifest(), |p| root.join(p).is_file(), &on_disk);
    assert_eq!(problems, Vec::<String>::new());
    assert_eq!(named, on_disk.len());
}

/// Asserts that a sidebar naming a page that is not there, leaving a page out, naming one twice,
/// with no home page or one in no section, a section without pages, a page that is not a path,
/// and a manifest that is not TOML are each reported.
#[test]
fn claims_sidebar_fails_on_wrong_page() {
    let index = "    \"crates/tierstore/docs/index.md\",\n";
    let extra = changed(
        index,
        &format!("{index}    \"crates/tierstore/docs/no-such-page.md\",\n"),
    );
    let problems = checked(&extra);
    assert_eq!(
        problems,
        ["the section Start names crates/tierstore/docs/no-such-page.md, which is not a page"]
    );
    let keys = "    \"crates/tierstore/docs/keys.md\",\n";
    let left_out = changed(keys, "");
    assert_eq!(
        checked(&left_out),
        ["crates/tierstore/docs/keys.md is in no section of docs.toml"]
    );
    let twice = changed(index, &format!("{index}{keys}"));
    assert_eq!(
        checked(&twice),
        ["crates/tierstore/docs/keys.md is in two sections"]
    );
    let other_home = changed(
        "home = \"crates/tierstore/docs/index.md\"",
        "home = \"crates/tierstore/docs/home.md\"",
    );
    assert_eq!(
        checked(&other_home),
        ["the home page crates/tierstore/docs/home.md is in no section"]
    );
    let no_home = changed("home = \"crates/tierstore/docs/index.md\"\n", "");
    assert_eq!(checked(&no_home), ["docs.toml names no home page"]);
    let not_a_path = changed(index, &format!("{index}    1,\n"));
    assert_eq!(
        checked(&not_a_path),
        ["the section Start has a page that is not a path"]
    );
    let no_pages = format!("{}\n[[section]]\nname = \"Empty\"\n", manifest());
    assert_eq!(checked(&no_pages), ["the section Empty lists no pages"]);
    let nameless = format!("{}\n[[section]]\n", manifest());
    assert_eq!(checked(&nameless), ["the section (no name) lists no pages"]);
    let problems = checked("home = \"crates/tierstore/docs/index.md\"\n");
    assert!(
        said(&problems, "docs.toml has no [[section]]"),
        "{problems:?}"
    );
    assert!(
        said(&problems, "crates/tierstore/docs/index.md is in no section"),
        "{problems:?}"
    );
    let problems = checked("[[section]\n");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(said(&problems, "docs.toml does not parse"), "{problems:?}");
}
