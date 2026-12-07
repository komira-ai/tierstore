//! The fence lines of the README and of every page of the guide: each fenced block says what the
//! build does with it.
//!
//! A fence line is the language and then its attributes (`toml file=tierstore.toml group=quick`,
//! `sh ignore (needs the aws CLI and a running tierstore)`). A block in a language that makes no
//! claim a program could check (`text`, `message`, `output`, `diagram`) takes no attribute. A block
//! in a language the build can check or run says one of:
//!
//! - `run`: the build runs or checks it;
//! - `file=PATH`: the build writes it to `PATH`, relative and inside the block's directory;
//! - `group=NAME`: the blocks of one page with the same name share one directory, in page order,
//!   so a command can read a file an earlier block wrote; a group has at least two blocks;
//! - `ignore (reason)`: the build does not run it, for the reason given, of 8 to 160 characters.
//!
//! `run` goes with neither `file=` nor `ignore`, and `file=` not with `ignore`. Besides `run`, a
//! `toml` block may have the marks `docs_tests` reads: `fragment` (only its keys are checked) and
//! `linux` (it loads on Linux alone). A `mermaid` block is refused: a picture is a `diagram` block,
//! whose text GitHub shows as written. A link of a page into an `examples/` directory names a file
//! that exists, so a page can show a long example as a link to its file.
//!
//! Every fence is read, those of a `Not in a release yet` section too. The README is
//! `README.md` at the repository's root.

use std::path::{Path, PathBuf};

use super::{docs_dir, links_in, read_docs};

/// The languages whose blocks make no claim a program could check; they take no attribute.
const TEXT_LANGS: &[&str] = &["diagram", "message", "output", "text"];

/// The languages whose blocks the build can check or run; each says what the build does with it.
const RUN_LANGS: &[&str] = &[
    "go", "java", "js", "json", "promql", "python", "rust", "sh", "toml", "yaml",
];

/// The marks a `toml` block may have besides `run` (see `docs_tests`).
const TOML_MARKS: &[&str] = &["fragment", "linux"];

/// The fewest and the most characters the reason of an `ignore` may have.
const REASON_CHARS: std::ops::RangeInclusive<usize> = 8..=160;

/// A fence line read: its language and its attributes.
#[derive(Debug, Default)]
pub(in crate::server) struct Info {
    pub(in crate::server) lang: String,
    /// The bare words after the language: `run` and the marks.
    words: Vec<String>,
    file: Option<String>,
    group: Option<String>,
    /// The reason of `ignore (reason)`.
    ignore: Option<String>,
}

impl Info {
    /// Whether the fence line has the bare word `word` (`fragment` of `toml fragment`); a word of
    /// the reason of an `ignore` is not one.
    pub(in crate::server) fn has(&self, word: &str) -> bool {
        self.words.iter().any(|w| w == word)
    }
}

/// `info`, the text after the three backticks, read; an attribute that cannot be read is an error.
pub(in crate::server) fn read_info(info: &str) -> Result<Info, String> {
    let info = info.trim();
    let (lang, mut rest) = info.split_once(' ').unwrap_or((info, ""));
    let mut out = Info {
        lang: lang.to_owned(),
        ..Info::default()
    };
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return Ok(out);
        }
        if let Some(after) = rest.strip_prefix("ignore")
            && (after.is_empty() || after.starts_with([' ', '(']))
        {
            let Some((reason, tail)) = after
                .trim_start()
                .strip_prefix('(')
                .and_then(|r| r.split_once(')'))
            else {
                return Err("`ignore` needs its reason in parentheses".to_owned());
            };
            if out.ignore.replace(reason.to_owned()).is_some() {
                return Err("`ignore` is given twice".to_owned());
            }
            rest = tail;
            continue;
        }
        let (word, tail) = rest.split_once(' ').unwrap_or((rest, ""));
        rest = tail;
        let (slot, value) = match word.split_once('=') {
            None => {
                out.words.push(word.to_owned());
                continue;
            }
            Some(("file", value)) => (&mut out.file, value),
            Some(("group", value)) => (&mut out.group, value),
            Some(_) => return Err(format!("`{word}` is not an attribute of a fence")),
        };
        if value.is_empty() || slot.replace(value.to_owned()).is_some() {
            return Err(format!("`{word}` is empty or given twice"));
        }
    }
}

/// What is wrong with the reason of an `ignore`, if anything.
fn reason_problem(reason: &str) -> Option<String> {
    let chars = reason.chars().count();
    (!REASON_CHARS.contains(&chars))
        .then(|| format!("the reason of `ignore` has {chars} characters, not 8 to 160"))
}

/// What is wrong with the fence line `info`, if anything: what the build does with its block is
/// not said, or not said once.
fn decision_problem(info: &str) -> Option<String> {
    let info = match read_info(info) {
        Ok(info) => info,
        Err(why) => return Some(why),
    };
    let lang = info.lang.as_str();
    let run = info.has("run");
    let ignored = info.ignore.is_some();
    let bare = info.words.is_empty() && info.file.is_none() && info.group.is_none() && !ignored;
    if lang.is_empty() {
        return Some("a fence with no language".to_owned());
    }
    if TEXT_LANGS.contains(&lang) {
        return (!bare).then(|| format!("a `{lang}` block makes no claim and takes no attribute"));
    }
    if !RUN_LANGS.contains(&lang) {
        return Some(format!("`{lang}` is not a language the build knows"));
    }
    let marks: &[&str] = if lang == "toml" { TOML_MARKS } else { &[] };
    if let Some(word) = info
        .words
        .iter()
        .find(|w| *w != "run" && !marks.contains(&w.as_str()))
    {
        return Some(format!("`{word}` is not an attribute of a `{lang}` block"));
    }
    if !run && info.file.is_none() && info.group.is_none() && !ignored {
        return Some(format!(
            "a `{lang}` block says none of run, file=, group= and ignore (reason)"
        ));
    }
    if [run, info.file.is_some(), ignored]
        .iter()
        .filter(|d| **d)
        .count()
        > 1
    {
        return Some("a block is run, written to a file or ignored: one of them".to_owned());
    }
    if let Some(file) = &info.file
        && (file.starts_with('/') || file.split('/').any(|part| part == ".."))
    {
        return Some(format!(
            "file={file} is not a path inside the block's directory"
        ));
    }
    info.ignore.as_deref().and_then(reason_problem)
}

/// The fences of `text`: the line of each fence line, counted from 1, and its text after the
/// backticks. Every fence is read, those of a `Not in a release yet` section too.
fn fences(text: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut open = false;
    for (at, line) in text.lines().enumerate() {
        if let Some(info) = line.trim_start().strip_prefix("```") {
            if !open {
                found.push((at + 1, info.to_owned()));
            }
            open = !open;
        }
    }
    found
}

/// Every problem of the fence lines of the page `name`: a fence line that does not say what the
/// build does with its block, and a group that only one block of the page has.
fn fence_problems(name: &str, text: &str) -> Vec<String> {
    let found = fences(text);
    let mut problems: Vec<String> = found
        .iter()
        .filter_map(|(line, info)| {
            decision_problem(info).map(|why| format!("{name}:{line}: {why}"))
        })
        .collect();
    let groups: Vec<(usize, String)> = found
        .iter()
        .filter_map(|(line, info)| Some((*line, read_info(info).ok()?.group?)))
        .collect();
    for (line, group) in &groups {
        if groups.iter().filter(|(_, g)| g == group).count() == 1 {
            problems.push(format!("{name}:{line}: group={group} has no other block"));
        }
    }
    problems
}

/// The fences of the page `name` in the language `mermaid`.
fn mermaid_fences(name: &str, text: &str) -> Vec<String> {
    fences(text)
        .into_iter()
        .filter(|(_, info)| info.split_whitespace().next() == Some("mermaid"))
        .map(|(line, _)| format!("{name}:{line}: a mermaid block: draw it as a diagram block"))
        .collect()
}

/// The links of the page `name`, read in `dir`, into an `examples/` directory: how many there are,
/// and those that name no file. An address on the web and an anchor of the page itself are not
/// looked at, and the anchor of a link is not part of its file.
fn missing_examples(name: &str, dir: &Path, text: &str) -> (usize, Vec<String>) {
    let mut checked = 0;
    let mut problems = Vec::new();
    let mut open = false;
    for (at, line) in text.lines().enumerate() {
        if line.trim_start().starts_with("```") {
            open = !open;
        }
        if open {
            continue;
        }
        for target in links_in(line) {
            let file = target.split('#').next().unwrap_or_default();
            if target.contains("://") || !file.split('/').any(|part| part == "examples") {
                continue;
            }
            checked += 1;
            if !dir.join(file).is_file() {
                problems.push(format!(
                    "{name}:{}: the link {target} names no file",
                    at + 1
                ));
            }
        }
    }
    (checked, problems)
}

/// The README and every page of the guide: the name, the directory its links are read in, and the
/// text. A page of the guide names another from `docs/` (`examples/cache-hot-cold.md`, from a page
/// of `docs/examples/` too), as the link check of `docs_tests` reads it; the README's links are
/// read from the repository's root.
fn pages() -> Vec<(String, PathBuf, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let readme = std::fs::read_to_string(root.join("README.md")).expect("the README is readable");
    let mut pages = vec![("README.md".to_owned(), root, readme)];
    for doc in read_docs() {
        pages.push((doc.name, docs_dir(), doc.text));
    }
    pages
}

/// Asserts that every fence line of the README and of the guide says what the build does with its
/// block, and that the check finds each way a fence line can fail to: a fence with no language,
/// in a language the build does not know, in a runnable language with no decision, with a word
/// that is no attribute, with two decisions that exclude each other, with a file outside the
/// block's directory, a group of one block, and an attribute that cannot be read. Catches a block
/// added to a page with a bare fence the build would not know what to do with.
#[test]
fn every_fence_has_a_decision() {
    let pages = pages();
    assert!(pages.iter().any(|(name, _, _)| name == "README.md"));
    let mut runs = 0;
    for (name, _, text) in &pages {
        assert_eq!(fence_problems(name, text), Vec::<String>::new());
        let read = fences(text)
            .into_iter()
            .filter_map(|(_, info)| read_info(&info).ok());
        runs += read.filter(|info| info.has("run")).count();
    }
    assert!(runs > 0, "no block of the pages runs");
    let wrong = [
        ("```\nx\n```\n", "a fence with no language"),
        (
            "```cobol\nx\n```\n",
            "`cobol` is not a language the build knows",
        ),
        (
            "```sh\nls\n```\n",
            "a `sh` block says none of run, file=, group= and ignore (reason)",
        ),
        (
            "```text run\nx\n```\n",
            "a `text` block makes no claim and takes no attribute",
        ),
        (
            "```sh rnu\nls\n```\n",
            "`rnu` is not an attribute of a `sh` block",
        ),
        (
            "```sh fragment\nls\n```\n",
            "`fragment` is not an attribute of a `sh` block",
        ),
        (
            "```sh run ignore (needs a live server)\nls\n```\n",
            "a block is run, written to a file or ignored: one of them",
        ),
        (
            "```toml run file=a.toml\nx = 1\n```\n",
            "a block is run, written to a file or ignored: one of them",
        ),
        (
            "```toml file=a.toml ignore (needs a live server)\nx = 1\n```\n",
            "a block is run, written to a file or ignored: one of them",
        ),
        (
            "```toml file=/etc/a.toml\nx = 1\n```\n",
            "file=/etc/a.toml is not a path inside the block's directory",
        ),
        (
            "```toml file=../a.toml\nx = 1\n```\n",
            "file=../a.toml is not a path inside the block's directory",
        ),
        (
            "```sh group=alone\nls\n```\n",
            "group=alone has no other block",
        ),
        (
            "```sh ignore needs a live server\nls\n```\n",
            "`ignore` needs its reason in parentheses",
        ),
        (
            "```sh ignore\nls\n```\n",
            "`ignore` needs its reason in parentheses",
        ),
        (
            "```sh ignored\nls\n```\n",
            "`ignored` is not an attribute of a `sh` block",
        ),
        (
            "```sh ignore (needs a live server\nls\n```\n",
            "`ignore` needs its reason in parentheses",
        ),
        (
            "```sh ignore (needs a live server) ignore (needs a live server)\nls\n```\n",
            "`ignore` is given twice",
        ),
        (
            "```sh mode=x\nls\n```\n",
            "`mode=x` is not an attribute of a fence",
        ),
        (
            "```sh group=\nls\n```\n",
            "`group=` is empty or given twice",
        ),
        (
            "```toml file=a.toml file=b.toml\nx = 1\n```\n",
            "`file=b.toml` is empty or given twice",
        ),
    ];
    for (page, why) in wrong {
        assert_eq!(
            fence_problems("page.md", page),
            vec![format!("page.md:1: {why}")],
            "{page}"
        );
    }
    let right = concat!(
        "```sh group=g\nprintf x > a.toml\n```\n\n",
        "```toml file=a.toml group=g\nx = 1\n```\n\n",
        "```toml fragment linux run\nx = 1\n```\n\n",
        "```sh ignore(needs a live server)\nls\n```\n\n",
        "```message\nwhat the program says\n```\n",
    );
    assert_eq!(fence_problems("page.md", right), Vec::<String>::new());
}

/// Asserts that no page of the README or the guide has a `mermaid` block, and that the check finds
/// one: a picture is a `diagram` block. Catches a diagram that GitHub draws and the site cannot.
#[test]
fn no_mermaid_fence_remains() {
    for (name, _, text) in pages() {
        assert_eq!(mermaid_fences(&name, &text), Vec::<String>::new());
    }
    let page = "# A\n\n```mermaid\ngraph TD\n```\n\n```diagram\nalt: a box\n```\n";
    assert_eq!(
        mermaid_fences("page.md", page),
        vec!["page.md:3: a mermaid block: draw it as a diagram block".to_owned()]
    );
}

/// Asserts that every link of the README and of the guide into an `examples/` directory names a
/// file that exists, and that the check finds one that does not: a link with an anchor is read
/// without it, and a link on the web, a link in a fenced block and a link to anything else are not
/// looked at. Catches an example moved out of a page whose link names a file that is not there.
#[test]
fn linked_example_files_exist() {
    let mut checked = 0;
    for (name, dir, text) in pages() {
        let (links, problems) = missing_examples(&name, &dir, &text);
        assert_eq!(problems, Vec::<String>::new());
        checked += links;
    }
    assert!(checked > 0, "no link into an examples directory was found");
    let page = concat!(
        "See [the file](examples/cache-hot-cold.md#the-file), [no file](examples/none/x.toml),\n",
        "[the web](https://example.com/examples/x) and [a page](configuration.md).\n",
        "```text\n[in a block](examples/none/y.toml)\n```\n",
    );
    assert_eq!(
        missing_examples("page.md", &docs_dir(), page),
        (
            2,
            vec!["page.md:1: the link examples/none/x.toml names no file".to_owned()]
        )
    );
}

/// Asserts that every reason of an `ignore` of the README and of the guide has 8 to 160
/// characters, counted as characters, not bytes, and that the check finds one of 7 and one of 161,
/// and an empty one. Catches an `ignore` whose reason says nothing, or a paragraph in a fence line.
#[test]
fn ignore_reasons_are_8_to_160_chars() {
    let mut reasons = 0;
    for (name, _, text) in pages() {
        for (line, info) in fences(&text) {
            let read = read_info(&info).expect("the fence line is read");
            if let Some(reason) = read.ignore {
                assert_eq!(reason_problem(&reason), None, "{name}:{line}");
                reasons += 1;
            }
        }
    }
    assert!(reasons > 0, "no block of the pages is ignored");
    for (chars, problem) in [(0, true), (7, true), (8, false), (160, false), (161, true)] {
        let reason = "é".repeat(chars);
        assert_eq!(
            reason_problem(&reason).is_some(),
            problem,
            "{chars} characters"
        );
        let fence = format!("```sh ignore ({reason})\nls\n```\n");
        assert_eq!(
            fence_problems("page.md", &fence).is_empty(),
            !problem,
            "{chars}"
        );
    }
    assert_eq!(
        reason_problem("seven c"),
        Some("the reason of `ignore` has 7 characters, not 8 to 160".to_owned())
    );
}
