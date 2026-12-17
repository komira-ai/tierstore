//! The test of the page of trees (`tierstore-docs-trees NODE PAGE FILE FOLDERS`): the
//! `tierstore tree` commands of `crates/tierstore/docs/trees.md`, run as the page writes them
//! against a node, and what each prints held to what the page shows.
//!
//! `NODE` is a `tierstore` binary, `PAGE` the page, `FILE` the package's node file
//! (`packaging/config.toml`, which the page's commands read, as they are given no `--config`) and
//! `FOLDERS` the directory of the folders the page puts (`crates/tierstore/examples/trees`).
//!
//! **Transcripts.** A transcript of the page is a ```` ```text ```` block whose first line starts
//! with `$ `. Each of its lines that starts with `$ ` is a command, and the lines after it, up to
//! the next command or the end of the block, are what that command prints: its standard output,
//! then its standard error. A transcript whose commands all start with `tierstore tree ` is run
//! here, each command in page order. One whose commands all start with `sudo tierstore mount ` or
//! `sudo tierstore unmount ` needs root and `/dev/fuse`: the integration test
//! `mount_verb_integration` of the `tierstore` crate runs it. Any other transcript is refused, so
//! that no transcript of the page is left that no test runs; so is a page with no transcript of
//! `tierstore tree`.
//!
//! **What is put in place of the reader's machine**, and nothing else:
//!
//! - the node file at its default path is a copy of `FILE` in the scratch directory, given to
//!   each command as `--config` after its two words `tree <verb>`;
//! - each absolute path of that file is the same path under the scratch directory; a path of a
//!   key named `*key_file`, `*key_files` or `credentials_file` is a key file the test writes there
//!   (two lines, an id and a secret, mode 0600), and any other path is a directory it makes;
//! - the S3 store of `cold_store.endpoint` is the loopback service of `objstore_s3::s3::fake`,
//!   which refuses every request not signed with the key of `cold_store.credentials_file`;
//! - the node's cache, `local_cache.budget`, holds 1 GiB: a node refuses a budget larger than the
//!   disk its cache is on, and the file's is that of a server's disk;
//! - the node serves its `s3` interface alone, on a free port of loopback (the node is started on
//!   port 0, and the commands are given a copy of the file naming the port its start line names):
//!   its `fs` and `mount-provider` interfaces need root and `/dev/fuse`, and no `tree` command
//!   reads them.
//!
//! Each command runs in a copy of `FOLDERS`, in page order, must exit 0, and must print the lines
//! the page shows, byte for byte, but for the time of a line's `kept until <time>`: the page shows
//! the time of one run of a put with `--ttl`, so the time printed must be, to the second, the
//! expiry of the root that the put wrote for the tree whose id it printed,
//! `<folder>roots/<id>/<expiry>` in the store. Every command runs, and each that fails or prints
//! something else is named.

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use objstore_s3::s3::fake::FakeS3;
use toml::{Table, Value};

use crate::cookbook::{Node, made};
use crate::{read, say};

/// What starts a command of a transcript.
const PROMPT: &str = "$ ";

/// What starts each command of a transcript this test runs.
const TREE: &str = "tierstore tree ";

/// What starts each command of a transcript the integration test of the mount runs.
const MOUNT: [&str; 2] = ["sudo tierstore mount ", "sudo tierstore unmount "];

/// What comes before the time a put keeps its tree until.
const KEPT: &str = "kept until ";

/// The form of a time a put prints, each digit a `0`; it also stands for such a time where two
/// outputs are compared.
const TIME: &str = "0000-00-00T00:00:00Z";

/// The budget of the node's cache in place of the file's: a node refuses one larger than its disk.
const CACHE_BUDGET: &str = "1GiB";

/// The usage line of [`trees`].
const USAGE: &str = "usage: tierstore-docs-trees NODE PAGE FILE FOLDERS\n";

/// A command of a transcript, its page line, and what the page shows it prints.
struct Step {
    line: usize,
    command: String,
    shown: String,
}

/// `tierstore-docs-trees NODE PAGE FILE FOLDERS`, with `scratch` a directory of its own: writes
/// why the page failed to `out`, naming each command that failed or printed something else. The
/// exit status is 0 when every command printed what the page shows, 1 when one did not or could
/// not run, 2 when the arguments are not four.
pub fn trees(args: &[OsString], scratch: &Path, out: &mut dyn Write) -> u8 {
    let [node, page, file, folders] = args else {
        say(out, USAGE);
        return 2;
    };
    let paths @ [_, page, _, _] = [node, page, file, folders].map(Path::new);
    match run(paths, scratch) {
        Ok(()) => 0,
        Err(why) => {
            say(out, &format!("{}: {}\n", page.display(), why.trim_end()));
            1
        }
    }
}

/// Runs the `tierstore tree` transcripts of the page against the node, as [`trees`] says.
fn run([node, page, file, folders]: [&Path; 4], scratch: &Path) -> Result<(), String> {
    let mut steps = Vec::new();
    for transcript in transcripts(&read(page)?) {
        steps.extend(runs_here(transcript)?);
    }
    if steps.is_empty() {
        return Err("the page has no transcript of `tierstore tree` commands".to_owned());
    }
    // Absolute, as the commands run in another directory.
    let node = &made(std::path::absolute(node), node)?;
    let root = made(std::path::absolute(scratch.join("trees")), scratch)?;
    let work = root.join("work");
    copy_tree(folders, &work)?;
    let text = read(file)?;
    let mut table: Table = text
        .parse()
        .map_err(|why| format!("{}: {why}", file.display()))?;
    let front = s3_params(&mut table).ok_or("the node file has not one s3 interface")?;
    front.insert("addresses".to_owned(), vec!["127.0.0.1:0"].into());
    let mut keys = Vec::new();
    for (name, value) in &mut table {
        rebase(name, value, &root, &mut keys)?;
    }
    let mut cold = None;
    for (index, (name, path)) in keys.iter().enumerate() {
        let key = (
            format!("AKIDTREES{index}"),
            format!("secret-of-the-trees-page-{index}"),
        );
        let private = std::fs::Permissions::from_mode(0o600);
        made(
            std::fs::write(path, format!("{}\n{}\n", key.0, key.1)),
            path,
        )?;
        made(std::fs::set_permissions(path, private), path)?;
        cold = cold.or((name == "credentials_file").then_some(key));
    }
    let (id, secret) = cold.ok_or("the node file gives its cold_store no credentials_file")?;

    // The store's service runs on the runtime's workers, so that it answers the node while this
    // thread waits for the node and for each command, and stops with the runtime, after the node.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build();
    let runtime = runtime.map_err(|why| format!("cannot start a runtime: {why}"))?;
    let store = runtime.block_on(FakeS3::start());
    store.require_credentials(&id, &secret);
    let cold_store = table.get_mut("cold_store").and_then(Value::as_table_mut);
    let cold_store = cold_store.ok_or("the node file has no [cold_store] table")?;
    cold_store.insert("endpoint".to_owned(), store.endpoint().into());
    let cache = table.get_mut("local_cache").and_then(Value::as_table_mut);
    let cache = cache.ok_or("the node file has no [local_cache] table")?;
    cache.insert("budget".to_owned(), CACHE_BUDGET.into());
    let started = root.join("node.toml");
    made(std::fs::write(&started, table.to_string()), &started)?;
    let running = Node::start(node, &started)?;
    let front = s3_params(&mut table).ok_or("the node file has not one s3 interface")?;
    front.insert(
        "addresses".to_owned(),
        vec![running.address.as_str()].into(),
    );
    let config = root.join("config.toml");
    made(std::fs::write(&config, table.to_string()), &config)?;
    let failed = steps
        .iter()
        .filter_map(|step| step.run(node, &config, &work, &store).err());
    let failed: Vec<String> = failed.collect();
    drop(running);
    drop(runtime);
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("\n"))
    }
}

/// The transcripts of `page`, each the commands of one block in page order.
fn transcripts(page: &str) -> Vec<Vec<Step>> {
    let mut found = Vec::new();
    let mut lines = page.lines().zip(1..);
    while let Some((fence, _)) = lines.next() {
        if !fence.starts_with("```") {
            continue;
        }
        let block: Vec<_> = lines.by_ref().take_while(|(l, _)| *l != "```").collect();
        let first = block.first().map_or("", |(line, _)| line);
        if fence != "```text" || !first.starts_with(PROMPT) {
            continue;
        }
        let mut steps: Vec<Step> = Vec::new();
        for (text, line) in block {
            match text.strip_prefix(PROMPT) {
                Some(command) => steps.push(Step {
                    line,
                    command: command.to_owned(),
                    shown: String::new(),
                }),
                // Not the first line: that is a command.
                None => steps
                    .last_mut()
                    .into_iter()
                    .for_each(|step| step.shown.push_str(&format!("{text}\n"))),
            }
        }
        found.push(steps);
    }
    found
}

/// The commands of `transcript` this test runs: all of them, when they are all `tierstore tree`
/// commands, and none when they are all the commands of the mount, which another test runs.
///
/// # Errors
/// Any other transcript, named by the page line of its first command.
fn runs_here(transcript: Vec<Step>) -> Result<Vec<Step>, String> {
    let all = |starts: &[&str]| {
        let begins = |step: &Step| starts.iter().any(|s| step.command.starts_with(s));
        transcript.iter().all(begins)
    };
    if all(&[TREE]) {
        return Ok(transcript);
    }
    if all(&MOUNT) {
        return Ok(Vec::new());
    }
    let line = transcript.first().map_or(0, |step| step.line);
    Err(format!(
        "line {line}: a transcript whose commands are not all `{TREE}...` nor all `{}...` or `{}...`, so no test runs it",
        MOUNT[0], MOUNT[1]
    ))
}

impl Step {
    /// Runs the command in `work` with the node file `config`, the node's store being `store`, and
    /// holds what it printed to what the page shows.
    fn run(&self, node: &Path, config: &Path, work: &Path, store: &FakeS3) -> Result<(), String> {
        let words: Vec<&str> = self.command.split_whitespace().skip(1).collect();
        let (verb, rest) = words.split_at(words.len().min(2));
        let mut command = Command::new(node);
        command.args(verb).arg("--config").arg(config).args(rest);
        let output = made(command.current_dir(work).output(), node)?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let printed = format!("{stdout}{}", String::from_utf8_lossy(&output.stderr));
        let (line, command, shown) = (self.line, &self.command, &self.shown);
        if !output.status.success() {
            return Err(format!(
                "line {line}: `{command}` ended with {}, printing\n{printed}",
                output.status
            ));
        }
        // The expiry, in seconds, of the latest root of the tree whose id is the first line of the
        // output, if it is a put's.
        let roots = format!("roots/{}/", stdout.lines().next().unwrap_or_default());
        let expiry = store.keys().into_iter().filter_map(|key| {
            let (_, name) = key.split_once(&roots)?;
            name.parse::<u64>().ok()
        });
        let expiry = expiry.max().map(|millis| millis / 1000);
        let differs =
            format!("line {line}: `{command}` printed\n{printed}and the page shows\n{shown}");
        let printed = masked(&printed, |time| Some(time) == expiry);
        (printed == masked(shown, |_| true))
            .then_some(())
            .ok_or(differs)
    }
}

/// `text` with each time after [`KEPT`] for which `masks` holds put as [`TIME`], each line ending
/// in a newline.
fn masked(text: &str, masks: impl Fn(u64) -> bool) -> String {
    let line = |line: &str| {
        let time = line
            .split_once(KEPT)
            .filter(|(_, time)| epoch(time).is_some_and(&masks));
        time.map_or_else(
            || format!("{line}\n"),
            |(head, _)| format!("{head}{KEPT}{TIME}\n"),
        )
    };
    text.lines().map(line).collect()
}

/// The seconds since 1970 of a time in the form a put prints it, `2026-12-24T09:30:00Z`.
fn epoch(text: &str) -> Option<u64> {
    let form: String = text
        .chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect();
    let number = |from: usize, to: usize| text.get(from..to)?.parse::<u64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    // The days since 1970 of the date, counted in the civil calendar from a year 0 that starts in
    // March, so that the day a leap year adds is the last of its year.
    let year = year.checked_sub(u64::from(month <= 2))?;
    let (era, of_era) = (year / 400, year % 400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    let days = days.checked_sub(719_469)?;
    (form == TIME).then_some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// The `params` of the one `s3` interface of the node file `table`, once the file's other
/// interfaces are gone; `None` when it has not one, with its params a table.
fn s3_params(table: &mut Table) -> Option<&mut Table> {
    let interfaces = table.get_mut("interface")?.as_array_mut()?;
    interfaces.retain(|i| i.get("type").and_then(Value::as_str) == Some("s3"));
    match interfaces.as_mut_slice() {
        [s3] => s3.get_mut("params")?.as_table_mut(),
        _ => None,
    }
}

/// Makes each absolute path of `value`, the value of the key `name` of the node file, the same
/// path under `root`: the parent of a key file's path, which goes to `keys` with the key's name,
/// or the directory of any other path, made there.
fn rebase(
    name: &str,
    value: &mut Value,
    root: &Path,
    keys: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    match value {
        Value::String(text) if text.starts_with('/') => {
            let path = root.join(text.trim_start_matches('/'));
            let key = ["key_file", "key_files", "credentials_file"].map(|end| name.ends_with(end));
            let dir = if key.contains(&true) {
                keys.push((name.to_owned(), path.clone()));
                path.parent().unwrap_or(root)
            } else {
                &path
            };
            made(std::fs::create_dir_all(dir), dir)?;
            *text = path.to_string_lossy().into_owned();
        }
        Value::Array(values) => {
            for value in values {
                rebase(name, value, root, keys)?;
            }
        }
        Value::Table(table) => {
            for (name, value) in table {
                rebase(name, value, root, keys)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Copies the folder `from`, its files and folders at any depth, to `to`.
fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    made(std::fs::create_dir_all(to), to)?;
    for entry in made(std::fs::read_dir(from), from)? {
        let entry = made(entry, from)?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        if source.is_dir() {
            copy_tree(&source, &target)?;
        } else {
            made(std::fs::copy(&source, &target), &source)?;
        }
    }
    Ok(())
}
