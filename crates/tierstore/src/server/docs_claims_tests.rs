//! The pages that describe the code itself (the path of a request, the hand-over, the S3 front,
//! the mount provider service) held to the code: what they name must be built.
//!
//! In those pages a span is a claim when it has one of these shapes, outside a `Not in a release
//! yet` section:
//!
//! - a path from the repository's root with a `/` and an extension (`crates/tierstore/src/dir.rs`):
//!   the file must be in the repository;
//! - a function, its name and `()`, after its type or module where it has one (`Server::dispatch()`,
//!   `cutover()`): a source file named on the same line must define it (`fn name(` or `fn name<`),
//!   and an `impl` or `trait` line of that file must name its type;
//! - a declaration of the mount provider's protocol (`rpc Prepare(PrepareRequest) returns
//!   (PrepareResponse)`, `message Source`, `string agent = 1`, `MOUNT_MODE_READ_ONLY = 1`): the
//!   protocol file must have it; and a page that names the protocol file names every declaration
//!   of it;
//! - an item of the list under a heading `Query parameters`: the S3 front must understand the
//!   parameter (its list `SUPPORTED`), and the list must have every parameter the front
//!   understands.
//!
//! Every other span (a route, a header, a status, a word of the protocol) is prose. The keys,
//! flags, metrics, commands and links of these pages are held to the code with every other page's,
//! by the checks of `docs_tests.rs` and `docs_commands.rs`.

use std::path::{Path, PathBuf};

use super::{Doc, NOT_YET, parse, read_docs};

/// The pages whose claims are held to the code here.
const CLAIMED: &[&str] = &[
    "handover.md",
    "mount-provider.md",
    "request-paths.md",
    "s3-front.md",
];

/// The protocol file of the mount provider, from the repository's root.
const PROTO: &str = "crates/tierstore-trees-api/proto/tierstore/mount/v1/mount.proto";

/// The source file whose `SUPPORTED` lists the query parameters of the S3 front.
const QUERY_SOURCE: &str = "crates/tierstore/src/server/ops.rs";

/// The title of the section whose list items are query parameters.
const QUERY_SECTION: &str = "Query parameters";

/// The extensions of the files a page may name.
const EXTENSIONS: &[&str] = &[".md", ".proto", ".rs", ".toml"];

/// The words a protocol declaration starts with, and what follows its name in the file.
const PROTO_DECLS: &[(&str, &str)] = &[
    ("enum ", " {"),
    ("message ", " {"),
    ("rpc ", ";"),
    ("service ", " {"),
];

/// What the checks of one page found, and how much they looked at.
#[derive(Debug, Default)]
struct Report {
    problems: Vec<String>,
    paths: usize,
    functions: usize,
    declarations: usize,
    parameters: usize,
}

/// The root of the repository.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The text of `rel`, a file of the repository.
fn read(root: &Path, rel: &str) -> String {
    std::fs::read_to_string(root.join(rel)).expect("a file of the repository the pages cite")
}

/// The spans of a line of prose.
fn spans(line: &str) -> impl Iterator<Item = &str> {
    line.split('`').skip(1).step_by(2)
}

fn is_path(span: &str) -> bool {
    !span.contains(' ') && span.contains('/') && EXTENSIONS.iter().any(|e| span.ends_with(e))
}

fn is_ident(word: &str, first: impl Fn(char) -> bool) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(first) && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The type or module and the name of a function span (`Server::dispatch()`, `cutover()`).
fn function_of(span: &str) -> Option<(Option<&str>, &str)> {
    let path = span.strip_suffix("()")?;
    let (owner, name) = path
        .rsplit_once("::")
        .map_or((None, path), |(owner, name)| (Some(owner), name));
    let lower = |c: char| c.is_ascii_lowercase() || c == '_';
    let named = is_ident(name, lower) && !name.contains(|c: char| c.is_ascii_uppercase());
    let owned = owner.is_none_or(|o| is_ident(o, |c| c.is_ascii_alphabetic()));
    (named && owned).then_some((owner, name))
}

/// The text the protocol file has for a declaration span, or `None` when the span is not one.
fn declaration_of(span: &str) -> Option<String> {
    if let Some((_, end)) = PROTO_DECLS.iter().find(|(word, _)| span.starts_with(word)) {
        return Some(format!("{span}{end}"));
    }
    let (decl, number) = span.rsplit_once(" = ")?;
    let numbered = !number.is_empty() && number.chars().all(|c| c.is_ascii_digit());
    let words = decl
        .split(' ')
        .all(|w| is_ident(w, |c| c.is_ascii_alphabetic()));
    (numbered && words).then(|| format!("{span};"))
}

/// Whether `word` is in `line` with no letter, digit or `_` on either side.
fn has_word(line: &str, word: &str) -> bool {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    line.match_indices(word).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + word.len()..].chars().next();
        !before.is_some_and(ident) && !after.is_some_and(ident)
    })
}

/// Whether `source` defines the function `name`, in an `impl` or `trait` of `owner` if it has one.
fn defines(source: &str, owner: Option<&str>, name: &str) -> bool {
    let has_fn = [format!("fn {name}("), format!("fn {name}<")]
        .iter()
        .any(|f| source.contains(f.as_str()));
    let owned = owner.is_none_or(|owner| {
        source.lines().any(|line| {
            let line = line.trim_start();
            let declares = line.starts_with("impl") || line.contains("trait ");
            declares && has_word(line, owner)
        })
    });
    has_fn && owned
}

/// The declarations of the protocol file a page must name: its service, calls, messages, enums,
/// fields and values, as the file writes them less the `;` or ` {` that ends them.
fn declarations(proto: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in proto
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//"))
    {
        let decl = PROTO_DECLS
            .iter()
            .find(|(word, _)| line.starts_with(word))
            .map(|_| {
                line.split(" {")
                    .next()
                    .unwrap_or(line)
                    .trim_end_matches(';')
            })
            .or_else(|| line.strip_suffix(';'));
        if let Some(decl) = decl.filter(|d| declaration_of(d).is_some()) {
            out.push(decl.to_owned());
        }
    }
    out
}

/// The query parameters the S3 front understands: the strings of `SUPPORTED`.
fn supported(source: &str) -> Vec<String> {
    let list = source
        .split_once("const SUPPORTED")
        .and_then(|(_, rest)| rest.split_once("];"))
        .map_or("", |(list, _)| list);
    list.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// Every claim of `doc` that the repository at `root` does not hold, each naming the page and the
/// line, with how many claims were checked.
fn claims(doc: &Doc, root: &Path) -> Report {
    let name = &doc.name;
    let mut report = Report::default();
    let proto = read(root, PROTO);
    let supported = supported(&read(root, QUERY_SOURCE));
    let mut named = Vec::new();
    let mut listed = Vec::new();
    let mut section = "";
    let parsed = parse(&doc.text);
    for (line, text) in &parsed.prose {
        let at = format!("{name}:{line}");
        if text.starts_with('#') {
            section = text.trim_start_matches('#').trim();
            continue;
        }
        let paths: Vec<&str> = spans(text).filter(|s| is_path(s)).collect();
        for path in &paths {
            report.paths += 1;
            if !root.join(path).is_file() {
                report
                    .problems
                    .push(format!("{at}: the file {path} is not in the repository"));
            }
        }
        let sources: Vec<String> = paths
            .iter()
            .filter(|p| p.ends_with(".rs") && root.join(p).is_file())
            .map(|p| read(root, p))
            .collect();
        for span in spans(text) {
            if let Some((owner, function)) = function_of(span) {
                report.functions += 1;
                if paths.is_empty() {
                    report
                        .problems
                        .push(format!("{at}: {span} names no file on its line"));
                } else if !sources.iter().any(|s| defines(s, owner, function)) {
                    let files = paths.join(", ");
                    report
                        .problems
                        .push(format!("{at}: {span} is not a function of {files}"));
                }
            } else if let Some(want) = declaration_of(span) {
                report.declarations += 1;
                named.push(span.to_owned());
                if !proto.lines().any(|l| l.trim().starts_with(&want)) {
                    report
                        .problems
                        .push(format!("{at}: {span} is not in {PROTO}"));
                }
            }
        }
        if section == QUERY_SECTION
            && let Some(item) = text.strip_prefix("- `").and_then(|t| t.strip_suffix('`'))
        {
            report.parameters += 1;
            listed.push(item.to_owned());
            if !supported.iter().any(|s| s == item) {
                report.problems.push(format!(
                    "{at}: the query parameter {item} is not one the front understands"
                ));
            }
        }
    }
    if doc.text.contains(&format!("`{PROTO}`")) {
        for decl in declarations(&proto).iter().filter(|d| !named.contains(d)) {
            report
                .problems
                .push(format!("{name}: {decl} of {PROTO} is named by no line"));
        }
    }
    if !listed.is_empty() {
        for parameter in supported.iter().filter(|p| !listed.contains(p)) {
            report.problems.push(format!(
                "{name}: the query parameter {parameter} of the front is not listed"
            ));
        }
    }
    report
}

/// The page `name` of `docs/`, with its text changed by `change`.
fn page_with(name: &str, change: impl FnOnce(&str) -> String) -> Doc {
    let docs = read_docs();
    let doc = docs
        .into_iter()
        .find(|d| d.name == name)
        .expect("the page is in docs/");
    Doc {
        name: doc.name,
        text: change(&doc.text),
    }
}

/// The page `name` with the first `from` replaced by `to`; `from` must be in it.
fn replaced(name: &str, from: &str, to: &str) -> Doc {
    page_with(name, |text| {
        assert!(text.contains(from), "{name} has no {from:?}");
        text.replacen(from, to, 1)
    })
}

/// The number of the first line of `doc` that has `needle`.
fn line_of(doc: &Doc, needle: &str) -> usize {
    1 + doc
        .text
        .lines()
        .position(|l| l.contains(needle))
        .expect("the page has the text")
}

/// The problems of the page `name` as it is, which must hold at least `floor` functions.
fn clean(name: &str, floor: usize) -> Report {
    let report = claims(&page_with(name, str::to_owned), &root());
    assert_eq!(report.problems, Vec::<String>::new());
    assert!(report.functions >= floor, "{name}: {report:?}");
    report
}

/// Asserts that every claimed page is a page of `docs/`, so that none of them goes unchecked.
#[test]
fn every_claimed_page_is_a_page_of_the_guide() {
    let docs = read_docs();
    for name in CLAIMED {
        assert!(
            docs.iter().any(|d| d.name == *name),
            "{name} is not in docs/"
        );
    }
}

/// Asserts that every file and function the request-paths page names is in the source, and that a
/// function renamed, a type that does not have it and a file moved are found at their line.
/// Catches the page left behind when a function of the path of a GET or a PUT is renamed.
#[test]
fn claims_request_paths_page_names_real_symbols() {
    let report = clean("request-paths.md", 20);
    assert!(report.paths >= 20, "{report:?}");
    let renamed = replaced(
        "request-paths.md",
        "`Inner::land_marked()`",
        "`Inner::land_marked_v2()`",
    );
    let line = line_of(&renamed, "land_marked_v2");
    assert_eq!(
        claims(&renamed, &root()).problems,
        [format!(
            "request-paths.md:{line}: Inner::land_marked_v2() is not a function of \
             crates/tierstore/src/tiered/marked_put.rs"
        )]
    );
    let other_type = replaced(
        "request-paths.md",
        "`Proxy::open_read()`",
        "`Prox::open_read()`",
    );
    let line = line_of(&other_type, "Prox::");
    assert_eq!(
        claims(&other_type, &root()).problems,
        [format!(
            "request-paths.md:{line}: Prox::open_read() is not a function of \
             crates/tierstore/src/tiered.rs"
        )]
    );
    let moved = replaced(
        "request-paths.md",
        "`crates/tierstore/src/tiered/pause.rs`",
        "`crates/tierstore/src/tiered/paused.rs`",
    );
    let line = line_of(&moved, "paused.rs");
    assert_eq!(
        claims(&moved, &root()).problems,
        [
            format!(
                "request-paths.md:{line}: the file crates/tierstore/src/tiered/paused.rs is not \
                 in the repository"
            ),
            format!(
                "request-paths.md:{line}: Inner::route_write() is not a function of \
                 crates/tierstore/src/tiered/paused.rs"
            ),
        ]
    );
}

/// Asserts that every file and function the hand-over page names is in the source, and that a
/// step of the exchange renamed, or named in a file that does not define it, is found. Catches the page left behind when a step of the hand-over is renamed or moved.
#[test]
fn claims_handover_page_names_real_symbols() {
    let report = clean("handover.md", 15);
    assert!(report.paths >= 15, "{report:?}");
    let renamed = replaced("handover.md", "`take_as()`", "`take_with()`");
    let line = line_of(&renamed, "take_with");
    assert_eq!(
        claims(&renamed, &root()).problems,
        [format!(
            "handover.md:{line}: take_with() is not a function of \
             crates/tierstore/src/server/handoff/take.rs"
        )]
    );
    // `stopped_by` is in cli_serve.rs: named in offer.rs, which has no function of that name.
    let moved = replaced(
        "handover.md",
        "`stopped_by()` in `crates/tierstore/src/server/cli_serve.rs`",
        "`stopped_by()` in `crates/tierstore/src/server/handoff/offer.rs`",
    );
    let line = line_of(&moved, "`stopped_by()`");
    assert_eq!(
        claims(&moved, &root()).problems,
        [format!(
            "handover.md:{line}: stopped_by() is not a function of \
             crates/tierstore/src/server/handoff/offer.rs"
        )]
    );
}

/// Asserts that every handler and file the S3 front page names is in the source and that its list
/// of query parameters is the front's: a parameter the front does not understand and one it
/// understands that the list leaves out are found. Catches the page left behind when a handler is
/// renamed or a parameter is added to the front.
#[test]
fn claims_s3_front_page_names_real_symbols() {
    let report = clean("s3-front.md", 20);
    assert_eq!(
        report.parameters,
        supported(&read(&root(), QUERY_SOURCE)).len()
    );
    let renamed = replaced(
        "s3-front.md",
        "`Server::list_uploads()`",
        "`Server::uploads()`",
    );
    let line = line_of(&renamed, "`Server::uploads()`");
    assert_eq!(
        claims(&renamed, &root()).problems,
        [format!(
            "s3-front.md:{line}: Server::uploads() is not a function of \
             crates/tierstore/src/server/ops.rs"
        )]
    );
    let wrong = replaced("s3-front.md", "- `start-after`", "- `starts-after`");
    let line = line_of(&wrong, "starts-after");
    assert_eq!(
        claims(&wrong, &root()).problems,
        [
            format!(
                "s3-front.md:{line}: the query parameter starts-after is not one the front \
                 understands"
            ),
            "s3-front.md: the query parameter start-after of the front is not listed".to_owned(),
        ]
    );
}

/// Asserts that the mount provider page names every declaration of the protocol file, each as the
/// file has it: a field given another number is found, and so is the declaration it no longer
/// names. Catches the page left behind when the protocol grows or a field is renumbered.
#[test]
fn claims_mount_provider_page_names_real_symbols() {
    let report = claims(&page_with("mount-provider.md", str::to_owned), &root());
    assert_eq!(report.problems, Vec::<String>::new());
    let proto = declarations(&read(&root(), PROTO));
    assert!(proto.len() >= 30, "{proto:?}");
    assert!(report.declarations >= proto.len(), "{report:?}");
    let renumbered = replaced(
        "mount-provider.md",
        "`uint64 attempt = 4`",
        "`uint64 attempt = 5`",
    );
    let line = line_of(&renumbered, "attempt = 5");
    assert_eq!(
        claims(&renumbered, &root()).problems,
        [
            format!("mount-provider.md:{line}: uint64 attempt = 5 is not in {PROTO}"),
            format!("mount-provider.md: uint64 attempt = 4 of {PROTO} is named by no line"),
        ]
    );
}

/// Asserts the shapes a claim is read in, and what is not one: a function with no file on its
/// line, a file that is not there, a type the file has no `impl` of, a declaration the protocol
/// lacks, and nothing in a `Not in a release yet` section or in a span of another shape.
#[test]
fn claims_are_read_from_their_shapes() {
    let text = format!(
        concat!(
            "# A page\n",
            "\n",
            "`foo()` alone.\n",
            "`crates/none.rs` is not there.\n",
            "`Nobody::dispatch()` in `{ops}`.\n",
            "`message Nothing`, `bool nothing = 9`.\n",
            "\n",
            "`GET /{{bucket}}?uploads`, `/healthz`, `x-amz-checksum-*`, `--mount-provider NAME=SOCKET`,\n",
            "`Server::dispatch`, `Server::Dispatch()`, `a::b::c()`, `name = x`, `docs/`, `docs/a b.md`.\n",
            "\n",
            "## {not_yet}\n",
            "\n",
            "`Server::nothing()` in `crates/none.rs`.\n",
        ),
        ops = QUERY_SOURCE,
        not_yet = NOT_YET,
    );
    let doc = Doc {
        name: "page.md".to_owned(),
        text,
    };
    let report = claims(&doc, &root());
    assert_eq!(
        report.problems,
        [
            "page.md:3: foo() names no file on its line".to_owned(),
            "page.md:4: the file crates/none.rs is not in the repository".to_owned(),
            format!("page.md:5: Nobody::dispatch() is not a function of {QUERY_SOURCE}"),
            format!("page.md:6: message Nothing is not in {PROTO}"),
            format!("page.md:6: bool nothing = 9 is not in {PROTO}"),
        ]
    );
    assert_eq!(
        (report.paths, report.functions, report.declarations),
        (2, 2, 2)
    );
    assert_eq!(function_of("a::b::c()"), None);
    assert_eq!(function_of("Server::Dispatch()"), None);
    assert_eq!(
        function_of("Server::dispatch()"),
        Some((Some("Server"), "dispatch"))
    );
    assert_eq!(declaration_of("name = x"), None);
    assert_eq!(declaration_of("a b = "), None);
    assert!(has_word("impl Server {", "Server"));
    assert!(!has_word("impl Servers {", "Server"));
    assert!(!has_word("impl MyServer {", "Server"));
}
