//! What the install pages say of where a download comes from and how it is checked, held to this
//! repository: the signer workflow the pages and the release document name is the build workflow
//! of the release code ([`BUILD_WORKFLOW`]) on [`MAIN`] and a file of `.github/workflows`; the
//! cosign check pins that signer and branch and its bundle; and the documents and packaging files
//! the pages name are in the repository.
//!
//! The issuer and the predicate type of the cosign check are held to the verifier's by
//! `bundles::tests`, and the flags of the offline gh check by `tests/attestations.rs`.

use std::path::{Path, PathBuf};

use crate::install_pages::{commands, flags, pages, value_of};
use crate::release::{BUILD_WORKFLOW, MAIN};

/// This repository, as the pages name it.
const REPO: &str = "komira-ai/tierstore";

/// The release document, from the repository's root.
const RELEASE_DOC: &str = "docs/ci-and-release.md";

/// The files whose named documents must exist, each with the directory its relative links are
/// read from, both from the repository's root.
const NAMING: &[(&str, &str)] = &[
    ("crates/tierstore/docs/install.md", "crates/tierstore/docs"),
    (
        "crates/tierstore/site/content/install.html",
        "crates/tierstore/site",
    ),
    ("packaging/README.md", "packaging"),
    ("packaging/tierstore.service", "packaging"),
];

/// The pages whose `packaging/...` paths must exist, from the repository's root.
const PACKAGING_NAMED_BY: &[&str] = &[
    "crates/tierstore/docs/clients.md",
    "crates/tierstore/site/content/demo.html",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).expect("a file of the repository")
}

/// The signer workflow of every attestation.
fn signer() -> String {
    format!("{REPO}/.github/workflows/{BUILD_WORKFLOW}")
}

/// The branch the signer runs on.
fn main_ref() -> String {
    format!("refs/heads/{MAIN}")
}

/// The flags every online and offline gh check gives, with their values: in the release document
/// ([`signer_problems`]) and in each install page ([`verify_problems`]).
fn verify_flags() -> [String; 5] {
    [
        format!("--repo {REPO}"),
        format!("--signer-workflow {}", signer()),
        format!("--source-ref {}", main_ref()),
        "--source-digest <commit>".to_owned(),
        "--deny-self-hosted-runners".to_owned(),
    ]
}

/// The signer workflow and branch of the online gh command of `page`, if it has exactly one.
fn signer_of(page: &str) -> Option<(String, String)> {
    let found = commands(page, "gh attestation verify", "--signer-workflow");
    let online: Vec<&String> = found
        .iter()
        .filter(|line| !flags(line).contains(&"--bundle"))
        .collect();
    let [line] = online[..] else {
        return None;
    };
    let given = flags(line);
    if !given.contains(&"--source-ref") {
        return None;
    }
    let workflow = value_of(line, "--signer-workflow").to_owned();
    Some((workflow, value_of(line, "--source-ref").to_owned()))
}

/// What the release document gets wrong of the signer: the workflow it names is not one of this
/// repository (`workflow_exists`), or its gh command lacks a flag of the install pages or names
/// another signer or branch.
fn signer_problems(release_doc: &str, workflow_exists: bool) -> Vec<String> {
    let mut problems = Vec::new();
    if !workflow_exists {
        problems.push(format!(
            ".github/workflows/{BUILD_WORKFLOW} is not a workflow of this repository"
        ));
    }
    for flag in verify_flags() {
        if !release_doc.contains(&flag) {
            problems.push(format!("{RELEASE_DOC} lacks {flag}"));
        }
    }
    let pinned = (signer(), main_ref());
    match signer_of(release_doc) {
        Some(found) if found == pinned => {}
        Some((workflow, source_ref)) => problems.push(format!(
            "{RELEASE_DOC} names the signer {workflow}@{source_ref}, not {}@{}",
            pinned.0, pinned.1
        )),
        None => problems.push(format!("{RELEASE_DOC} has no one online gh command")),
    }
    problems
}

/// What the gh checks of the install page `name` get wrong: it has not exactly one online command
/// (with `--signer-workflow`, without `--bundle`) and one offline command (with
/// `--custom-trusted-root`), or one of them lacks a flag of [`verify_flags`] as whole words.
fn verify_problems(name: &str, page: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let all = commands(page, "gh attestation verify", "");
    let online: Vec<&String> = all
        .iter()
        .filter(|line| {
            let given = flags(line);
            given.contains(&"--signer-workflow")
                && !given.contains(&"--bundle")
                && !given.contains(&"--custom-trusted-root")
        })
        .collect();
    let offline: Vec<&String> = all
        .iter()
        .filter(|line| flags(line).contains(&"--custom-trusted-root"))
        .collect();
    for (kind, found) in [("online", online), ("offline", offline)] {
        let [line] = found[..] else {
            problems.push(format!(
                "{name}: {} {kind} gh commands, not one",
                found.len()
            ));
            continue;
        };
        let spaced = format!(" {line} ");
        for flag in verify_flags() {
            if !spaced.contains(&format!(" {flag} ")) {
                problems.push(format!("{name}: the {kind} gh command lacks {flag}"));
            }
        }
    }
    problems
}

/// `regexp` with its `\.` read as `.`.
fn unescaped(regexp: &str) -> String {
    regexp.replace("\\.", ".")
}

/// What the cosign and online gh checks of the install page `name` get wrong: the gh command names
/// another signer or branch than this repository's, and the cosign command is not one, takes
/// another bundle, does not end with the tarball, or has an identity regexp that is not exactly
/// the signer on its branch, anchored at both ends, with the dots of the workflow's path escaped.
fn cosign_problems(name: &str, page: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let pinned = (signer(), main_ref());
    if signer_of(page).as_ref() != Some(&pinned) {
        problems.push(format!(
            "{name}: the online gh command does not name the signer {}@{}",
            pinned.0, pinned.1
        ));
    }
    let found = commands(page, "cosign verify-blob-attestation", "");
    let [line] = &found[..] else {
        problems.push(format!("{name}: {} cosign commands, not one", found.len()));
        return problems;
    };
    let given = flags(line);
    for flag in ["--bundle", "--certificate-identity-regexp"] {
        if !given.contains(&flag) {
            problems.push(format!("{name}: the cosign command has no {flag}"));
            return problems;
        }
    }
    let bundle = value_of(line, "--bundle");
    if bundle != "<tarball>.sigstore.json" {
        problems.push(format!(
            "{name}: the cosign command checks the bundle {bundle}"
        ));
    }
    if !line.ends_with(" <tarball>") {
        problems.push(format!(
            "{name}: the cosign command does not check <tarball>"
        ));
    }
    let quoted = value_of(line, "--certificate-identity-regexp");
    let regexp = quoted
        .strip_prefix('\'')
        .and_then(|r| r.strip_suffix('\''))
        .unwrap_or(quoted);
    let identity = format!("^https://github.com/{}@{}$", pinned.0, pinned.1);
    let escaped = format!("/{}@", pinned.0.replace('.', "\\."));
    if unescaped(regexp) != identity || !regexp.contains(&escaped) {
        problems.push(format!(
            "{name}: the identity regexp {regexp} is not the signer {}@{}",
            pinned.0, pinned.1
        ));
    }
    problems
}

/// Whether `c` may come before a path that starts a word (`docs/x.md`, `packaging/...`).
fn path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '/' | '.' | '-')
}

/// Whether the path at byte `at` of `text` is not the tail of a longer path or word.
fn starts_path(text: &str, at: usize) -> bool {
    text[..at].chars().next_back().is_none_or(|c| !path_char(c))
}

/// The documents `text` names, by their path from the repository's root (`dir` is the directory
/// its relative links are read from): a page of the root's `docs/` (`docs/x.md`), a file of this
/// repository's `blob/main`, and the target of a relative Markdown link (its `#anchor` left out).
fn named_documents(text: &str, dir: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for (at, _) in text.match_indices("docs/") {
        let rest = &text[at + "docs/".len()..];
        let len = rest
            .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
            .unwrap_or(rest.len());
        let after = &rest[len..];
        let whole = after.strip_prefix(".md").is_some_and(|tail| {
            tail.chars()
                .next()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
        });
        if starts_path(text, at) && len > 0 && whole {
            found.push(PathBuf::from(format!("docs/{}.md", &rest[..len])));
        }
    }
    let blob = format!("github.com/{REPO}/blob/main/");
    for (at, _) in text.match_indices(&blob) {
        let rest = &text[at + blob.len()..];
        let len = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '#'))
            .unwrap_or(rest.len());
        found.push(PathBuf::from(&rest[..len]));
    }
    for (at, open) in text.match_indices("](") {
        let rest = &text[at + open.len()..];
        let len = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ':' | '#'))
            .unwrap_or(rest.len());
        let after = &rest[len..];
        let closed = match after.strip_prefix('#') {
            Some(anchor) => anchor.contains(')'),
            None => after.starts_with(')'),
        };
        if len > 0 && closed {
            found.push(Path::new(dir).join(&rest[..len]));
        }
    }
    found
}

/// The `packaging` paths `text` names (`packaging/README.md`), as written.
fn packaging_paths(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (at, word) in text.match_indices("packaging") {
        if !starts_path(text, at) {
            continue;
        }
        let mut end = at + word.len();
        while let Some(segment) = text[end..].strip_prefix('/') {
            let len = segment
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-')))
                .unwrap_or(segment.len());
            if len == 0 {
                break;
            }
            end += 1 + len;
        }
        found.push(text[at..end].to_owned());
    }
    found
}

/// What the files of `named` (each a name, its text and the directory its links are read from)
/// name that `exists` says is not there, and how many documents they name.
fn document_problems(
    named: &[(&str, String, &str)],
    exists: impl Fn(&Path) -> bool,
) -> (Vec<String>, usize) {
    let mut problems = Vec::new();
    let mut count = 0;
    for (name, text, dir) in named {
        if text.contains("docs/artifacts.md") {
            problems.push(format!(
                "{name} names docs/artifacts.md, which is not a page of this repository"
            ));
        }
        for path in named_documents(text, dir) {
            count += 1;
            if !exists(&path) {
                problems.push(format!(
                    "{name} names {}, which does not exist",
                    path.display()
                ));
            }
        }
    }
    (problems, count)
}

/// What the pages of `named` (each a name and its text) name under `packaging` that `exists` says
/// is not there, and how many paths they name.
fn packaging_problems(
    named: &[(&str, String)],
    exists: impl Fn(&str) -> bool,
) -> (Vec<String>, usize) {
    let mut problems = Vec::new();
    let mut count = 0;
    for (name, text) in named {
        for path in packaging_paths(text) {
            count += 1;
            if !exists(&path) {
                problems.push(format!("{name} names {path}, which does not exist"));
            }
        }
    }
    (problems, count)
}

/// The files of [`NAMING`], read.
fn naming() -> Vec<(&'static str, String, &'static str)> {
    NAMING
        .iter()
        .map(|(name, dir)| (*name, read(name), *dir))
        .collect()
}

/// The files of [`PACKAGING_NAMED_BY`], read.
fn packaging_named() -> Vec<(&'static str, String)> {
    PACKAGING_NAMED_BY
        .iter()
        .map(|name| (*name, read(name)))
        .collect()
}

/// Whether `rel`, a path from the repository's root, is in the repository.
fn in_repository(rel: &Path) -> bool {
    root().join(rel).exists()
}

/// `text` with `from` replaced by `to`; `from` must be in it.
fn changed(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "no {from:?} to change");
    text.replace(from, to)
}

fn said(problems: &[String], needle: &str) -> bool {
    problems.iter().any(|p| p.contains(needle))
}

/// Asserts that the signer the release document names is the build workflow of the release code,
/// a workflow of this repository, on main, with every flag of [`verify_flags`]. Catches a
/// workflow renamed under a document that still names it as the signer, and a document whose
/// verify command drifts from the install pages'.
#[test]
fn claims_signer_is_a_workflow_of_this_repository() {
    let exists = root()
        .join(".github/workflows")
        .join(BUILD_WORKFLOW)
        .is_file();
    assert_eq!(
        signer_problems(&read(RELEASE_DOC), exists),
        Vec::<String>::new()
    );
}

/// Asserts that a missing workflow, a flag dropped from the release document and another signer
/// or branch in its command are each reported.
#[test]
fn claims_signer_fails_on_wrong_page() {
    let doc = read(RELEASE_DOC);
    assert_eq!(
        signer_problems(&doc, false),
        [".github/workflows/artifacts.yml is not a workflow of this repository"]
    );
    let no_digest = changed(&doc, " --source-digest <commit>", "");
    assert_eq!(
        signer_problems(&no_digest, true),
        ["docs/ci-and-release.md lacks --source-digest <commit>"]
    );
    let other = changed(&doc, "workflows/artifacts.yml", "workflows/release.yml");
    let problems = signer_problems(&other, true);
    assert!(
        said(
            &problems,
            "lacks --signer-workflow komira-ai/tierstore/.github/workflows/artifacts.yml"
        ) && said(
            &problems,
            "names the signer komira-ai/tierstore/.github/workflows/release.yml@refs/heads/main"
        ),
        "{problems:?}"
    );
    let branch = changed(
        &doc,
        "--source-ref refs/heads/main",
        "--source-ref refs/heads/dev",
    );
    assert!(said(
        &signer_problems(&branch, true),
        "names the signer komira-ai/tierstore/.github/workflows/artifacts.yml@refs/heads/dev"
    ));
    let no_ref = changed(&doc, "--source-ref refs/heads/main", "");
    assert!(said(
        &signer_problems(&no_ref, true),
        "has no one online gh command"
    ));
    let none = changed(&doc, "gh attestation verify", "gh verify");
    assert!(said(
        &signer_problems(&none, true),
        "has no one online gh command"
    ));
}

/// Asserts that the install page and the install guide check a download against this
/// repository's signer on main: the online gh command names it, and the one cosign command takes
/// the tarball's bundle, checks the tarball, and has an identity regexp that is the signer on its
/// branch, anchored, with the dots of the workflow's path escaped.
#[test]
fn claims_cosign_check_pins_the_signer() {
    for (name, page) in pages() {
        assert_eq!(cosign_problems(name, &page), Vec::<String>::new(), "{name}");
    }
}

/// Asserts that the online and the offline gh check of each install page give every flag of the
/// release document's verify command. Catches a page whose checks drift from the release
/// document's, such as a dropped `--source-digest` that lets a build of any commit pass.
#[test]
fn claims_gh_checks_give_every_verify_flag() {
    for (name, page) in pages() {
        assert_eq!(verify_problems(name, &page), Vec::<String>::new(), "{name}");
    }
}

/// Asserts that a flag dropped from the online command alone, or from the offline command alone
/// (the other still has it, so a search of the whole page would pass), and a missing command are
/// each reported, on each install page.
#[test]
fn claims_gh_checks_fails_on_wrong_page() {
    let flag = " --deny-self-hosted-runners";
    for (name, page) in pages() {
        assert_eq!(page.matches(flag).count(), 2, "{name}");
        let online = page.replacen(flag, "", 1);
        assert_eq!(
            verify_problems(name, &online),
            [format!(
                "{name}: the online gh command lacks --deny-self-hosted-runners"
            )]
        );
        let last = page.rfind(flag).expect("the offline command's flag");
        let offline = format!("{}{}", &page[..last], &page[last + flag.len()..]);
        assert_eq!(
            verify_problems(name, &offline),
            [format!(
                "{name}: the offline gh command lacks --deny-self-hosted-runners"
            )]
        );
        let other = changed(
            &page,
            "linux-x86_64.tar.gz --repo komira-ai/tierstore ",
            "linux-x86_64.tar.gz --repo komira-ai/tierstore-x ",
        );
        assert_eq!(
            verify_problems(name, &other),
            [format!(
                "{name}: the online gh command lacks --repo komira-ai/tierstore"
            )]
        );
        let no_offline = changed(&page, "--custom-trusted-root", "--trusted-root");
        assert_eq!(
            verify_problems(name, &no_offline),
            [format!("{name}: 0 offline gh commands, not one")]
        );
    }
}

/// Asserts that a cosign regexp that accepts a look-alike signer or branch, or is not anchored,
/// another bundle, a check of another file, no cosign command or one without its regexp, and a gh
/// command with another branch are each reported, on each install page.
#[test]
fn claims_cosign_check_fails_on_wrong_page() {
    let regexp = "^https://github.com/komira-ai/tierstore/\\.github/workflows/artifacts\\.yml\
                  @refs/heads/main$";
    let host = "/komira-ai/tierstore/\\.github/workflows/artifacts\\.yml@refs/heads/";
    for (name, page) in pages() {
        let wrong = |from: &str, to: &str| cosign_problems(name, &changed(&page, from, to));
        for to in [
            "^https://github.com/komira-ai/tierstore/.github/workflows/\
             artifacts.yml@refs/heads/main$"
                .to_owned(),
            regexp.replace("artifacts\\.yml", "release\\.yml"),
            regexp.replace("main$", "main2$"),
            regexp.replace("heads/main", "tags/main"),
            regexp.replace("tierstore/", "tierstore-fork/"),
            regexp.replace("main$", "main"),
            regexp.replace("^https", "https"),
            regexp.replace(host, "/komira-ai/tierstore/x@refs/heads/"),
        ] {
            let problems = wrong(regexp, &to);
            assert!(
                said(&problems, "is not the signer"),
                "{name}: {to}: {problems:?}"
            );
        }
        let bundle = wrong(".sigstore.json \\\n  --type", ".json \\\n  --type");
        assert_eq!(
            bundle,
            [format!(
                "{name}: the cosign command checks the bundle <tarball>.json"
            )]
        );
        let issuer = "token.actions.githubusercontent.com \\\n  ";
        let file = wrong(issuer, &format!("{issuer}x"));
        assert_eq!(
            file,
            [format!(
                "{name}: the cosign command does not check <tarball>"
            )]
        );
        let none = wrong("cosign verify-blob-attestation", "cosign verify-blob");
        assert_eq!(none, [format!("{name}: 0 cosign commands, not one")]);
        let unpinned = wrong("--certificate-identity-regexp", "--certificate-identity");
        assert_eq!(
            unpinned,
            [format!(
                "{name}: the cosign command has no --certificate-identity-regexp"
            )]
        );
        // The site's page writes the placeholder as markup.
        let tarball = if page.contains("&lt;tarball&gt;") {
            "&lt;tarball&gt;"
        } else {
            "<tarball>"
        };
        let unbundled = wrong(
            &format!("--bundle {tarball}.sigstore.json \\\n  --type"),
            "--type",
        );
        assert_eq!(
            unbundled,
            [format!("{name}: the cosign command has no --bundle")]
        );
        let dev = wrong(
            "--source-ref refs/heads/main",
            "--source-ref refs/heads/dev",
        );
        assert!(
            said(&dev, "the online gh command does not name the signer"),
            "{name}: {dev:?}"
        );
    }
}

/// Asserts that every document the install pages, the packaging notes and the unit name (a page
/// of `docs/`, a file of this repository's `blob/main`, a relative link) is in the repository,
/// and that none names `docs/artifacts.md`. Catches a page that sends the reader to a document
/// that was moved or never existed.
#[test]
fn claims_named_documents_exist() {
    let (problems, count) = document_problems(&naming(), in_repository);
    assert_eq!(problems, Vec::<String>::new());
    assert!(count >= 6, "only {count} documents are named");
}

/// Asserts that a page naming a document that is not there, by each of the three forms, or
/// naming `docs/artifacts.md`, is reported, and that a path that is the tail of a longer one, a
/// link with a scheme and a link to an anchor alone are not read as documents.
#[test]
fn claims_named_documents_fails_on_wrong_page() {
    let mut files = naming();
    files[0].1.push_str(
        "\nSee docs/no-such.md, [x](no-such.md#a), [y](../no-such-dir/z.toml) and \
         https://github.com/komira-ai/tierstore/blob/main/no/such.md#b.\n",
    );
    let (problems, _) = document_problems(&files, in_repository);
    assert_eq!(
        problems,
        [
            "crates/tierstore/docs/install.md names docs/no-such.md, which does not exist",
            "crates/tierstore/docs/install.md names no/such.md, which does not exist",
            "crates/tierstore/docs/install.md names crates/tierstore/docs/no-such.md, which does \
             not exist",
            "crates/tierstore/docs/install.md names crates/tierstore/docs/../no-such-dir/z.toml, \
             which does not exist",
        ]
    );
    let artifacts = [("p", "See docs/artifacts.md.\n".to_owned(), ".")];
    let (problems, _) = document_problems(&artifacts, |_| true);
    assert_eq!(
        problems,
        ["p names docs/artifacts.md, which is not a page of this repository"]
    );
    let text = "a/docs/x.md docs/x.mdx docs/X.md [s](https://e.example/a) [t](#top) [u]( v) \
                [w](a b) docs/y.md";
    let named: Vec<PathBuf> = named_documents(text, "d");
    assert_eq!(named, [PathBuf::from("docs/y.md")]);
    let blob = "https://github.com/komira-ai/tierstore/blob/main/a/b.md\"x and \
                https://github.com/komira-ai/tierstore/blob/main/c.md";
    assert_eq!(
        named_documents(blob, "d"),
        [PathBuf::from("a/b.md"), PathBuf::from("c.md")]
    );
    assert_eq!(named_documents("[a](b.md", "d"), Vec::<PathBuf>::new());
    assert_eq!(named_documents("[a](b.md#c", "d"), Vec::<PathBuf>::new());
}

/// Asserts that every `packaging` path the demo page and the clients page name is in the
/// repository. Catches a page that cites a file under `packaging/` that was moved or never
/// existed.
#[test]
fn claims_packaging_paths_exist() {
    let (problems, count) = packaging_problems(&packaging_named(), |p| in_repository(Path::new(p)));
    assert_eq!(problems, Vec::<String>::new());
    assert!(count >= 2, "only {count} packaging paths are named");
}

/// Asserts that a packaging path that is not there is reported, and that the scanner reads a
/// path to its end and leaves out the tail of a longer path.
#[test]
fn claims_packaging_paths_fails_on_wrong_page() {
    let mut files = packaging_named();
    files[1]
        .1
        .push_str("\n<code>packaging/tierstore/README.md</code>\n");
    let (problems, _) = packaging_problems(&files, |p| in_repository(Path::new(p)));
    assert_eq!(
        problems,
        [
            "crates/tierstore/site/content/demo.html names packaging/tierstore/README.md, which \
             does not exist"
        ]
    );
    assert_eq!(
        packaging_paths("see packaging/a@b/c.d-e_f, x/packaging/y, packaging/ and packaging"),
        ["packaging/a@b/c.d-e_f", "packaging", "packaging"]
    );
}
