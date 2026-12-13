//! The links of the pages of the guide: each read from its page's directory, as GitHub and the
//! docs tools read it, names another page (with an anchor its headings make), a file of the crate
//! outside `docs/` (an example file the page shows), or an address on the web, which is not
//! checked here.

use super::{Doc, PENDING_PAGES, Parsed, docs_dir};

/// The path from `docs/` of `target`, a link of the page `page` (a path from `docs/`), read from
/// the page's directory as GitHub and the docs tools read it; `None` if it leaves `docs/`.
fn from_docs(page: &str, target: &str) -> Option<String> {
    let mut parts: Vec<&str> = page.split('/').collect();
    parts.pop();
    for part in target.split('/') {
        match part {
            ".." => {
                parts.pop()?;
            }
            "." => {}
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// A link of the page `name` at `line`: another page of the docs, with an anchor that its headings
/// make, a file of the crate outside `docs/` (an example file), which must be there, or an
/// address on the web (not checked here).
pub(super) fn link(
    name: &str,
    line: usize,
    target: &str,
    parsed: &[(&Doc, Parsed)],
    problems: &mut Vec<String>,
) {
    let at = format!("{name}:{line}");
    if target.contains("://") {
        return;
    }
    let (file, anchor) = target
        .split_once('#')
        .map_or((target, None), |(f, a)| (f, Some(a)));
    let Some(file) = from_docs(name, file) else {
        let page = docs_dir().join(name);
        if !page
            .parent()
            .expect("a page is in a directory")
            .join(file)
            .is_file()
        {
            problems.push(format!("{at}: the link {target} names no file"));
        }
        return;
    };
    let file = file.as_str();
    let Some((_, page)) = parsed.iter().find(|(doc, _)| doc.name == file) else {
        if !PENDING_PAGES.contains(&file) {
            problems.push(format!("{at}: the link {target} names no page of docs/"));
        }
        return;
    };
    if let Some(anchor) = anchor
        && !page.slugs.iter().any(|s| s == anchor)
    {
        problems.push(format!(
            "{at}: the link {target} names no heading of {file}"
        ));
    }
}
