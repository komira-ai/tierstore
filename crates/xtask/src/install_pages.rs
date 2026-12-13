//! The verify commands of the install guide (`crates/tierstore/docs/install.md`), which is also the
//! site's install page, read for the tests that hold them to what this crate checks a release
//! with.

use std::path::Path;

/// The install pages, each with its path from the repository root.
pub fn pages() -> [(&'static str, String); 1] {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    ["crates/tierstore/docs/install.md"].map(|path| {
        let text = std::fs::read_to_string(root.join(path)).expect("an install page");
        (path, text)
    })
}

/// The command lines of `text`: continued lines joined, a leading `$ ` prompt dropped, words one
/// space apart.
fn lines_of(text: &str) -> Vec<String> {
    text.replace("\\\n", " ")
        .lines()
        .map(|line| {
            let line = line.trim().trim_start_matches("$ ");
            line.split_whitespace().collect::<Vec<_>>().join(" ")
        })
        .collect()
}

/// The command lines of `page` that start with `start` and hold `has`.
pub fn commands(page: &str, start: &str, has: &str) -> Vec<String> {
    lines_of(page)
        .into_iter()
        .filter(|line| line.starts_with(start) && line.contains(has))
        .collect()
}

/// The command lines of each fenced code block of `page`, in order, so that a reader can tell two
/// commands of one block from two of different blocks.
fn blocks(page: &str) -> Vec<Vec<String>> {
    page.split("```").skip(1).step_by(2).map(lines_of).collect()
}

/// The `--flag` words of a command line.
pub fn flags(line: &str) -> Vec<&str> {
    line.split(' ').filter(|w| w.starts_with("--")).collect()
}

/// The word after `flag` in a command line.
pub fn value_of<'a>(line: &'a str, flag: &str) -> &'a str {
    let words: Vec<&str> = line.split(' ').collect();
    let at = words
        .iter()
        .position(|w| *w == flag)
        .expect("the flag is in the line");
    words.get(at + 1).copied().expect("a value after the flag")
}

#[test]
fn a_command_is_read_from_a_code_block_of_the_guide() {
    // Catches: a reader that keeps the prompt of a block, splits a continued line, or drops a
    // `<placeholder>` of the guide.
    let prompted = "```sh\n$ gh a <f> \\\n    --b c\n```\n";
    assert_eq!(commands(prompted, "gh a", "--b"), ["gh a <f> --b c"]);
    let md = "Run `gh a`:\n\n```sh\ngh a <f> \\\n  --b c\n```\n";
    assert_eq!(commands(md, "gh a", ""), ["gh a <f> --b c"]);
    assert_eq!(commands(md, "gh a", "--d"), Vec::<String>::new());
    assert_eq!(flags("gh a <f> --b c --d"), ["--b", "--d"]);
    assert_eq!(value_of("gh a <f> --b c --d", "--b"), "c");
}

/// Whether every `systemctl start tierstore` line of `page` directly follows a
/// `systemctl daemon-reload` line of the same code block, and the page has at least one such start.
fn reloads_before_every_start(page: &str) -> bool {
    let mut starts = 0;
    for block in blocks(page) {
        for (at, line) in block.iter().enumerate() {
            if line == "systemctl start tierstore" {
                starts += 1;
                if at == 0 || block[at - 1] != "systemctl daemon-reload" {
                    return false;
                }
            }
        }
    }
    starts > 0
}

#[test]
fn a_start_block_reloads_the_unit_first_and_a_start_without_a_reload_is_rejected() {
    // Catches: an install page that starts the service after the edit without a `daemon-reload`
    // directly before the start in the same block, such as a reload in an earlier block with the
    // editing instructions between it and a start-only block (the shape of the pages before this
    // fix).
    let good = "```sh\nsystemctl daemon-reload\nsystemctl start tierstore\n```\n";
    let bare = "```sh\nsystemctl start tierstore\n```\n";
    let apart = "```sh\nsystemctl daemon-reload\nsystemctl status tierstore\nsystemctl start tierstore\n```\n";
    let earlier = "```sh\nsystemctl daemon-reload\n```\n\nEdit the unit.\n\n```sh\nsystemctl start tierstore\n```\n";
    assert!(reloads_before_every_start(good));
    assert!(!reloads_before_every_start(bare));
    assert!(!reloads_before_every_start(apart));
    assert!(!reloads_before_every_start(earlier));
    assert!(!reloads_before_every_start("no commands here"));
    // The install guide starts the service, and must reload first.
    let mut starting = 0;
    for (name, page) in pages() {
        if page.contains("systemctl start tierstore") {
            assert!(reloads_before_every_start(&page), "{name}");
            starting += 1;
        }
    }
    assert!(starting >= 1, "no install page starts the service");
}
