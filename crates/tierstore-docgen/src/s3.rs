//! The page of the S3 front: the operations `Server::dispatch` answers, each with the doc comment
//! of its handler, the steps it runs for every request, and the query parameters it reads.

use std::collections::BTreeSet;

use crate::markdown::{first_sentence, text};
use crate::source::Sources;
use crate::spec::{Front, server_file};
use crate::{Error, Page};

/// The type whose methods the handlers are.
const SERVER: &str = "Server";

/// The page of `front`.
///
/// # Errors
/// A handler or step the file does not have or that has no doc comment; a handler `dispatch` does
/// not call; a method `dispatch` calls on `self` that `front` does not place.
pub(crate) fn page(front: &Front, sources: &mut Sources<'_>) -> Result<Page, Error> {
    let dispatch = sources.function(front.file, front.dispatch)?;
    let documented = |what: String, docs: &str| {
        if docs.trim().is_empty() {
            Err(Error::Undocumented { what })
        } else {
            Ok(())
        }
    };
    documented(
        format!("{} in {}", front.dispatch, front.file),
        &dispatch.docs,
    )?;
    let mut placed = BTreeSet::new();
    let mut out = super::header(
        "The S3 front",
        &format!(
            "the handlers `{}` calls (`{}`) and their doc comments; the S3 names are those of \
             `crates/tierstore-docgen/src/spec.rs`",
            front.dispatch, front.file
        ),
    );
    out.push_str(&text(&dispatch.docs));
    out.push_str("\n\n## Operations\n");
    for op in front.operations {
        let file = server_file(op.file);
        let name = format!("{SERVER}::{}", op.handler);
        let handler = sources.function(&file, &name)?;
        documented(format!("{name} in {file}"), &handler.docs)?;
        if !dispatch.self_calls.contains(op.handler) {
            return Err(Error::NotCalled {
                callee: name,
                callers: front.dispatch.to_owned(),
            });
        }
        placed.insert(op.handler.to_owned());
        out.push_str(&format!(
            "\n### {}\n\n`{}`, answered by `{name}` (`{file}`).\n\n{}\n",
            op.name,
            op.request,
            text(&handler.docs)
        ));
    }
    out.push_str("\n## Steps of every request\n\n");
    for (name, file) in front.steps {
        let file = server_file(file);
        let step = sources.function(&file, name)?;
        documented(format!("{name} in {file}"), &step.docs)?;
        let method = name.trim_start_matches("Server::");
        if !dispatch.self_calls.contains(method) {
            return Err(Error::NotCalled {
                callee: (*name).to_owned(),
                callers: front.dispatch.to_owned(),
            });
        }
        placed.insert(method.to_owned());
        out.push_str(&format!(
            "- `{name}` (`{file}`): {}\n",
            first_sentence(&step.docs)
        ));
    }
    if let Some(unplaced) = dispatch.self_calls.difference(&placed).next() {
        return Err(Error::Unlisted {
            what: format!(
                "{} calls self.{unplaced}, which is neither an operation nor a step",
                front.dispatch
            ),
        });
    }
    let (docs, parameters) = sources.get(front.file)?.strings(front.parameters)?;
    documented(format!("{} in {}", front.parameters, front.file), &docs)?;
    out.push_str(&format!(
        "\n## Query parameters\n\n{}\n\n{}\n",
        text(&docs),
        parameters
            .iter()
            .map(|p| format!("- `{p}`"))
            .collect::<Vec<_>>()
            .join("\n")
    ));
    Ok(Page {
        name: "s3-front.md".to_owned(),
        text: out,
    })
}

#[cfg(test)]
#[path = "s3_tests.rs"]
mod tests;
