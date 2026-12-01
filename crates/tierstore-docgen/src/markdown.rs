//! Documentation text of the code (doc comments, clap help, `.proto` comments) made into the
//! subset of Markdown the site reads (`crates/tierstore/site/tools/docs.ts`): headings to `###`,
//! paragraphs, lists of one line per item, fences, code spans and bold. Links are made their
//! labels (an intra-doc link names a Rust path, which is no page), a table of a doc comment is kept
//! as it is in a text fence, and [`validate`] refuses a page the renderer would refuse.

use crate::Error;

/// The Markdown blocks of `doc`, each to be separated from the next by a blank line: paragraphs
/// joined to one line, lists with each item on one line, fences as they are (dedented to their
/// opening line, an unnamed one named `rust`, as rustdoc reads it), headings of the doc as bold
/// paragraphs, quotes as paragraphs and tables in `text` fences.
pub(crate) fn blocks(doc: &str) -> Vec<String> {
    let lines: Vec<&str> = doc.lines().collect();
    let mut out = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut items: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i];
        let text = raw.trim();
        i += 1;
        if text.is_empty() {
            flush(&mut out, &mut para, &mut items);
            continue;
        }
        if let Some(info) = text.strip_prefix("```") {
            flush(&mut out, &mut para, &mut items);
            let indent = raw.chars().take_while(|c| c.is_whitespace()).count();
            let mut body = Vec::new();
            while i < lines.len() && !lines[i].trim_start().starts_with("```") {
                body.push(dedent(lines[i], indent));
                i += 1;
            }
            i += 1;
            out.push(fence(info, &body));
            continue;
        }
        if text.starts_with('|') {
            flush(&mut out, &mut para, &mut items);
            let mut table = vec![text.to_owned()];
            while i < lines.len() && lines[i].trim().starts_with('|') {
                table.push(lines[i].trim().to_owned());
                i += 1;
            }
            out.push(format!("```text\n{}\n```", table.join("\n")));
            continue;
        }
        if let Some(heading) = heading(text) {
            flush(&mut out, &mut para, &mut items);
            out.push(heading);
            continue;
        }
        if let Some(item) = item(text) {
            if !para.is_empty() {
                flush(&mut out, &mut para, &mut items);
            }
            items.push(item);
            continue;
        }
        let text = text.strip_prefix("> ").unwrap_or(text);
        match items.last_mut() {
            // A line after an item that is not an item goes on with it.
            Some(last) => {
                last.push(' ');
                last.push_str(text);
            }
            None => para.push(text.to_owned()),
        }
    }
    flush(&mut out, &mut para, &mut items);
    out.into_iter().map(|block| inline_block(&block)).collect()
}

/// `doc` as Markdown: its [`blocks`], separated by blank lines.
pub(crate) fn text(doc: &str) -> String {
    blocks(doc).join("\n\n")
}

/// The first paragraph of `doc` on one line, or of its first list; empty for a doc that has
/// neither before its first fence.
pub(crate) fn first_paragraph(doc: &str) -> String {
    blocks(doc)
        .into_iter()
        .find(|block| !block.starts_with("```"))
        .map(|block| block.replace('\n', " "))
        .unwrap_or_default()
}

/// The first sentence of [`first_paragraph`]: up to the first full stop outside a code span that
/// ends the text or is followed by a space.
pub(crate) fn first_sentence(doc: &str) -> String {
    let para = first_paragraph(doc);
    let mut code = false;
    for (at, c) in para.char_indices() {
        match c {
            '`' => code = !code,
            '.' if !code => {
                let rest = &para[at + 1..];
                if rest.is_empty() || rest.starts_with(' ') {
                    return para[..=at].to_owned();
                }
            }
            _ => {}
        }
    }
    para
}

/// `doc` as Markdown on one line, for a list item: its blocks joined, white space made single.
///
/// # Errors
/// [`Error::Markup`] naming `what` when `doc` holds a fence, which a line cannot hold.
pub(crate) fn one_line(what: &str, doc: &str) -> Result<String, Error> {
    let blocks = blocks(doc);
    if blocks.iter().any(|block| block.starts_with("```")) {
        return Err(Error::Markup {
            what: what.to_owned(),
            why: "a fence in text that is one item of a list".to_owned(),
        });
    }
    Ok(blocks
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "))
}

/// Whether the bold of `plain` (text outside code spans) is what the renderer reads: pairs of `**`
/// around text that holds no `*`.
fn bold_is_read(plain: &str) -> bool {
    let mut rest = plain;
    while let Some(open) = rest.find("**") {
        let after = &rest[open + 2..];
        let Some(close) = after.find("**") else {
            return false;
        };
        if close == 0 || after[..close].contains('*') {
            return false;
        }
        rest = &after[close + 2..];
    }
    true
}

/// `text` as the words of a Mermaid diagram (a participant or a message), which may not hold a
/// character Mermaid reads as markup.
pub(crate) fn mermaid<'a>(what: &str, text: &'a str) -> Result<&'a str, Error> {
    match text
        .chars()
        .find(|c| matches!(c, ';' | '#' | '\n' | '"' | '<' | '>'))
    {
        Some(c) => Err(Error::Markup {
            what: what.to_owned(),
            why: format!("`{c}` in the words of a diagram: {text}"),
        }),
        None => Ok(text),
    }
}

/// Refuses a page the site's renderer would refuse or misread: other than one `#` title, a
/// heading deeper than `###`, an indented line or a table outside a fence, a fence not closed, and
/// outside code spans a link or a `**` that is not one of a pair around text without a `*`.
pub(crate) fn validate(name: &str, page: &str) -> Result<(), Error> {
    let refused = |line: usize, why: &str| Error::Markup {
        what: format!("{name}, line {line}"),
        why: why.to_owned(),
    };
    let mut fenced = false;
    let mut titles = 0;
    for (at, line) in page.lines().enumerate() {
        let number = at + 1;
        if line.starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced || line.is_empty() {
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            return Err(refused(number, "an indented line"));
        }
        if line.starts_with('|') {
            return Err(refused(number, "a table"));
        }
        let hashes = line.len() - line.trim_start_matches('#').len();
        if hashes > 3 {
            return Err(refused(number, "a heading deeper than ###"));
        }
        if line.starts_with("# ") {
            titles += 1;
        }
        for (part, plain) in line.split('`').enumerate() {
            if part % 2 == 1 {
                continue;
            }
            if plain.contains("](") {
                return Err(refused(number, "a link"));
            }
            if !bold_is_read(plain) {
                return Err(refused(number, "bold the renderer does not read"));
            }
        }
    }
    if fenced {
        return Err(refused(page.lines().count(), "a fence that is not closed"));
    }
    if titles != 1 {
        return Err(refused(1, "not one # title"));
    }
    Ok(())
}

/// Ends the paragraph or the list being read, as a block of `out`.
fn flush(out: &mut Vec<String>, para: &mut Vec<String>, items: &mut Vec<String>) {
    if !para.is_empty() {
        out.push(para.join(" "));
        para.clear();
    }
    if !items.is_empty() {
        out.push(items.join("\n"));
        items.clear();
    }
}

/// `line` without the white space of its first `indent` characters.
fn dedent(line: &str, indent: usize) -> String {
    let mut rest = line;
    for _ in 0..indent {
        match rest.strip_prefix(char::is_whitespace) {
            Some(shorter) => rest = shorter,
            None => break,
        }
    }
    rest.to_owned()
}

/// A fence of `body` whose info string is `info`, `rust` for none (rustdoc's reading).
fn fence(info: &str, body: &[String]) -> String {
    let info = match info.trim().split(',').next().unwrap_or_default() {
        "" => "rust",
        info => info,
    };
    format!("```{info}\n{}\n```", body.join("\n"))
}

/// A heading of a doc comment (`# Errors`) as a paragraph in bold (or plain, when it holds a code
/// span, which bold cannot hold here).
fn heading(text: &str) -> Option<String> {
    // `text` is trimmed: a space after the hashes is there only when there are hashes.
    let title = text.trim_start_matches('#').strip_prefix(' ')?;
    Some(if title.contains('`') {
        title.to_owned()
    } else {
        format!("**{title}**")
    })
}

/// The text of a list item, with its marker (`- ` for `-`, `*` and `+`; `N. ` kept).
fn item(text: &str) -> Option<String> {
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = text.strip_prefix(marker) {
            return Some(format!("- {rest}"));
        }
    }
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let rest = text[digits..].strip_prefix(". ").filter(|_| digits > 0)?;
    Some(format!("{}. {rest}", &text[..digits]))
}

/// [`inline`] of each line of `block`, but of a fence, which is kept as it is.
fn inline_block(block: &str) -> String {
    if block.starts_with("```") {
        return block.to_owned();
    }
    block.lines().map(inline).collect::<Vec<_>>().join("\n")
}

/// `text` with each link made its label: `[label](target)`, `[label][name]`, and `[label]` whose
/// label is a code span (an intra-doc link). Code spans are kept as they are.
fn inline(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut code = false;
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        if c == '`' {
            code = !code;
        } else if c == '['
            && !code
            && let Some((label, next)) = link_at(&chars, at)
        {
            out.push_str(&label);
            at = next;
            continue;
        }
        out.push(c);
        at += 1;
    }
    out
}

/// At the `[` of `chars[start]`, outside a code span: the label of the link that starts there and
/// where the text after it goes on, or `None` when it starts none.
fn link_at(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut code = false;
    let mut close = None;
    for (at, &c) in chars.iter().enumerate().skip(start + 1) {
        match c {
            '`' => code = !code,
            '[' if !code => return None,
            ']' if !code => {
                close = Some(at);
                break;
            }
            _ => {}
        }
    }
    let close = close?;
    let label: String = chars[start + 1..close].iter().collect();
    let after = close + 1;
    let end_of = |open: char, shut: char| {
        (chars.get(after) == Some(&open))
            .then(|| chars[after..].iter().position(|&c| c == shut))
            .flatten()
            .map(|end| (label.clone(), after + end + 1))
    };
    end_of('(', ')').or_else(|| end_of('[', ']')).or_else(|| {
        (label.len() > 1 && label.starts_with('`') && label.ends_with('`'))
            .then(|| (label.clone(), after))
    })
}

#[cfg(test)]
#[path = "markdown_tests.rs"]
mod tests;
