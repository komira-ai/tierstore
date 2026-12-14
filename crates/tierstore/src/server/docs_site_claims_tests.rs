//! What the pages say tierstore does and does not do, and the lines of the program they show, held
//! to the binary's source.
//!
//! The pages say that the per-node cache is a cache node (`[local_cache]` with `[cold_store]`),
//! that the only exporters of metrics are the files of [`EXPORTERS`] (the OCI front's, the cache's
//! and the tiers' counters), that the binary does not use `CachedStore`, which probe routes it
//! answers, the start line it prints, the type line and sample of `tierstore_build_info` and of
//! `tierstore_drain_late_requests_total`, and what the drain does to an answer and to an idle
//! connection (`Connection: close`, then a lingering close bounded by the header timeout).
//! `docs/operations.md` quotes the start line and the bodies of the probes. Each of those is
//! read from the source here, so that a change of the code that makes a page wrong fails and says
//! which page to update; and each page is read for the statement, so that the check of the code
//! is not about a statement no page makes any more.
//!
//! A literal in a `#[cfg(test)]` item or in a comment does not stand for what the program prints:
//! the checks of the start line, the metrics and the drain read the source through [`code_of`],
//! which leaves those out.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::said;

/// The files that export metrics, from `src/`, in the order of their paths. A file of the binary
/// that is not in the list and prints a type line (`# TYPE `) or a cache family
/// (`tierstore_cache_{`) is a new exporter the pages do not describe.
const EXPORTERS: &[&str] = &[
    "blocking.rs",
    "metrics.rs",
    "server/bounds.rs",
    "server/build_info.rs",
    "server/front_counts.rs",
    "server/handoff/sessions.rs",
    "server/heap.rs",
    "server/limits.rs",
    "server/local_cache/attaches.rs",
    "server/local_cache/commits.rs",
    "server/local_cache/descriptors.rs",
    "server/local_cache/extents/counts.rs",
    "server/local_cache/fs_bounds.rs",
    "server/local_cache/fs_holders.rs",
    "server/local_cache/index_bounds.rs",
    "server/local_cache/ingest_gauges.rs",
    "server/local_cache/large/entries_open.rs",
    "server/local_cache/large/stack.rs",
    "server/local_cache/large/wants_text.rs",
    "server/local_cache/list_refusals.rs",
    "server/local_cache/metrics.rs",
    "server/local_cache/opens.rs",
    "server/local_cache/outbox_metrics.rs",
    "server/local_cache/preparations.rs",
    "server/local_cache/prepare_times.rs",
    "server/local_cache/provider_unavailable.rs",
    "server/local_cache/requests.rs",
    "server/local_cache/runs.rs",
    "server/local_cache/served/holders.rs",
    "server/local_cache/starts.rs",
    "server/local_cache/tree_lists.rs",
    "server/local_cache/trees/budget.rs",
    "server/local_cache/upstream_answers.rs",
    "server/local_cache/upstream_connections.rs",
    "server/local_cache/upstream_times.rs",
    "server/metricz.rs",
    "server/mod.rs",
    "server/oci/bounds.rs",
    "server/oci/metrics.rs",
    "server/process.rs",
    "server/read_buffers.rs",
    "server/treefs/kernel_queue.rs",
];

/// The probe routes the pages describe, in order.
const ROUTES: &[&str] = &["/healthz", "/metricz", "/readyz", "/usagez"];

/// The pages that make the statements, from the crate's directory.
const PAGES: &[&str] = &[
    "docs/configuration.md",
    "docs/metrics.md",
    "docs/operations.md",
];

/// The source of the binary, by path from `src/`; the pages, by path from the crate.
type Files = BTreeMap<String, String>;

fn crate_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

/// Whether `name` is a file of tests, which the binary is not built from.
fn is_test_file(name: &str) -> bool {
    name.ends_with("_tests.rs") || name.ends_with("testing.rs")
}

/// The `.rs` files under `dir` that are not tests, by their path from `src/`.
fn walk(src: &Path, dir: &str, out: &mut Files) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(src.join(dir))
        .expect("a directory of src/")
        .map(|entry| entry.expect("a directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .expect("a name")
            .to_string_lossy()
            .into_owned();
        let rel = format!("{dir}/{name}");
        if path.is_dir() {
            walk(src, &rel, out);
        } else if name.ends_with(".rs") && !is_test_file(&name) {
            let text = std::fs::read_to_string(&path).expect("a readable source file");
            out.insert(rel, text);
        }
    }
}

/// The binary's own source: `main.rs`, the tiers' counters (`metrics.rs`) and the files of the
/// `server` module that are not tests.
fn binary_source() -> Files {
    let src = crate_dir().join("src");
    let mut files = Files::new();
    for name in ["main.rs", "metrics.rs"] {
        let text = std::fs::read_to_string(src.join(name)).expect("a file of src/");
        files.insert(name.to_owned(), text);
    }
    walk(&src, "server", &mut files);
    files
}

/// The pages of [`PAGES`].
fn pages() -> Files {
    PAGES
        .iter()
        .map(|name| {
            let text = std::fs::read_to_string(crate_dir().join(name)).expect("a page");
            ((*name).to_owned(), text)
        })
        .collect()
}

/// What the compiler reads of a Rust file: the text without `#[cfg(test)]` items (the attribute,
/// any attributes after it, and the item up to its closing brace or its `;`) and without comment
/// lines.
fn code_of(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<&str> = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        at += 1;
        if line.trim_start().starts_with("//") {
            continue;
        }
        if line.trim() != "#[cfg(test)]" {
            out.push(line);
            continue;
        }
        let mut depth: i64 = 0;
        let mut braced = false;
        while at < lines.len() {
            let item = lines[at];
            at += 1;
            if !braced && item.trim_start().starts_with("#[") {
                continue;
            }
            for c in item.chars() {
                if c == '{' {
                    depth += 1;
                    braced = true;
                } else if c == '}' {
                    depth -= 1;
                }
            }
            let ended = if braced {
                depth <= 0
            } else {
                item.trim_end().ends_with(';')
            };
            if ended {
                break;
            }
        }
    }
    out.join("\n")
}

/// Whether `c` can be part of a Rust identifier.
fn ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Whether `text` has `needle` with no identifier character just before it (when `before`) and
/// none just after it (when `after`).
fn bounded(text: &str, needle: &str, before: bool, after: bool) -> bool {
    text.match_indices(needle).any(|(at, _)| {
        let prev = text[..at].chars().next_back();
        let next = text[at + needle.len()..].chars().next();
        (!before || prev.is_none_or(|c| !ident(c))) && (!after || next.is_none_or(|c| !ident(c)))
    })
}

/// Whether `text` has the `parts` one after another with only white space, or none, between them.
fn has_parts(text: &str, parts: &[&str]) -> bool {
    let Some((first, rest)) = parts.split_first() else {
        return true;
    };
    text.match_indices(first).any(|(at, _)| {
        let mut tail = &text[at + first.len()..];
        rest.iter().all(|part| {
            tail = tail.trim_start();
            match tail.strip_prefix(part) {
                Some(after) => {
                    tail = after;
                    true
                }
                None => false,
            }
        })
    })
}

/// Whether a line of `text` is exactly `line`.
fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|l| l == line)
}

/// The routes of the arms `(true, "/route"` of `text`.
fn routes(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (at, open) in text.match_indices("(true, \"/") {
        let rest = &text[at + open.len()..];
        let len = rest
            .find(|c: char| !c.is_ascii_lowercase())
            .unwrap_or(rest.len());
        if len > 0 && rest[len..].starts_with('"') {
            found.insert(format!("/{}", &rest[..len]));
        }
    }
    found
}

/// Whether the block opened by `if self.drain.closes_answers() {` in `text` sets
/// `Connection: close` before its first `}`.
fn closes_while_draining(text: &str) -> bool {
    let open = "if self.drain.closes_answers() {";
    text.match_indices(open).any(|(at, _)| {
        let body = &text[at + open.len()..];
        let body = &body[..body.find('}').unwrap_or(body.len())];
        body.find("from_static(\"close\")")
            .is_some_and(|close| body[close..].contains("insert(CONNECTION"))
    })
}

/// What in the source no longer matches the pages. Each problem names the pages to change.
fn stale_claims(src: &Files) -> Vec<String> {
    let mut out = Vec::new();
    let text_of = |name: &str| src.get(name).map_or("", String::as_str);
    let config = text_of("server/config.rs");
    if !config.contains("cache-node shape") || !config.contains("[local_cache]") {
        out.push(
            "config.rs no longer reads a cache node ([local_cache] with [cold_store]): update \
             docs/configuration.md, docs/operations.md (\"A cache node\") and docs/index.md"
                .to_owned(),
        );
    }
    for (name, text) in src {
        let exports = text.contains("# TYPE ") || text.contains("tierstore_cache_{");
        if exports && !EXPORTERS.contains(&name.as_str()) {
            out.push(format!(
                "{name} exports metrics: the counters of the OCI front, the cache and the tiers \
                 (EXPORTERS) were the only ones; update docs/operations.md (\"Metrics\") and \
                 docs/metrics.md"
            ));
        }
        if bounded(text, "CachedStore", true, true) {
            out.push(format!(
                "{name} uses CachedStore: the binary has a cache now; update docs/operations.md \
                 (\"A cache node\"), docs/examples/cache-in-front-of-s3.md and docs/index.md"
            ));
        }
    }
    let found = routes(text_of("server/mod.rs"));
    let want: BTreeSet<String> = ROUTES.iter().map(|r| (*r).to_owned()).collect();
    if found != want {
        let found: Vec<&str> = found.iter().map(String::as_str).collect();
        out.push(format!(
            "the probe routes in server/mod.rs are {}, not {}: update docs/operations.md \
             (\"Probes\")",
            found.join(", "),
            ROUTES.join(", ")
        ));
    }
    let module = code_of(text_of("server/mod.rs"));
    let metricz = code_of(text_of("server/metricz.rs"));
    let cli = code_of(text_of("server/cli.rs"));
    let info = code_of(text_of("server/build_info.rs"));
    let drain = code_of(text_of("server/drain.rs"));
    let linger = code_of(text_of("server/linger.rs"));
    // The start line, as the program formats it: `tierstore {VERSION} listen=...`.
    if !cli.contains("format!(\"tierstore {VERSION} listen=") {
        out.push(
            "the start line \"tierstore <version> listen=<address>\" is no longer built by \
             format!(\"tierstore {VERSION} listen=... in server/cli.rs: update \
             docs/operations.md (\"Starting\")"
                .to_owned(),
        );
    }
    // The metric names the pages give, as /metricz prints them: the type line and the sample.
    let late = metricz.contains("# TYPE tierstore_drain_late_requests_total counter\\n")
        && metricz.contains("tierstore_drain_late_requests_total {");
    if !late {
        out.push(
            "server/metricz.rs no longer prints the type line and the sample of \
             tierstore_drain_late_requests_total: update docs/metrics.md"
                .to_owned(),
        );
    }
    let build = info.contains("# TYPE tierstore_build_info gauge\\n")
        && info.contains("tierstore_build_info{{version=");
    if !build {
        out.push(
            "server/build_info.rs no longer prints the type line and the sample of \
             tierstore_build_info: update docs/metrics.md"
                .to_owned(),
        );
    }
    // An answer says `Connection: close` when the drain says so, and the drain says so once it is
    // not ready.
    let not_ready = |name: &str| {
        let head = format!("pub(super) fn {name}(&self) -> bool {{");
        has_parts(&drain, &[&head, "!self.is_ready()", "}"])
    };
    if !not_ready("closes_answers") || !closes_while_draining(&module) {
        out.push(
            "server/mod.rs no longer sets Connection: close on an answer while not ready: update \
             docs/operations.md (the drain)"
                .to_owned(),
        );
    }
    // The lingering close is server/linger.rs, used by server/mod.rs; it begins when the drain
    // says so, once it is not ready; its bound is the drain's, which server/mod.rs makes from the
    // header timeout, and the lingering close sleeps for that bound.
    let lingers = has_line(&module, "mod linger;")
        && bounded(&module, "Lingering::new(", true, false)
        && has_line(&module, "mod drain;")
        && not_ready("lingers")
        && linger.contains("if this.drain.lingers() {");
    let bound_head = "fn linger_bound(&self) -> Duration {";
    let bounded_by_timeout = bounded(&module, "Drain::new(config.header_timeout", false, true)
        && has_parts(&drain, &[bound_head, "self.linger_bound", "}"])
        && linger.contains("sleep(drain.linger_bound())");
    if !lingers || !bounded_by_timeout {
        out.push(
            "the lingering close (server/linger.rs, used by server/mod.rs, bounded by \
             header_timeout through server/drain.rs) is gone: update docs/operations.md (the \
             drain)"
                .to_owned(),
        );
    }
    out
}

/// What the pages no longer say of what [`stale_claims`] holds the code to. Each problem names
/// the page.
fn page_statements(pages: &Files) -> Vec<String> {
    let mut out = Vec::new();
    let page = |name: &str| pages.get(name).map_or("", String::as_str);
    if !page("docs/operations.md").contains("the counters of the OCI read front") {
        out.push("docs/operations.md no longer names the counters of the OCI read front".into());
    }
    let configuration = page("docs/configuration.md");
    let shape = "The file has `[local_cache]` and `[cold_store]` and no `[hot_store]`";
    let cache_node = configuration
        .find("A file for a cache node")
        .is_some_and(|at| configuration[at..].contains(shape));
    if !cache_node {
        out.push("docs/configuration.md no longer gives the file of a cache node".into());
    }
    if !page("docs/operations.md").contains("A cache node (the file has `[local_cache]`") {
        out.push(
            "docs/operations.md no longer says a cache node is a file with [local_cache]".into(),
        );
    }
    for name in [
        "tierstore_build_info",
        "tierstore_drain_late_requests_total",
    ] {
        if !page("docs/metrics.md").contains(&format!("`{name}`")) {
            out.push(format!("docs/metrics.md no longer names `{name}`"));
        }
    }
    let operations = page("docs/operations.md");
    let on_one_line = |parts: &[&str]| {
        operations.lines().any(|line| {
            let mut rest = line;
            parts.iter().all(|part| match rest.find(part) {
                Some(at) => {
                    rest = &rest[at + part.len()..];
                    true
                }
                None => false,
            })
        })
    };
    if !on_one_line(&["every answer from then on carries `Connection: close`"]) {
        out.push("docs/operations.md no longer says an answer carries Connection: close".into());
    }
    if !on_one_line(&["is served, with `Connection: close`, never answered 503"]) {
        out.push(
            "docs/operations.md no longer says a request on the wire is served, not answered 503"
                .into(),
        );
    }
    let bound = "goes on reading until the client closes its end, or for `server.header_timeout` \
                 (60 seconds) at most";
    if !on_one_line(&["gets a lingering close", bound]) {
        out.push("docs/operations.md no longer gives the bound of the lingering close".into());
    }
    out
}

/// The lines of `docs/operations.md` that are not strings the program prints, or that the page no
/// longer shows.
fn shown_lines(src: &Files, pages: &Files) -> Vec<String> {
    let mut out = Vec::new();
    let module = src.get("server/mod.rs").map_or("", String::as_str);
    for body in ["\"ok\"", "\"ready\"", "\"draining\""] {
        if !module.contains(body) {
            out.push(format!(
                "{body} is not in server/mod.rs: update docs/operations.md (\"Probes\")"
            ));
        }
    }
    let probe = src.get("server/usage_probe.rs").map_or("", String::as_str);
    for body in [
        "no usage yet, {secs}s since start",
        "usage published {secs}s ago",
    ] {
        if !probe.contains(body) {
            out.push(format!(
                "the /usagez body {body:?} changed: update docs/operations.md (\"Usage\")"
            ));
        }
    }
    let page = pages.get("docs/operations.md").map_or("", String::as_str);
    let shown = [
        "tierstore <version> listen=192.0.2.10:9000",
        "200 `ok`",
        "200 `ready`",
        "503 `draining`",
        "no usage yet, <N>s since start",
        "usage published <N>s ago",
    ];
    for line in shown {
        if !page.contains(line) {
            out.push(format!("docs/operations.md no longer shows {line}"));
        }
    }
    out
}

/// `files` with the text of `name` changed by `change`; the change must change it.
fn with(files: &Files, name: &str, change: impl FnOnce(&str) -> String) -> Files {
    let mut files = files.clone();
    let text = files.get_mut(name).expect("the file is there");
    let changed = change(text);
    assert_ne!(*text, changed, "the change of {name} changed nothing");
    *text = changed;
    files
}

/// `files` with every `from` of `name` replaced by `to`.
fn replaced(files: &Files, name: &str, from: &str, to: &str) -> Files {
    with(files, name, |text| text.replace(from, to))
}

/// Asserts that the pages make the statements the code is held to below, so that the check of the
/// code is not about statements no page makes. Catches a page rewritten so that a check here holds
/// the code to nothing.
#[test]
fn claims_pages_make_the_statements_the_code_is_held_to() {
    assert_eq!(page_statements(&pages()), Vec::<String>::new());
}

/// Asserts that each statement the pages make is checked: each page with its statement taken out
/// is reported by name.
#[test]
fn claims_page_statements_fails_on_wrong_page() {
    let real = pages();
    let cases = [
        (
            "docs/operations.md",
            "the counters of the OCI read front",
            "docs/operations.md no longer names",
        ),
        (
            "docs/configuration.md",
            "A file for a cache node",
            "docs/configuration.md no longer gives",
        ),
        (
            "docs/configuration.md",
            "and no `[hot_store]`",
            "docs/configuration.md no longer gives",
        ),
        (
            "docs/operations.md",
            "A cache node (the file has",
            "no longer says a cache node is a file with [local_cache]",
        ),
        (
            "docs/metrics.md",
            "`tierstore_build_info`",
            "no longer names `tierstore_build_info`",
        ),
        (
            "docs/metrics.md",
            "`tierstore_drain_late_requests_total`",
            "no longer names `tierstore_drain_late_requests_total`",
        ),
        (
            "docs/operations.md",
            "every answer from then on carries",
            "no longer says an answer carries Connection: close",
        ),
        (
            "docs/operations.md",
            "never answered 503",
            "is served, not answered 503",
        ),
        (
            "docs/operations.md",
            "gets a lingering close",
            "the bound of the lingering close",
        ),
        (
            "docs/operations.md",
            "or for `server.header_timeout` (60 seconds) at most",
            "the bound of the lingering close",
        ),
    ];
    for (name, from, needle) in cases {
        let wrong = with(&real, name, |text| text.replace(from, "something else"));
        let problems = page_statements(&wrong);
        assert!(said(&problems, needle), "{name} {from:?}: {problems:?}");
    }
    // The cache node's shape before its heading is not the statement.
    let reordered = with(&real, "docs/configuration.md", |text| {
        let shape = "The file has `[local_cache]` and `[cold_store]` and no `[hot_store]`";
        format!("{shape}\n{}", text.replace(shape, ""))
    });
    assert!(said(
        &page_statements(&reordered),
        "docs/configuration.md no longer gives"
    ));
    // The lingering close and its bound on lines of their own are not one statement, nor the bound
    // before the lingering close.
    let split = with(&real, "docs/operations.md", |text| {
        text.replace("gets a lingering close", "gets a lingering close\n")
    });
    assert!(said(
        &page_statements(&split),
        "the bound of the lingering close"
    ));
    let bound = "goes on reading until the client closes its end";
    let before = with(&real, "docs/operations.md", |text| {
        text.replace(bound, "stops").replace(
            "gets a lingering close",
            &format!("{bound} gets a lingering close"),
        )
    });
    assert!(said(
        &page_statements(&before),
        "the bound of the lingering close"
    ));
}

/// Asserts that the source of the binary still does what the pages say: a cache node, the
/// exporters of metrics, no `CachedStore`, the probe routes, the start line, the metrics' type
/// lines and samples, and the drain's `Connection: close` and lingering close.
#[test]
fn claims_code_matches_the_pages() {
    let src = binary_source();
    assert!(src.contains_key("main.rs") && src.contains_key("server/mod.rs"));
    assert!(
        !src.keys().any(|name| is_test_file(name)),
        "a file of tests is read as the binary's"
    );
    assert_eq!(stale_claims(&src), Vec::<String>::new());
}

/// Asserts that a second exporter of metrics, a use of `CachedStore`, a dropped cache-node shape
/// and a changed probe route are each reported with the page to change.
#[test]
fn claims_stale_code_fails_on_changed_source() {
    let real = binary_source();
    // A file that is no exporter, so that a file added to EXPORTERS later does not hide it.
    let mut exporter = real.clone();
    exporter.insert("server/extra.rs".into(), "# TYPE x counter".into());
    let problems = stale_claims(&exporter);
    assert!(
        said(&problems, "server/extra.rs exports metrics")
            && said(&problems, "docs/operations.md (\"Metrics\")"),
        "{problems:?}"
    );
    let mut family = real.clone();
    family.insert(
        "server/extra.rs".into(),
        "\"tierstore_cache_{name}\"".into(),
    );
    assert!(said(
        &stale_claims(&family),
        "server/extra.rs exports metrics"
    ));
    let cached = with(&real, "main.rs", |text| {
        format!("{text}\nuse tierstore::CachedStore;")
    });
    let problems = stale_claims(&cached);
    assert!(
        said(&problems, "main.rs uses CachedStore") && said(&problems, "docs/operations.md"),
        "{problems:?}"
    );
    // A longer name that only holds the word is not a use.
    let longer = with(&real, "main.rs", |text| {
        format!("{text}\nuse tierstore::CachedStoreLike;")
    });
    assert_eq!(stale_claims(&longer), Vec::<String>::new());
    let shape = replaced(&real, "server/config.rs", "cache-node shape", "ok");
    let problems = stale_claims(&shape);
    assert!(
        said(&problems, "no longer reads a cache node") && said(&problems, "docs/configuration.md"),
        "{problems:?}"
    );
    let route = replaced(&real, "server/mod.rs", "\"/usagez\"", "\"/usagez2\"");
    assert!(said(&stale_claims(&route), "probe routes"));
    let gone = replaced(&real, "server/mod.rs", "(true, \"/usagez\"", "(true, 1");
    assert!(said(&stale_claims(&gone), "probe routes"));
}

/// Asserts that a literal in a test or a comment does not stand for what the program prints: the
/// start line, the metrics, `Connection: close` and the lingering close, each changed in the code
/// with its words left in a test module or a comment, are reported.
#[test]
fn claims_printed_lines_fails_on_changed_source() {
    let real = binary_source();
    let start = with(&real, "server/cli.rs", |text| {
        let text = text.replace(
            "format!(\"tierstore {VERSION} listen=",
            "format!(\"tierstore {VERSION} listening=",
        );
        format!(
            "{text}\n#[cfg(test)]\nmod more {{\n    const A: &str = \
             format!(\"tierstore {{VERSION}} listen=\");\n}}\n"
        )
    });
    let problems = stale_claims(&start);
    assert!(
        said(&problems, "start line") && said(&problems, "docs/operations.md (\"Starting\")"),
        "{problems:?}"
    );
    // The exposition goes and the doc comment that names the metric stays.
    let no_late = with(&real, "server/metricz.rs", |text| {
        text.replace(
            "# TYPE tierstore_drain_late_requests_total counter",
            "# TYPE tierstore_other counter",
        )
        .replace(
            "tierstore_drain_late_requests_total {late}",
            "tierstore_other {late}",
        )
    });
    assert!(no_late["server/metricz.rs"].contains("`tierstore_drain_late_requests_total`"));
    let problems = stale_claims(&no_late);
    assert!(
        said(
            &problems,
            "tierstore_drain_late_requests_total: update docs/metrics.md"
        ),
        "{problems:?}"
    );
    let no_info = replaced(
        &real,
        "server/build_info.rs",
        "# TYPE tierstore_build_info gauge",
        "# TYPE tierstore_info gauge",
    );
    assert!(said(
        &stale_claims(&no_info),
        "tierstore_build_info: update docs/metrics.md"
    ));
    // No Connection: close while not ready, nor when the drain no longer says so then.
    let close = "Connection: close on an answer while not ready";
    let unset = replaced(
        &real,
        "server/mod.rs",
        "response.headers_mut().insert(CONNECTION, close);",
        "",
    );
    assert!(said(&stale_claims(&unset), close));
    let never = replaced(
        &real,
        "server/drain.rs",
        "pub(super) fn closes_answers(&self) -> bool {\n        !self.is_ready()",
        "pub(super) fn closes_answers(&self) -> bool {\n        false",
    );
    assert!(said(&stale_claims(&never), close));
    // The lingering close gone, unbounded, or bounded only in a comment.
    let linger = "the lingering close";
    let wrapped = replaced(&real, "server/mod.rs", "Lingering::new(", "Wrapped::new(");
    assert!(said(&stale_claims(&wrapped), linger));
    let mut without = real.clone();
    without.remove("server/linger.rs");
    assert!(said(&stale_claims(&without), linger));
    let other_bound = replaced(
        &real,
        "server/mod.rs",
        "Drain::new(config.header_timeout",
        "Drain::new(config.drain_deadline",
    );
    assert!(said(&stale_claims(&other_bound), linger));
    let longer_bound = replaced(
        &real,
        "server/mod.rs",
        "Drain::new(config.header_timeout",
        "Drain::new(config.header_timeout_max",
    );
    assert!(said(&stale_claims(&longer_bound), linger));
    let forever = "sleep(Duration::MAX)";
    let unbounded = replaced(
        &real,
        "server/linger.rs",
        "sleep(drain.linger_bound())",
        forever,
    );
    assert!(said(&stale_claims(&unbounded), linger));
    let commented = with(&unbounded, "server/linger.rs", |text| {
        format!("{text}\n// sleep(drain.linger_bound())\n")
    });
    assert!(said(&stale_claims(&commented), linger));
    let fixed = replaced(
        &real,
        "server/drain.rs",
        "fn linger_bound(&self) -> Duration {\n        self.linger_bound",
        "fn linger_bound(&self) -> Duration {\n        Duration::MAX",
    );
    assert!(said(&stale_claims(&fixed), linger));
    // A `lingers` that no longer reads the drain, or a lingering close that no longer asks it.
    let never_lingers = replaced(
        &real,
        "server/drain.rs",
        "pub(super) fn lingers(&self) -> bool {\n        !self.is_ready()",
        "pub(super) fn lingers(&self) -> bool {\n        false",
    );
    assert!(said(&stale_claims(&never_lingers), linger));
    let unasked = replaced(
        &real,
        "server/linger.rs",
        "if this.drain.lingers() {",
        "if false {",
    );
    assert!(said(&stale_claims(&unasked), linger));
    let no_module = replaced(&real, "server/mod.rs", "\nmod linger;\n", "\n");
    assert!(said(&stale_claims(&no_module), linger));
}

/// Asserts that every line of the program's output that `docs/operations.md` shows is a string the
/// program prints, and that the page shows each.
#[test]
fn claims_operations_lines_are_printed() {
    assert_eq!(
        shown_lines(&binary_source(), &pages()),
        Vec::<String>::new()
    );
}

/// Asserts that a probe body the program no longer prints, and a line `docs/operations.md` no
/// longer shows, are each reported.
#[test]
fn claims_operations_lines_fails_on_wrong_page() {
    let src = binary_source();
    let real = pages();
    let ready = replaced(&src, "server/mod.rs", "\"ready\"", "\"up\"");
    assert!(said(
        &shown_lines(&ready, &real),
        "\"ready\" is not in server/mod.rs"
    ));
    let usage = replaced(&src, "server/usage_probe.rs", "no usage yet", "nothing yet");
    assert!(said(&shown_lines(&usage, &real), "the /usagez body"));
    let published = replaced(
        &src,
        "server/usage_probe.rs",
        "usage published",
        "published",
    );
    assert!(said(&shown_lines(&published, &real), "the /usagez body"));
    for line in [
        "listen=192.0.2.10:9000",
        "200 `ok`",
        "200 `ready`",
        "503 `draining`",
        "no usage yet, <N>s",
        "usage published <N>s",
    ] {
        let wrong = replaced(&real, "docs/operations.md", line, "");
        assert!(
            said(
                &shown_lines(&src, &wrong),
                "docs/operations.md no longer shows"
            ),
            "{line}"
        );
    }
}

/// Asserts that `code_of` leaves out `#[cfg(test)]` items, with the attributes after the
/// `#[cfg(test)]` and to the end of the item, and comment lines, and keeps the rest.
#[test]
fn code_of_drops_cfg_test_items_and_comment_lines() {
    let text = [
        "fn a() {}",
        "#[cfg(test)]",
        "use x::y;",
        "#[cfg(test)]",
        "#[path = \"t.rs\"]",
        "mod tests;",
        "/// doc",
        "#[cfg(test)]",
        "mod t {",
        "    fn b() { }",
        "}",
        "fn c() {}",
    ]
    .join("\n");
    assert_eq!(code_of(&text), "fn a() {}\nfn c() {}");
    // A `#[cfg(test)]` with nothing after it ends the text.
    assert_eq!(code_of("fn a() {}\n#[cfg(test)]"), "fn a() {}");
}

/// Asserts that the readers of the source find what they are meant to: whole words, parts with
/// white space between them, and the routes of the probes.
#[test]
fn the_source_readers_find_what_they_are_meant_to() {
    assert!(bounded("use a::CachedStore;", "CachedStore", true, true));
    assert!(!bounded("MyCachedStore", "CachedStore", true, true));
    assert!(bounded("MyCachedStore", "CachedStore", false, true));
    assert!(!bounded("x_header_timeout2", "header_timeout", false, true));
    assert!(has_parts("fn f() {\n    !x\n}", &["fn f() {", "!x", "}"]));
    assert!(has_parts("fn f() {!x}", &["fn f() {", "!x", "}"]));
    assert!(!has_parts("fn f() { y; !x }", &["fn f() {", "!x", "}"]));
    assert!(has_parts("anything", &[]));
    assert!(has_line("a\nmod b;\nc", "mod b;"));
    assert!(!has_line("a\n    mod b;\nc", "mod b;"));
    let arms = "(true, \"/a\", _) (true, \"/bc\", x) (true, \"/D\", _) (true, \"/e";
    let found: Vec<String> = routes(arms).into_iter().collect();
    assert_eq!(found, ["/a", "/bc"]);
    assert!(closes_while_draining(
        "if self.drain.closes_answers() { \
         let c = from_static(\"close\"); r.insert(CONNECTION, c); }"
    ));
    assert!(!closes_while_draining(
        "if self.drain.closes_answers() { } \
         let c = from_static(\"close\"); r.insert(CONNECTION, c);"
    ));
    assert!(!closes_while_draining(
        "if self.drain.closes_answers() { r.insert(CONNECTION, c); from_static(\"close\") }"
    ));
    assert!(is_test_file("drain_tests.rs") && is_test_file("config_testing.rs"));
    assert!(!is_test_file("drain.rs"));
}
