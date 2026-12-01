//! The page of the command line: each command clap parses (the flags of a start, then each verb
//! and its subcommands) with its usage and its arguments' help, then the verbs the binary reads by
//! hand, from their modules' doc comments.

use clap::{Arg, Command};

use crate::markdown::{one_line, text};
use crate::source::Sources;
use crate::spec::{HAND_VERBS, HandVerb};
use crate::{Error, Page};

/// The page of `commands` (the start first, as `tierstore::server::cli::commands` gives them)
/// and of the verbs of [`HAND_VERBS`].
///
/// # Errors
/// [`Error::Undocumented`] for a command, subcommand or argument without help, or a hand verb or
/// step without a doc comment; what [`Sources`] says of a file it cannot read.
pub(crate) fn page(commands: &[Command], sources: &mut Sources<'_>) -> Result<Page, Error> {
    let mut out = super::header(
        "The command line",
        "the clap definitions of the `tierstore` binary (`tierstore::server::cli::commands`) and \
         the doc comments of the verbs it reads by hand",
    );
    out.push_str(
        "Each way to run `tierstore`, and each argument its `--help` shows, with that help.\n",
    );
    for command in commands {
        let name = command
            .get_bin_name()
            .unwrap_or_else(|| command.get_name())
            .to_owned();
        section(&mut out, command, &name)?;
    }
    for verb in HAND_VERBS {
        hand_verb(&mut out, verb, sources)?;
    }
    Ok(Page {
        name: "cli.md".to_owned(),
        text: out,
    })
}

/// The section of `command`, called `name` on the command line, then those of its subcommands.
fn section(out: &mut String, command: &Command, name: &str) -> Result<(), Error> {
    let about = command
        .get_long_about()
        .or_else(|| command.get_about())
        .map(ToString::to_string)
        .filter(|about| !about.trim().is_empty())
        .ok_or_else(|| Error::Undocumented {
            what: format!("the command {name}"),
        })?;
    let usage = command.clone().bin_name(name).render_usage().to_string();
    out.push_str(&format!(
        "\n## {name}\n\n{}\n\n```text\n{}\n```\n",
        text(&about),
        usage.trim_end()
    ));
    for arg in command.get_arguments() {
        let help = arg
            .get_long_help()
            .or_else(|| arg.get_help())
            .map(ToString::to_string)
            .filter(|help| !help.trim().is_empty())
            .ok_or_else(|| Error::Undocumented {
                what: format!("the argument {} of {name}", arg.get_id()),
            })?;
        if arg.is_hide_set() {
            continue;
        }
        out.push_str(&format!(
            "\n### {}\n\n{}{}\n",
            spelling(arg),
            facts(arg),
            text(&help)
        ));
    }
    for sub in command.get_subcommands() {
        section(out, sub, &format!("{name} {}", sub.get_name()))?;
    }
    Ok(())
}

/// How `arg` is written, as clap's help writes it: `--long <VALUE>`, `-s`, or `<name>` for a
/// positional one (its value named by its id as it is, where a flag's is in capitals).
fn spelling(arg: &Arg) -> String {
    let id = arg.get_id().as_str();
    let named = |default: String| {
        arg.get_value_names()
            .map(|names| names.iter().map(|n| format!("<{n}>")).collect::<Vec<_>>())
            .unwrap_or_else(|| vec![default])
            .join(" ")
    };
    let takes = arg.get_action().takes_values();
    let flag = match (arg.get_long(), arg.get_short()) {
        (Some(long), _) => format!("--{long}"),
        (None, Some(short)) => format!("-{short}"),
        (None, None) => return format!("`{}`", named(format!("<{id}>"))),
    };
    let values = named(format!("<{}>", id.to_ascii_uppercase()));
    if takes {
        format!("`{flag} {values}`")
    } else {
        format!("`{flag}`")
    }
}

/// What clap knows of `arg` besides its help, as a paragraph, or nothing: whether it is needed,
/// its default, and the values it takes.
fn facts(arg: &Arg) -> String {
    let mut facts = Vec::new();
    if arg.is_required_set() {
        facts.push("Required.".to_owned());
    }
    let defaults: Vec<String> = arg
        .get_default_values()
        .iter()
        .map(|value| format!("`{}`", value.to_string_lossy()))
        .collect();
    if !defaults.is_empty() {
        facts.push(format!("Default {}.", defaults.join(", ")));
    }
    let values: Vec<String> = arg
        .get_possible_values()
        .iter()
        .filter(|value| !value.is_hide_set())
        .map(|value| format!("`{}`", value.get_name()))
        .collect();
    if arg.get_action().takes_values() && !values.is_empty() {
        facts.push(format!("One of {}.", values.join(", ")));
    }
    if facts.is_empty() {
        String::new()
    } else {
        format!("{}\n\n", facts.join(" "))
    }
}

/// The section of a verb read by hand: its module's doc comment, and its steps.
fn hand_verb(out: &mut String, verb: &HandVerb, sources: &mut Sources<'_>) -> Result<(), Error> {
    let source = sources.get(verb.file)?;
    let docs = source.inner_docs();
    if docs.trim().is_empty() {
        return Err(Error::Undocumented {
            what: format!("the verb {} ({})", verb.verb, verb.file),
        });
    }
    out.push_str(&format!(
        "\n## tierstore {}\n\n{}\n",
        verb.verb,
        text(&docs)
    ));
    let Some(steps) = verb.steps else {
        return Ok(());
    };
    out.push_str("\n### Steps\n\n");
    let named: Vec<&str> = tierstore::server::update_hook::Step::ALL
        .iter()
        .map(|step| step.name())
        .collect();
    for (variant, docs) in source.variants(steps)? {
        let word = variant.to_ascii_lowercase();
        if docs.trim().is_empty() {
            return Err(Error::Undocumented {
                what: format!("the step {variant} of {}", verb.file),
            });
        }
        if !named.contains(&word.as_str()) {
            return Err(Error::Missing {
                what: format!("step named {word}, as the variant {variant} is"),
                path: verb.file.to_owned(),
            });
        }
        let line = one_line(&format!("the step {variant} of {}", verb.file), &docs)?;
        out.push_str(&format!("- `{word}`: {line}\n"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
