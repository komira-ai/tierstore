//! The commands of `tierstore` the pages name: each must be a verb the binary has.
//!
//! A command is a span, or a line of a fenced block, whose first word is the program (`tierstore`,
//! or a path that ends in `/tierstore`, after a `sudo`, a `$` prompt or clap's `Usage:`) and whose
//! next word is lowercase letters and `-`: that word must be a verb of the binary. A flag, a
//! placeholder (`tierstore <version>`) or a version after the program is not a command. Every page
//! of `crates/tierstore/docs/` is read, the generated reference of `reference/` with them, outside
//! their `Not in a release yet` sections, so that no page tells an operator to run a verb that is
//! gone, as `tierstore mcp` went, or one that never was.

use std::collections::BTreeSet;

use super::{Doc, docs_dir, parse, read_docs, read_pages};

/// The verbs of the binary: those clap parses ([`crate::server::cli::commands`], each by the
/// program name it is parsed under) and those read by hand (`fs`, `command-helper`,
/// `update-hook`, `config-hook`).
fn verbs() -> BTreeSet<String> {
    let mut verbs: BTreeSet<String> = crate::server::cli::commands()
        .iter()
        .filter_map(|command| command.get_bin_name()?.strip_prefix("tierstore "))
        .map(str::to_owned)
        .collect();
    verbs.insert(crate::server::verbs::FS.to_owned());
    verbs.insert(crate::server::treefs::command_helper::VERB.to_owned());
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    verbs.extend(
        [
            crate::server::update_hook::VERB,
            crate::server::update_hook::config_hook::VERB,
        ]
        .map(str::to_owned),
    );
    verbs
}

/// The verb `command` runs `tierstore` with, or `None` when it is not a command of `tierstore`.
fn verb_of(command: &str) -> Option<&str> {
    let mut words = command.split_whitespace();
    let mut program = words.next()?;
    if ["sudo", "$", "Usage:"].contains(&program) {
        program = words.next()?;
    }
    if program != "tierstore" && !program.ends_with("/tierstore") {
        return None;
    }
    let verb = words.next()?;
    let shaped = verb.starts_with(|c: char| c.is_ascii_lowercase())
        && verb.chars().all(|c| c.is_ascii_lowercase() || c == '-');
    shaped.then_some(verb)
}

/// Every command of `docs` whose verb is not in `verbs`, each naming the page and the line.
fn unknown_commands(docs: &[Doc], verbs: &BTreeSet<String>) -> Vec<String> {
    let mut problems = Vec::new();
    for doc in docs {
        let page = parse(&doc.text);
        let spans = page.spans.iter().map(|(line, text)| (*line, text.as_str()));
        let block_lines = page.blocks.iter().flat_map(|block| {
            block
                .body
                .lines()
                .enumerate()
                .map(move |(at, text)| (block.line + 1 + at, text))
        });
        for (line, text) in spans.chain(block_lines) {
            if let Some(verb) = verb_of(text).filter(|verb| !verbs.contains(*verb)) {
                let name = &doc.name;
                problems.push(format!(
                    "{name}:{line}: tierstore {verb} is not a verb of tierstore"
                ));
            }
        }
    }
    problems
}

/// The pages of `docs/` and of the generated reference, `docs/reference/`.
fn pages() -> Vec<Doc> {
    let mut docs = read_docs();
    read_pages(&docs_dir().join("reference"), "reference/", &mut docs);
    docs
}

/// One page, `page.md`, of `text`.
fn page(text: &str) -> Vec<Doc> {
    vec![Doc {
        name: "page.md".to_owned(),
        text: text.to_owned(),
    }]
}

/// Asserts that every command the pages and the reference name is a verb of the binary, and that
/// the check reads both: the reference's usage line of `gc`, the guide's `update-hook` block and
/// its spans of `fs`, a verb read by hand, are among the commands it found. Catches a page that
/// still tells an operator to run `tierstore mcp` (or any verb removed), and a reference page left
/// behind by one.
#[test]
fn every_command_a_page_names_is_a_verb_of_the_binary() {
    let docs = pages();
    assert!(
        docs.iter().any(|doc| doc.name == "reference/cli.md"),
        "the reference is read"
    );
    let verbs = verbs();
    for verb in ["format-epoch", "entries", "attachments", "gc", "fs"] {
        assert!(verbs.contains(verb), "{verb} is a verb: {verbs:?}");
    }
    assert!(!verbs.contains("mcp"), "{verbs:?}");
    assert_eq!(unknown_commands(&docs, &verbs), Vec::<String>::new());
    let mut named = BTreeSet::new();
    for doc in &docs {
        let page = parse(&doc.text);
        let blocks = page.blocks.iter().flat_map(|b| b.body.lines());
        let spans = page.spans.iter().map(|(_, text)| text.as_str());
        named.extend(spans.chain(blocks).filter_map(verb_of).map(str::to_owned));
    }
    for verb in ["gc", "update-hook", "fs"] {
        assert!(
            named.contains(verb),
            "no page names tierstore {verb}: {named:?}"
        );
    }
}

/// Asserts that a verb the binary does not have is found in a span, in a shell line run with
/// `sudo` and by path, and in clap's usage line, each at its page and line; and that what only
/// resembles a command (a flag, a placeholder, a version, another program, the program's name
/// alone, with a colon or before a capital, a prompt before a real verb, a diagram's arrow) is not
/// taken for one.
#[test]
fn a_verb_the_binary_does_not_have_is_found() {
    let verbs = verbs();
    let wrong = concat!(
        "Run `tierstore mcp stdio --socket s`.\n",
        "\n",
        "```sh\n",
        "sudo /usr/libexec/tierstore/tierstore mcp\n",
        "```\n",
        "\n",
        "```text\n",
        "Usage: tierstore mcp <COMMAND>\n",
        "```\n",
    );
    assert_eq!(
        unknown_commands(&page(wrong), &verbs),
        [
            "page.md:1: tierstore mcp is not a verb of tierstore",
            "page.md:4: tierstore mcp is not a verb of tierstore",
            "page.md:8: tierstore mcp is not a verb of tierstore",
        ]
    );
    let alike = concat!(
        "`tierstore --config f`, `./tierstore --version`, `tierstore <version> listen=a`,\n",
        "`tierstore 0.3.1`, `tierstores mcp`, `tierstore: mcp`, `tierstore`, `tierstore Mcp`,\n",
        "`mcp tierstore`, `sudo`.\n",
        "\n",
        "```sh\n",
        "install -g tierstore config.toml /etc\n",
        "$ tierstore gc legacy --config f\n",
        "```\n",
        "\n",
        "```text\n",
        "tierstore --> tierstore_list\n",
        "```\n",
    );
    assert_eq!(unknown_commands(&page(alike), &verbs), Vec::<String>::new());
}
