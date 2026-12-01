//! The doc text of the code made into the site's Markdown, and the refusals of a page the site's
//! renderer would refuse.

use super::{blocks, first_paragraph, first_sentence, mermaid, one_line, text, validate};

/// Asserts that the lines of a paragraph are one line, and that every kind of link is its label:
/// an intra-doc link, an https link, a code span in brackets and a reference link.
#[test]
fn a_paragraph_is_one_line_and_links_are_their_labels() {
    let doc = "A [`x`](super::x) and [y](https://example.com) and [`z`] and [w][r].\nNext line.";
    assert_eq!(blocks(doc), ["A `x` and y and `z` and w. Next line."]);
}

/// Asserts that brackets that start no link are kept, as is a code span that holds brackets, and
/// that a link after an unclosed bracket is still its label.
#[test]
fn brackets_that_are_no_link_are_kept() {
    let doc = "keep [b], `[[interface]]`, [`d` e, [a [c](t) and [open";
    assert_eq!(
        blocks(doc),
        ["keep [b], `[[interface]]`, [`d` e, [a c and [open"]
    );
    // Brackets inside a code span of the label; a label that is a code span with more after it;
    // an empty label; a label that is plain words.
    assert_eq!(
        blocks("[`a[b]`](t), [`x` y] z, [] e, [ab] f"),
        ["`a[b]`, [`x` y] z, [] e, [ab] f"]
    );
}

/// Asserts that list items are one line each, with their continuation and lazy lines joined, and
/// that `*` and `+` become `-` while a number is kept.
#[test]
fn list_items_are_one_line_each() {
    let doc = "Intro:\n- one\n  continued\n* two\n3. three\n+ four\nlazy";
    assert_eq!(
        blocks(doc),
        ["Intro:", "- one continued\n- two\n3. three\n- four lazy"]
    );
}

/// Asserts that a fence is kept as it is, dedented to its opening line, that an unnamed one is
/// `rust` and that a named one keeps its first name; and that a fence left open ends with the doc.
#[test]
fn fences_are_kept_dedented() {
    let doc = "Text\n   ```\n   let a = [b](c);\n     b\n   ```\n```text,ignore\nx\n```";
    assert_eq!(
        blocks(doc),
        [
            "Text",
            "```rust\nlet a = [b](c);\n  b\n```",
            "```text\nx\n```"
        ]
    );
    assert_eq!(blocks("```\nopen"), ["```rust\nopen\n```"]);
    assert_eq!(
        blocks("  ```\n\u{a0}\u{a0}x\ny\n  ```"),
        ["```rust\nx\ny\n```"]
    );
}

/// Asserts that a table of a doc comment is kept in a text fence, and the text after it is a
/// paragraph of its own.
#[test]
fn a_table_is_kept_in_a_text_fence() {
    let doc = "| a | b |\n|---|---|\n| 1 | 2 |\nafter";
    assert_eq!(
        blocks(doc),
        ["```text\n| a | b |\n|---|---|\n| 1 | 2 |\n```", "after"]
    );
    // A table that ends the doc.
    assert_eq!(blocks("| a |\n| 1 |"), ["```text\n| a |\n| 1 |\n```"]);
}

/// Asserts that a heading of a doc comment is a bold paragraph, or a plain one when it holds a
/// code span; that a `#` with no space after it is text; and that a quote is a paragraph.
#[test]
fn headings_and_quotes_are_paragraphs() {
    let doc = "# Errors\nWhen.\n## `x` y\n#hash\n\n> quoted\n> more";
    assert_eq!(
        blocks(doc),
        ["**Errors**", "When.", "`x` y", "#hash", "quoted more"]
    );
}

/// Asserts that the blocks of a doc are separated by blank lines.
#[test]
fn text_separates_blocks_with_a_blank_line() {
    assert_eq!(text("One\n\nTwo\n- a"), "One\n\nTwo\n\n- a");
    assert_eq!(text(""), "");
}

/// Asserts that the first paragraph is the first block that is no fence, a list made one line,
/// and empty for a doc that has none.
#[test]
fn the_first_paragraph_passes_over_fences() {
    assert_eq!(first_paragraph("```\nx\n```\nPara one\n\nTwo"), "Para one");
    assert_eq!(first_paragraph("- a\n- b"), "- a - b");
    assert_eq!(first_paragraph(""), "");
    assert_eq!(first_paragraph("```\nonly\n```"), "");
}

/// Asserts that the first sentence ends at a full stop outside code spans that ends the text or
/// is followed by a space, and is the whole paragraph without one.
#[test]
fn the_first_sentence_ends_at_a_full_stop() {
    assert_eq!(
        first_sentence("Opens `a. b` file. Then more."),
        "Opens `a. b` file."
    );
    assert_eq!(
        first_sentence("Version 1.2 is here. x"),
        "Version 1.2 is here."
    );
    assert_eq!(first_sentence("Ends with a stop."), "Ends with a stop.");
    assert_eq!(first_sentence("No stop here"), "No stop here");
}

/// Asserts that words a diagram can hold pass, and that each character Mermaid reads as markup is
/// refused with a message naming it.
#[test]
fn a_diagram_refuses_words_it_reads_as_markup() {
    assert_eq!(
        mermaid("w", "GET /{bucket}/{key}: a").expect("fits"),
        "GET /{bucket}/{key}: a"
    );
    for bad in ["a;b", "a#b", "a\nb", "a\"b", "a<b", "a>b"] {
        assert!(mermaid("w", bad).is_err(), "{bad:?}");
    }
    assert_eq!(
        mermaid("w", "a;b").expect_err("refused").to_string(),
        "w cannot be written as the site's Markdown: `;` in the words of a diagram: a;b"
    );
}

/// The message of `validate` for `page`, which it refuses.
fn refusal(page: &str) -> String {
    validate("p.md", page).expect_err("refused").to_string()
}

/// Asserts that a page of the subset passes, fences holding what is refused outside them.
#[test]
fn a_page_of_the_subset_passes() {
    let page = "# T\n\n> note\n\n## S\n\n### I\n\ntext `a](b` and **bold**\n\n- a\n1. b\n\n```text\n  indented\n| table\n#### deep\n```\n";
    validate("p.md", page).expect("valid");
}

/// Asserts that each thing the renderer refuses or misreads is refused, with the line it is on.
#[test]
fn what_the_renderer_refuses_is_refused() {
    let says = |line: usize, why: &str| {
        format!("p.md, line {line} cannot be written as the site's Markdown: {why}")
    };
    assert_eq!(refusal("# T\n  indented"), says(2, "an indented line"));
    assert_eq!(refusal("# T\n| a |"), says(2, "a table"));
    assert_eq!(
        refusal("# T\n#### deep"),
        says(2, "a heading deeper than ###")
    );
    assert_eq!(refusal("# T\nsee [a](b)"), says(2, "a link"));
    for bold in ["**open `x` close**", "**a*b**", "a **** b"] {
        assert_eq!(
            refusal(&format!("# T\n{bold}")),
            says(2, "bold the renderer does not read"),
            "{bold}"
        );
    }
    assert_eq!(
        refusal("# T\n```\nx"),
        says(3, "a fence that is not closed")
    );
    assert_eq!(refusal("# T\n# U"), says(1, "not one # title"));
    assert_eq!(refusal("no title"), says(1, "not one # title"));
}

/// Asserts that a doc of several blocks is one line for a list item, its white space made single,
/// and that a doc with a fence is refused, which a line cannot hold.
#[test]
fn one_line_joins_blocks_and_refuses_a_fence() {
    assert_eq!(
        one_line("w", "First,  with\n\n- a list").expect("fits"),
        "First, with - a list"
    );
    assert_eq!(
        one_line("w", "Text\n```\nx\n```")
            .expect_err("refused")
            .to_string(),
        "w cannot be written as the site's Markdown: a fence in text that is one item of a list"
    );
}
