//! A cookbook page, read as the test runs it: the `sh` block under its `## Commands`, which is the
//! script the test runs, and the files the page shows, which must be the example's own.
//!
//! The block is read line by line, in a fixed and small grammar; a line of any other shape is an
//! error naming the line, so a page cannot carry a command the test does not run:
//!
//! - `# ...` and an empty line: nothing.
//! - `mkdir -p <dir>...`: the directories.
//! - `printf '%s\n' <word>... > <file>`: the file, each word on a line of its own (a key file).
//! - `cat > <file> <<'EOF'`, the lines of the file, then `EOF`: the file (a JSON key file).
//! - `chmod 600 <file>`: the file readable by its owner alone.
//! - `tierstore --config <file> &`: the node, started on the node file the page shows.
//! - `cargo run -p tierstore-blackbox --example <name> -- <arg>...`: the program, once, last.

/// One command of the block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Mkdir(Vec<String>),
    Write { path: String, text: String },
    Private(String),
    Start { config: String },
    Run { example: String, args: Vec<String> },
}

/// The steps of the `sh` block under `## Commands` of `page`: the first block of that section.
pub fn commands_of(page: &str) -> Result<Vec<Step>, String> {
    let section = page
        .split_once("\n## Commands\n")
        .map(|(_, rest)| rest.split("\n## ").next().unwrap_or(rest))
        .ok_or("the page has no ## Commands section")?;
    let block = section
        .split_once("```sh\n")
        .and_then(|(_, rest)| rest.split_once("\n```"))
        .map(|(block, _)| block)
        .ok_or("the ## Commands section has no sh block")?;
    parse(block)
}

/// The steps of a block (module docs). The program must be run once, as the last step, after
/// the node was started once.
pub fn parse(block: &str) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    let mut lines = block.lines().enumerate();
    while let Some((at, line)) = lines.next() {
        let n = at + 1;
        let words: Vec<&str> = line.split_whitespace().collect();
        let step = match words.as_slice() {
            [] => continue,
            [first, ..] if first.starts_with('#') => continue,
            ["mkdir", "-p", dirs @ ..] if !dirs.is_empty() => {
                Step::Mkdir(dirs.iter().map(|d| (*d).to_owned()).collect())
            }
            ["printf", "'%s\\n'", rest @ ..] => match rest {
                [words @ .., ">", path] if !words.is_empty() => Step::Write {
                    path: (*path).to_owned(),
                    text: words.iter().map(|w| format!("{w}\n")).collect(),
                },
                _ => return Err(format!("line {n}: printf without words and a file: {line}")),
            },
            ["cat", ">", path, "<<'EOF'"] => {
                let mut text = String::new();
                loop {
                    match lines.next() {
                        Some((_, "EOF")) => break,
                        Some((_, body)) => {
                            text.push_str(body);
                            text.push('\n');
                        }
                        None => return Err(format!("line {n}: no EOF line ends the file")),
                    }
                }
                Step::Write {
                    path: (*path).to_owned(),
                    text,
                }
            }
            ["chmod", "600", path] => Step::Private((*path).to_owned()),
            ["tierstore", "--config", config, "&"] => Step::Start {
                config: (*config).to_owned(),
            },
            [
                "cargo",
                "run",
                "-p",
                "tierstore-blackbox",
                "--example",
                example,
                "--",
                args @ ..,
            ] => Step::Run {
                example: (*example).to_owned(),
                args: args.iter().map(|a| (*a).to_owned()).collect(),
            },
            _ => return Err(format!("line {n}: not a command the test runs: {line}")),
        };
        if let Some(word) = words.iter().find(|w| !plain(w)) {
            return Err(format!(
                "line {n}: {word} is not a plain word, which a shell reads as written: {line}"
            ));
        }
        steps.push(step);
    }
    let starts = steps
        .iter()
        .filter(|s| matches!(s, Step::Start { .. }))
        .count();
    let runs = steps
        .iter()
        .filter(|s| matches!(s, Step::Run { .. }))
        .count();
    if starts != 1 {
        return Err(format!(
            "the block starts the node {starts} times, not once"
        ));
    }
    if runs != 1 || !matches!(steps.last(), Some(Step::Run { .. })) {
        return Err(format!(
            "the block runs the program {runs} times, not once as its last command"
        ));
    }
    Ok(steps)
}

/// Whether `word` means the same to a shell as to the test: one of the grammar's own tokens, or
/// letters, digits and `/ . _ - : = % + ,` alone (no quote, `$`, `~`, glob, `;`, `|` or escape).
fn plain(word: &str) -> bool {
    ["'%s\\n'", ">", "&", "<<'EOF'"].contains(&word)
        || word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-:=%+,".contains(c))
}

/// The files of the example `example` that the page must show, each in a fence of its own that
/// names it: the node file, the program and its output.
pub fn shown_files(example: &str) -> [String; 3] {
    let dir = "crates/tierstore-blackbox/examples";
    [
        format!("```toml file={dir}/{example}.toml\n```"),
        format!("```rust file={dir}/{example}.rs\n```"),
        format!("```text file={dir}/{example}.out\n```"),
    ]
}

/// What is wrong with `page` as the page of `example`: a file it does not show.
pub fn missing_files(page: &str, example: &str) -> Vec<String> {
    shown_files(example)
        .into_iter()
        .filter(|fence| !page.contains(&format!("\n{fence}\n")))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: &str = "# the key\nmkdir -p /srv/a /srv/b\n\nprintf '%s\\n' id secret-0123456789 > /srv/a/access.key\nchmod 600 /srv/a/access.key\ncat > /srv/a/p.json <<'EOF'\n{\"a\": 1}\nEOF\ntierstore --config /srv/a/x.toml &\ncargo run -p tierstore-blackbox --example x -- http://127.0.0.1:9400 /srv/a/access.key\n";

    #[test]
    fn a_block_is_read_as_its_steps_in_order() {
        assert_eq!(
            parse(BLOCK).unwrap(),
            vec![
                Step::Mkdir(vec!["/srv/a".into(), "/srv/b".into()]),
                Step::Write {
                    path: "/srv/a/access.key".into(),
                    text: "id\nsecret-0123456789\n".into()
                },
                Step::Private("/srv/a/access.key".into()),
                Step::Write {
                    path: "/srv/a/p.json".into(),
                    text: "{\"a\": 1}\n".into()
                },
                Step::Start {
                    config: "/srv/a/x.toml".into()
                },
                Step::Run {
                    example: "x".into(),
                    args: vec!["http://127.0.0.1:9400".into(), "/srv/a/access.key".into()],
                },
            ]
        );
    }

    #[test]
    fn a_command_the_test_does_not_run_is_an_error_naming_its_line() {
        let with = |line: &str| BLOCK.replacen("chmod 600 /srv/a/access.key", line, 1);
        assert_eq!(
            parse(&with("curl http://127.0.0.1:9400/")).unwrap_err(),
            "line 5: not a command the test runs: curl http://127.0.0.1:9400/"
        );
        assert_eq!(
            parse(&with("chmod 644 /srv/a/access.key")).unwrap_err(),
            "line 5: not a command the test runs: chmod 644 /srv/a/access.key"
        );
        assert_eq!(
            parse(&with("mkdir -p")).unwrap_err(),
            "line 5: not a command the test runs: mkdir -p"
        );
        assert_eq!(
            parse(&with("printf '%s\\n' > /srv/a/k")).unwrap_err(),
            "line 5: printf without words and a file: printf '%s\\n' > /srv/a/k"
        );
        assert_eq!(
            parse(&with("mkdir -p \"/srv/a b\"")).unwrap_err(),
            "line 5: \"/srv/a is not a plain word, which a shell reads as written: mkdir -p \"/srv/a b\""
        );
        for word in [
            "$SECRET", "~/key", "'a", "*.key", "a;b", "a|b", "a\\b", "$(id)",
        ] {
            let line = format!("printf '%s\\n' id {word} > /srv/a/k");
            assert_eq!(
                parse(&with(&line)).unwrap_err(),
                format!(
                    "line 5: {word} is not a plain word, which a shell reads as written: {line}"
                ),
            );
        }
        assert_eq!(
            parse("cat > /srv/a/k <<'EOF'\nsecret\n").unwrap_err(),
            "line 1: no EOF line ends the file"
        );
    }

    #[test]
    fn the_node_is_started_once_and_the_program_runs_once_last() {
        let no_start = BLOCK.replace("tierstore --config /srv/a/x.toml &\n", "");
        assert_eq!(
            parse(&no_start).unwrap_err(),
            "the block starts the node 0 times, not once"
        );
        let twice = BLOCK.replace(
            "tierstore --config /srv/a/x.toml &\n",
            "tierstore --config /srv/a/x.toml &\ntierstore --config /srv/a/x.toml &\n",
        );
        assert_eq!(
            parse(&twice).unwrap_err(),
            "the block starts the node 2 times, not once"
        );
        let run_first = "cargo run -p tierstore-blackbox --example x -- a\ntierstore --config /srv/a/x.toml &\n";
        assert_eq!(
            parse(run_first).unwrap_err(),
            "the block runs the program 1 times, not once as its last command"
        );
        let no_run = "tierstore --config /srv/a/x.toml &\n";
        assert_eq!(
            parse(no_run).unwrap_err(),
            "the block runs the program 0 times, not once as its last command"
        );
    }

    #[test]
    fn the_block_is_the_first_sh_block_of_the_commands_section() {
        let page = format!(
            "# T\n\n## The file\n\n```sh\nnot this\n```\n\n## Commands\n\nRun:\n\n```sh\n{BLOCK}```\n\n## Limits\n"
        );
        assert_eq!(commands_of(&page).unwrap(), parse(BLOCK).unwrap());
        assert_eq!(
            commands_of("# T\n\n## Limits\n").unwrap_err(),
            "the page has no ## Commands section"
        );
        assert_eq!(
            commands_of("# T\n\n## Commands\n\nNone.\n\n## Limits\n\n```sh\nx\n```\n").unwrap_err(),
            "the ## Commands section has no sh block"
        );
    }

    #[test]
    fn a_page_must_show_the_node_file_the_program_and_its_output_of_its_own_example() {
        let all = shown_files("x").join("\n\n");
        let page = format!("# T\n\n{all}\n");
        assert_eq!(missing_files(&page, "x"), Vec::<String>::new());
        assert_eq!(
            missing_files(&page, "y").len(),
            3,
            "another example's files are not this one's"
        );
        let without_output = page.replace(".out\n```", ".txt\n```");
        assert_eq!(
            missing_files(&without_output, "x"),
            vec!["```text file=crates/tierstore-blackbox/examples/x.out\n```".to_owned()]
        );
    }
}
