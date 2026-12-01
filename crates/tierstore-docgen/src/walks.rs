//! A page of paths through the code, each a Mermaid sequence diagram and the list of its steps.
//! A step reached by a call is drawn from the latest earlier step whose function calls it (and
//! one that none calls is an error); a step reached otherwise is drawn dashed with the words of
//! the selection.

use crate::markdown::{first_sentence, mermaid};
use crate::source::{Facts, Sources};
use crate::spec::{How, Walk, WalkPage};
use crate::{Error, Page};

/// The page of `walks`.
///
/// # Errors
/// A function of a step the file does not have, or that has no doc comment; a step reached by a
/// call that no earlier step makes; words a diagram cannot hold.
pub(crate) fn page(walks: &WalkPage, sources: &mut Sources<'_>) -> Result<Page, Error> {
    let mut out = super::header(
        walks.title,
        "the functions of the paths that `crates/tierstore-docgen/src/spec.rs` names, the calls \
         in their bodies and their doc comments",
    );
    out.push_str(walks.about);
    out.push('\n');
    for walk in walks.walks {
        section(&mut out, walk, sources)?;
    }
    Ok(Page {
        name: format!("{}.md", walks.page),
        text: out,
    })
}

/// A step, once its function is read.
struct Read {
    /// The function, as the selection names it.
    function: &'static str,
    /// The participant it is drawn in.
    actor: String,
    /// The function's facts.
    facts: Facts,
}

/// The section of `walk`: its diagram, then its steps.
fn section(out: &mut String, walk: &Walk, sources: &mut Sources<'_>) -> Result<(), Error> {
    let mut read: Vec<Read> = Vec::new();
    let mut arrows = Vec::new();
    let mut list = Vec::new();
    for step in walk.steps {
        let facts = sources.function(step.file, step.function)?;
        let what = format!("{} in {}", step.function, step.file);
        if facts.docs.trim().is_empty() {
            return Err(Error::Undocumented { what });
        }
        let actor = step.actor.map_or_else(|| owner(step), ToOwned::to_owned);
        let short = step.function.rsplit("::").next().unwrap_or(step.function);
        let (from, label, line, how) = match step.how {
            How::Calls => {
                let caller = read
                    .iter()
                    .rev()
                    .find(|earlier| earlier.facts.calls.contains(short))
                    .ok_or_else(|| Error::NotCalled {
                        callee: step.function.to_owned(),
                        callers: names(&read),
                    })?;
                (
                    caller.actor.clone(),
                    short.to_owned(),
                    "->>",
                    format!("called by `{}`", caller.function),
                )
            }
            How::Then(words, from) => {
                let from = from
                    .map(ToOwned::to_owned)
                    .or_else(|| read.last().map(|last| last.actor.clone()))
                    .unwrap_or_else(|| walk.starter.to_owned());
                (from, words.to_owned(), "-->>", words.to_owned())
            }
        };
        arrows.push((
            mermaid(&what, &from)?.to_owned(),
            line,
            mermaid(&what, &actor)?.to_owned(),
            mermaid(&what, &label)?.to_owned(),
        ));
        list.push(format!(
            "{}. `{}` in `{}` ({how}): {}",
            list.len() + 1,
            step.function,
            step.file,
            first_sentence(&facts.docs)
        ));
        read.push(Read {
            function: step.function,
            actor,
            facts,
        });
    }
    let mut participants: Vec<&str> = vec![walk.starter];
    for step in &read {
        if !participants.contains(&step.actor.as_str()) {
            participants.push(&step.actor);
        }
    }
    let alias = |actor: &str| {
        let at = participants.iter().position(|p| *p == actor).unwrap_or(0);
        format!("P{at}")
    };
    out.push_str(&format!(
        "\n## {}\n\n```mermaid\nsequenceDiagram\n",
        walk.title
    ));
    for (at, actor) in participants.iter().enumerate() {
        out.push_str(&format!("participant P{at} as {actor}\n"));
    }
    for (from, line, to, label) in &arrows {
        out.push_str(&format!("{}{line}{}: {label}\n", alias(from), alias(to)));
    }
    out.push_str("```\n\n");
    out.push_str(&list.join("\n"));
    out.push('\n');
    Ok(())
}

/// The participant of a step with no actor of its own: the type of its function, or the name of
/// its file for a free function.
fn owner(step: &crate::spec::Step) -> String {
    match step.function.rsplit_once("::") {
        Some((owner, _)) => owner.to_owned(),
        None => step
            .file
            .rsplit('/')
            .next()
            .unwrap_or(step.file)
            .trim_end_matches(".rs")
            .to_owned(),
    }
}

/// The functions of `read`, for an error.
fn names(read: &[Read]) -> String {
    let names: Vec<&str> = read.iter().map(|step| step.function).collect();
    if names.is_empty() {
        "the steps (there is none)".to_owned()
    } else {
        names.join(", ")
    }
}

#[cfg(test)]
#[path = "walks_tests.rs"]
mod tests;
