//! The page of the command line, made from commands and verbs written for the test, and from
//! those of `tierstore`.

use clap::builder::PossibleValue;
use clap::{Arg, ArgAction, Command};

use super::{hand_verb, page, section};
use crate::Repo;
use crate::source::Sources;
use crate::spec::HandVerb;
use crate::testing::{repo, root};

/// The section of `command`, or its error.
fn sectioned(command: &Command) -> String {
    let mut out = String::new();
    match section(&mut out, command, "tool") {
        Ok(()) => out,
        Err(why) => why.to_string(),
    }
}

/// A command with every kind of argument the page writes, and a subcommand.
fn tool() -> Command {
    Command::new("tool")
        .about("Does a thing.")
        .long_about("Does a thing.\n\nAt length, see [`x`](y).")
        .arg(
            Arg::new("flag")
                .long("flag")
                .action(ArgAction::SetTrue)
                .help("A switch."),
        )
        .arg(
            Arg::new("value")
                .long("value")
                .value_name("V")
                .required(true)
                .help("A value.")
                .long_help("A value, at length."),
        )
        .arg(
            Arg::new("pick")
                .long("pick")
                .default_value("a")
                .value_parser([
                    PossibleValue::new("a"),
                    PossibleValue::new("b"),
                    PossibleValue::new("secret").hide(true),
                ])
                .help("A choice."),
        )
        .arg(
            Arg::new("short")
                .short('s')
                .action(ArgAction::SetTrue)
                .help("A short one."),
        )
        .arg(Arg::new("file").help("A file."))
        .arg(
            Arg::new("hidden")
                .long("hidden")
                .hide(true)
                .help("Not shown."),
        )
        .subcommand(
            Command::new("sub")
                .about("A part.")
                .arg(Arg::new("n").long("n").help("A number.")),
        )
}

/// Asserts the whole section: the about at length, the usage, each shown argument with how it is
/// written (a flag, a value, a short one, a positional one), whether it is needed, its default and
/// its values (a hidden value left out), its help, and the subcommand's section after it.
#[test]
fn a_section_lists_the_shown_arguments_and_the_subcommands() {
    assert_eq!(
        sectioned(&tool()),
        "\n## tool\n\nDoes a thing.\n\nAt length, see `x`.\n\n\
         ```text\nUsage: tool [OPTIONS] --value <V> [file] [COMMAND]\n```\n\
         \n### `--flag`\n\nA switch.\n\
         \n### `--value <V>`\n\nRequired.\n\nA value, at length.\n\
         \n### `--pick <PICK>`\n\nDefault `a`. One of `a`, `b`.\n\nA choice.\n\
         \n### `-s`\n\nA short one.\n\
         \n### `<file>`\n\nA file.\n\
         \n## tool sub\n\nA part.\n\n\
         ```text\nUsage: tool sub [OPTIONS]\n```\n\
         \n### `--n <N>`\n\nA number.\n"
    );
}

/// Asserts that a command without an about, and an argument without help (a hidden one too),
/// are refused, naming them.
#[test]
fn what_has_no_help_is_refused() {
    assert_eq!(
        sectioned(&Command::new("tool")),
        "the command tool has no documentation: document it in the code, and the page takes it"
    );
    for arg in [
        Arg::new("bare").long("bare"),
        Arg::new("bare").long("bare").hide(true),
    ] {
        assert_eq!(
            sectioned(&Command::new("tool").about("A.").arg(arg)),
            "the argument bare of tool has no documentation: document it in the code, and the \
             page takes it"
        );
    }
}

/// The text of the section of `verb` over a repository holding `file` at `path`, or its error.
fn verb_section(verb: &HandVerb, path: &str, file: &str) -> String {
    let (_dir, repo) = repo("docgen-verb", &[(path, file)]);
    let mut sources = Sources::new(&repo);
    let mut out = String::new();
    match hand_verb(&mut out, verb, &mut sources) {
        Ok(()) => out,
        Err(why) => why.to_string(),
    }
}

/// The steps of the update hook as an enum, each documented.
const STEPS: &str = "//! The hook.\n\
    pub enum Step {\n\
    /// One.\nPrepare,\n/// Two.\nCutover,\n/// Three.\nVerify,\n/// Four.\nRollback,\n\
    /// Five.\nCleanup,\n/// Six.\nUninstall,\n/// Seven.\nRestore,\n}\n";

/// Asserts that a verb read by hand is its module's doc comment and, when it has steps, each step
/// by the word the binary reads with its doc.
#[test]
fn a_verb_read_by_hand_is_its_docs_and_its_steps() {
    let hook = HandVerb {
        verb: "hook",
        file: "h.rs",
        steps: Some("Step"),
    };
    assert_eq!(
        verb_section(&hook, "h.rs", STEPS),
        "\n## tierstore hook\n\nThe hook.\n\n### Steps\n\n\
         - `prepare`: One.\n- `cutover`: Two.\n- `verify`: Three.\n- `rollback`: Four.\n\
         - `cleanup`: Five.\n- `uninstall`: Six.\n- `restore`: Seven.\n"
    );
    let plain = HandVerb {
        steps: None,
        ..hook
    };
    assert_eq!(
        verb_section(&plain, "h.rs", "//! Gone.\n"),
        "\n## tierstore hook\n\nGone.\n"
    );
}

/// Asserts that a verb without a doc comment, a step without one and a step the binary does not
/// read are refused, naming them.
#[test]
fn a_verb_or_step_that_is_not_documented_or_read_is_refused() {
    let hook = HandVerb {
        verb: "hook",
        file: "h.rs",
        steps: Some("Step"),
    };
    assert_eq!(
        verb_section(&hook, "h.rs", "pub enum Step {}\n"),
        "the verb hook (h.rs) has no documentation: document it in the code, and the page takes it"
    );
    assert_eq!(
        verb_section(&hook, "h.rs", "//! The hook.\npub enum Step { Prepare }\n"),
        "the step Prepare of h.rs has no documentation: document it in the code, and the page \
         takes it"
    );
    assert_eq!(
        verb_section(
            &hook,
            "h.rs",
            "//! The hook.\npub enum Step {\n/// ```\n/// x\n/// ```\nPrepare }\n"
        ),
        "the step Prepare of h.rs cannot be written as the site's Markdown: a fence in text that \
         is one item of a list"
    );
    assert_eq!(
        verb_section(
            &hook,
            "h.rs",
            "//! The hook.\npub enum Step {\n/// X.\nBogus }\n"
        ),
        "h.rs has no step named bogus, as the variant Bogus is: the selection in \
         crates/tierstore-docgen/src/spec.rs names it"
    );
}

/// Asserts that the page of `tierstore`'s own command line holds the start, every verb clap
/// parses and every verb read by hand, and that a command without a bin name is named by its name.
#[test]
fn the_page_of_tierstore_holds_every_verb() {
    let repo = Repo::new(&root());
    let mut sources = Sources::new(&repo);
    let made = page(&tierstore::server::cli::commands(), &mut sources).expect("made");
    assert_eq!(made.name, "cli.md");
    for heading in [
        "\n## tierstore\n",
        "\n## tierstore format-epoch\n",
        "\n## tierstore entries ls\n",
        "\n## tierstore gc legacy\n",
        "\n## tierstore attachments\n",
        "\n## tierstore update-hook\n",
        "\n## tierstore config-hook\n",
        "\n## tierstore fs\n",
        "\n### `--config <PATH>`\n",
    ] {
        assert!(made.text.contains(heading), "{heading}");
    }
    assert!(!made.text.contains("\n### `--check-config`\n"));
    let unnamed = page(&[Command::new("bare").about("A.")], &mut sources).expect("made");
    assert!(unnamed.text.contains("\n## bare\n"));
}
