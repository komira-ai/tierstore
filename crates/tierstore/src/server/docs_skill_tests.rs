//! The skill of the docs (`skills/tierstore/skill.md` in this crate, the `[skill]` of `docs.toml`) and the
//! example files it links (`config-examples/`): each link of the skill names a file the skill
//! bundle can hold, each example is a whole set of files the build's `doc_examples` target runs,
//! and the example the skill gives as a valid file for a storage node is held to its expected
//! file by its keys. The build runs each example's `check.sh` with the real `tierstore` on the
//! farm (`crates/tierstore/BUCK`, `examples`); these hold, on every `cargo test`, what does not
//! need a shell.

use std::path::{Path, PathBuf};

use crate::server::cli::Cli;

/// The skill's text, which `docs.toml`'s `[skill] text` names (from this crate's directory).
const SKILL: &str = "skills/tierstore/skill.md";

/// The directories a link of the skill may name a file under (from this crate's directory): the
/// root of the pages and the root of the example files of `docs.toml`, which are what
/// `skillbundle assemble` copies into a bundle.
const ROOTS: &[&str] = &["docs", "config-examples"];

/// The files of each example, which `crates/tierstore/BUCK`'s `examples` runs by its `check.sh`.
const EXAMPLE_FILES: &[&str] = &["check.sh", "expected.txt", "tierstore.toml"];

fn crate_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|why| panic!("{}: {why}", path.display()))
}

/// The targets of the inline links of `text`, `[words](target)`, outside fenced code.
fn links(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        let mut rest = line;
        while !fenced && let Some(at) = rest.find("](") {
            let after = &rest[at + 2..];
            let end = after
                .find(')')
                .unwrap_or_else(|| panic!("a link not closed on its line: {line}"));
            found.push(after[..end].to_owned());
            rest = &after[end..];
        }
    }
    found
}

/// `target`, a link of the page at `page`, read from the page's directory with its `..` and `.`
/// taken away, as GitHub and the docs tools read it; the anchor is dropped.
fn resolve(page: &Path, target: &str) -> PathBuf {
    let file = target.split('#').next().unwrap_or(target);
    let mut path = page
        .parent()
        .expect("a page is in a directory")
        .to_path_buf();
    for part in file.split('/') {
        match part {
            ".." => {
                assert!(path.pop(), "{target} climbs out of the repository");
            }
            "." | "" => {}
            part => path.push(part),
        }
    }
    path
}

/// Asserts that every link of the skill's text that is not an address on the web names a file of
/// the repository under the root of the pages or the root of the example files, the only places a
/// skill bundle takes a file from, and that it links the three files of the storage node's example.
#[test]
fn skill_text_links_resolve_in_repo() {
    let page = crate_dir().join(SKILL);
    let mut example_files = Vec::new();
    for target in links(&read(&page)) {
        if target.contains("://") {
            continue;
        }
        let file = resolve(&page, &target);
        assert!(file.is_file(), "{SKILL}: the link {target} names no file");
        let from_crate = file
            .strip_prefix(crate_dir())
            .unwrap_or_else(|_| panic!("{SKILL}: the link {target} leaves crates/tierstore"));
        assert!(
            ROOTS.iter().any(|root| from_crate.starts_with(root)),
            "{SKILL}: the link {target} is under none of {ROOTS:?}"
        );
        if from_crate.starts_with("config-examples") {
            example_files.push(from_crate.to_string_lossy().into_owned());
        }
    }
    example_files.sort();
    assert_eq!(
        example_files,
        [
            "config-examples/storage-node/check.sh",
            "config-examples/storage-node/expected.txt",
            "config-examples/storage-node/tierstore.toml",
        ]
    );
}

/// Asserts that the link reader takes the links of a line, none in fenced code, and that a link
/// is read from its page's directory, its anchor dropped.
#[test]
fn the_link_reader_reads_links_outside_code() {
    let text = "a [b](x.md#h) and [c](../y/z.toml)\n```sh\n[d](no.md)\n```\n[e](https://w)\n";
    assert_eq!(links(text), ["x.md#h", "../y/z.toml", "https://w"]);
    assert_eq!(
        resolve(Path::new("/r/s/t/page.md"), "../../docs/./a.md#k"),
        Path::new("/r/docs/a.md")
    );
}

/// Asserts that each directory under `config-examples/` holds exactly an example's three files,
/// so that the build's `examples`, which runs each `check.sh`, leaves none of them out, and that
/// each expected file ends with the exit status the run writes after the output.
#[test]
fn every_config_example_has_its_check_and_expected_file() {
    let root = crate_dir().join("config-examples");
    let mut shapes = 0;
    for entry in std::fs::read_dir(&root).unwrap() {
        let dir = entry.unwrap().path();
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, EXAMPLE_FILES, "{}", dir.display());
        let expected = read(&dir.join("expected.txt"));
        assert!(
            expected
                .lines()
                .last()
                .is_some_and(|line| line.starts_with("exit status: ")),
            "{}: {expected:?}",
            dir.display()
        );
        shapes += 1;
    }
    assert!(shapes >= 3, "{shapes} examples under {}", root.display());
}

/// Asserts that the storage node's example, the valid file the skill gives, is one the loader
/// takes with nothing to say, as its expected file says (`exit status: 0` alone), and that a
/// one-byte edit of one of its keys, `budget` to `budgex`, is a file the loader refuses: its
/// `check.sh` then prints the refusal and exits 2, which is not its expected file, so the build's
/// `examples` fails.
#[test]
fn skill_example_bad_key_fails() {
    let dir = crate_dir().join("config-examples/storage-node");
    let text = read(&dir.join("tierstore.toml"));
    assert_eq!(read(&dir.join("expected.txt")), "exit status: 0\n");
    assert_eq!(
        Cli::check_config_text(&text).map_err(|why| why.to_string()),
        Ok(Vec::new())
    );
    let edited = text.replacen("budget =", "budgex =", 1);
    assert_eq!(edited.len(), text.len());
    assert_eq!(
        edited
            .bytes()
            .zip(text.bytes())
            .filter(|(a, b)| a != b)
            .count(),
        1
    );
    let why = Cli::check_config_text(&edited)
        .expect_err("a storage node's file without hot_store.budget is refused")
        .to_string();
    assert!(why.contains("hot_store.budget"), "{why}");
}
