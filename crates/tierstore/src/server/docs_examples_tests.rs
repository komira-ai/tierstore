//! The examples of the operator guide run through the real configuration loader.
//!
//! Every ```` ```toml ```` block that is not a fragment, on the landing page of the docs
//! (`docs/index.md`), each example (`docs/examples/*.md`), each page of the cookbook
//! (`docs/cookbook/*.md`) and the configuring guide (`docs/configure.md`), is a whole file, and
//! must load as the start loads it, into the shape the page says it is. `docs_tests` holds the
//! same pages to the code for flags, keys and links; this holds the files themselves, so an
//! example cannot go stale when a rule of the loader changes.

use std::path::Path;

use super::config::{Settings, settings_from_text};
use super::config_testing::DEFAULTS;
use super::docs_tests::fences::read_info;

/// The shape of file a page shows.
#[derive(Debug, PartialEq)]
enum Shape {
    Storage,
    Cache,
    Combined,
    Cold,
}

/// The pages: file under `docs/`, how many TOML blocks it has, and the shape of each.
const PAGES: &[(&str, &[Shape])] = &[
    ("index.md", &[Shape::Storage]),
    ("examples/directory-as-bucket.md", &[Shape::Storage]),
    ("examples/cache-in-front-of-s3.md", &[Shape::Cache]),
    ("examples/cache-hot-cold.md", &[Shape::Combined]),
    ("cookbook/ci-cache.md", &[Shape::Storage]),
    ("cookbook/content-addressed-cache.md", &[Shape::Storage]),
    ("cookbook/create-only-puts.md", &[Shape::Storage]),
    ("cookbook/disk-in-front-of-a-bucket.md", &[Shape::Storage]),
    ("cookbook/metrics-scrape.md", &[Shape::Storage]),
    ("cookbook/multipart-upload.md", &[Shape::Storage]),
    ("cookbook/presigned-urls.md", &[Shape::Storage]),
    ("cookbook/put-and-get.md", &[Shape::Storage]),
    ("cookbook/range-reads.md", &[Shape::Storage]),
    ("cookbook/read-through-cache.md", &[Shape::Cache]),
    (
        "configure.md",
        &[
            Shape::Storage,
            Shape::Cache,
            Shape::Combined,
            Shape::Cache,
            Shape::Cold,
            Shape::Cold,
            Shape::Storage,
            Shape::Storage,
        ],
    ),
];

fn read(page: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("docs")
        .join(page);
    std::fs::read_to_string(&path).unwrap_or_else(|why| panic!("{}: {why}", path.display()))
}

/// Whether `line` opens a fence of a whole TOML file: a ```` ```toml ```` fence with whatever
/// attributes, and not a fragment (ignored with the reason of a fragment: not a whole file).
fn opens_toml_file(line: &str) -> bool {
    let info = line.strip_prefix("```").map(read_info);
    info.is_some_and(|info| info.is_ok_and(|i| i.lang == "toml" && !i.is_fragment()))
}

/// The bodies of the ```` ```toml ```` fences of `text` that are whole files.
fn toml_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut open: Option<String> = None;
    for line in text.lines() {
        match (&mut open, line) {
            (None, _) if opens_toml_file(line) => open = Some(String::new()),
            (Some(_), "```") => blocks.extend(open.take()),
            (Some(body), _) => {
                body.push_str(line);
                body.push('\n');
            }
            (None, _) => {}
        }
    }
    blocks
}

fn shape_of(settings: &Settings) -> Shape {
    match settings {
        Settings::Storage(_) => Shape::Storage,
        Settings::Cache(_) => Shape::Cache,
        Settings::Combined(_) => Shape::Combined,
        Settings::Cold(_) => Shape::Cold,
    }
}

/// Asserts that every TOML file of the docs landing page, of the examples and of the configuring
/// guide loads through
/// the loader into the shape its page names. Catches an example that a change of the loader (a
/// renamed key, a new rule, a shape refused) left behind.
#[test]
fn every_toml_file_of_the_docs_landing_page_and_the_examples_loads() {
    for (page, shapes) in PAGES {
        let blocks = toml_blocks(&read(page));
        assert_eq!(
            blocks.len(),
            shapes.len(),
            "{page}: the TOML files it shows"
        );
        for (block, want) in blocks.iter().zip(*shapes) {
            let settings = settings_from_text(block, DEFAULTS)
                .unwrap_or_else(|why| panic!("{page}: the loader refuses the file: {why}"));
            assert_eq!(&shape_of(&settings), want, "{page}: the shape of the file");
        }
    }
}

/// Asserts that a block the loader refuses is found by this test's own check: a hot tier with no
/// budget (which every hot-tier example needs) and a file with a hot tier and no cold tier are both
/// refused.
#[test]
fn a_file_the_loader_refuses_is_found() {
    let example = &toml_blocks(&read("examples/directory-as-bucket.md"))[0];
    let no_budget = example.replace("budget = \"200GiB\"\n", "");
    assert!(settings_from_text(&no_budget, DEFAULTS).is_err());
    let no_cold = example.replace(
        "[cold_store]\nkind = \"dir\"\npath = \"/srv/big/tierstore\"\n",
        "",
    );
    assert_ne!(&no_cold, example, "the cold table was in the file");
    assert!(settings_from_text(&no_cold, DEFAULTS).is_err());
}

/// Asserts that a fence of a whole TOML file is told from the others by its fence line read as
/// `docs_fences_tests` reads it: its attributes do not matter, a fragment is not one, nor is a
/// block of another language, a line that is no fence or a fence line that cannot be read.
#[test]
fn a_whole_toml_file_is_told_by_its_fence_line() {
    for line in [
        "```toml",
        "```toml group=node",
        "```toml file=a.toml group=g",
    ] {
        assert!(opens_toml_file(line), "{line}");
    }
    let not = [
        "```toml ignore (a fragment of a file; only its keys are checked)",
        "```sh",
        "toml",
        "```toml mode=x",
    ];
    for line in not {
        assert!(!opens_toml_file(line), "{line}");
    }
}

/// Asserts that every example page and every page of the cookbook has the parts the site promises:
/// what it is for, a diagram, the file, the commands, what to expect and the limits.
#[test]
fn every_example_has_a_diagram_a_file_commands_and_limits() {
    let examples = PAGES
        .iter()
        .filter(|(page, _)| page.starts_with("examples/") || page.starts_with("cookbook/"));
    for (page, _) in examples {
        let text = read(page);
        for heading in [
            "## What it is for",
            "## The file",
            "## Commands",
            "## What to expect",
            "## Limits",
        ] {
            assert!(
                text.contains(&format!("\n{heading}\n")),
                "{page}: no {heading}"
            );
        }
        assert!(text.contains("\n```diagram\n"), "{page}: no diagram");
    }
}

// The skill of the docs and the example files it links (docs_skill_tests.rs): declared here, beside the
// tests of the examples the pages show, so that `mod.rs` stays under 1000 lines.
#[path = "docs_skill_tests.rs"]
mod skill;
