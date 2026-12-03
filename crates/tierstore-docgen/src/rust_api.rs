//! The page of the interface crates' public items: for each crate its crate-root doc comment, then
//! each public item of each public module (following `pub mod name;` to its file), with the first
//! paragraph of its doc comment and its public fields, variants or trait methods, and each name a
//! `pub use` re-exports, with the path it names.

use crate::markdown::{first_paragraph, first_sentence, text};
use crate::source::{PubItem, Sources};
use crate::{Error, Page};

/// The page of the crates `crates` (directory names under `crates/`).
///
/// # Errors
/// A file that cannot be read or parsed (a module's file included); a crate, item, field, variant
/// or method without a doc comment.
pub(crate) fn page(crates: &[&str], sources: &mut Sources<'_>) -> Result<Page, Error> {
    let mut out = super::header(
        "The interface crates",
        "the public items of the crates the parts of tierstore talk through, and their doc \
         comments",
    );
    out.push_str(
        "The public items of the crates that hold the interfaces between the parts of tierstore, \
         with the first paragraph of each one's documentation; `cargo doc` has the rest.\n",
    );
    for name in crates {
        let root = format!("crates/{name}/src/lib.rs");
        let docs = sources.get(&root)?.inner_docs();
        if docs.trim().is_empty() {
            return Err(Error::Undocumented {
                what: format!("the crate {name}"),
            });
        }
        out.push_str(&format!("\n## {name}\n\n{}\n", text(&docs)));
        module(&mut out, sources, &root, &node(name))?;
    }
    Ok(Page {
        name: "rust-api.md".to_owned(),
        text: out,
    })
}

/// The Rust name of the crate `name`.
fn node(name: &str) -> String {
    name.replace('-', "_")
}

/// The items of the module in `file`, whose path is `path`, then each of its public modules in
/// a file of its own: its section (its doc comment where it is declared, or the file's own), then
/// its items.
fn module(
    out: &mut String,
    sources: &mut Sources<'_>,
    file: &str,
    path: &str,
) -> Result<(), Error> {
    let items = sources.get(file)?.public_items();
    let mut outlined = Vec::new();
    for item in items {
        if item.kind == "mod" && item.outlined {
            outlined.push(item);
        } else {
            item_section(out, &item, path, file)?;
        }
    }
    for item in outlined {
        // A module's children are beside it when it is a `lib.rs` or a `mod.rs`, else in the
        // directory of its own name.
        let dir = file
            .strip_suffix("/lib.rs")
            .or_else(|| file.strip_suffix("/mod.rs"))
            .unwrap_or_else(|| file.trim_end_matches(".rs"));
        let flat = format!("{dir}/{}.rs", item.name);
        let nested = format!("{dir}/{}/mod.rs", item.name);
        let child = if sources.repo().has(&flat) {
            flat
        } else {
            nested
        };
        let docs = match item.docs.trim() {
            "" => sources.get(&child)?.inner_docs(),
            _ => item.docs,
        };
        let documented = PubItem { docs, ..item };
        item_section(out, &documented, path, file)?;
        module(
            out,
            sources,
            &child,
            &format!("{path}::{}", documented.name),
        )?;
    }
    Ok(())
}

/// The section of `item` of the module `path` (in `file`).
fn item_section(out: &mut String, item: &PubItem, path: &str, file: &str) -> Result<(), Error> {
    let full = format!("{path}::{}", item.name);
    // A re-export without a doc of its own is said to be one; its item is documented where it is.
    let summary = match (first_paragraph(&item.docs), &item.target) {
        (summary, Some(target)) if summary.is_empty() => format!("A re-export of `{target}`."),
        (summary, _) => summary,
    };
    if summary.is_empty() {
        return Err(Error::Undocumented {
            what: format!("{} {full} in {file}", item.kind),
        });
    }
    out.push_str(&format!("\n### {} `{full}`\n\n{summary}\n", item.kind));
    if !item.members.is_empty() {
        out.push('\n');
    }
    for (name, docs) in &item.members {
        let sentence = first_sentence(docs);
        if sentence.is_empty() {
            return Err(Error::Undocumented {
                what: format!("{full}::{name} in {file}"),
            });
        }
        out.push_str(&format!("- `{name}`: {sentence}\n"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "rust_api_tests.rs"]
mod tests;
