//! The test of the cookbook (`tierstore-docs-cookbook NODE PAGE DIR`): one example of
//! `crates/tierstore/examples/cookbook`, run as its page of `crates/tierstore/docs/cookbook` says.
//!
//! `NODE` is a `tierstore` binary, `PAGE` the example's page and `DIR` the example's directory. The
//! page holds the node file, its first ```` ```toml ```` block; `DIR` holds the key files the page
//! installs (`*.key`) and `expected.txt`, the program's output written by hand. The program is the
//! one this library compiles from `examples/cookbook/<page>/main.rs` for the page's name.
//!
//! The page writes for a reader's machine. The test runs it with two things put in place of the
//! reader's and nothing else changed: the directory `/srv/tierstore-example` is a directory of the
//! scratch directory it is given, and the node's address `127.0.0.1:9400` is a free port of
//! loopback (`127.0.0.1:0` in the node file, and for the program the address the node's start line
//! names). It makes the directories the node file gives the tiers, copies the key files there,
//! starts `NODE --config FILE`, runs the program with the node's endpoint and the key file the
//! page passes it, stops the node, and compares what the program printed with `expected.txt`, byte
//! for byte. It reads `expected.txt` and never writes it.

use std::error::Error;
use std::ffi::OsString;
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::pin::Pin;
use std::process::{Child, Command, Stdio};

use crate::{EXPECTED, read, say};

/// The reader's directory, which the test replaces with a directory of its scratch directory.
const ROOT: &str = "/srv/tierstore-example";

/// The node's address on the reader's machine, as the node file gives it.
const NODE: &str = "\"127.0.0.1:9400\"";

/// A program of the cookbook: its `run` with the arguments, writing what it prints to the buffer.
type Program = for<'a> fn(Vec<String>, &'a mut Vec<u8>) -> Pin<Box<dyn Future<Output = Ran> + 'a>>;

/// What a program's `run` returns.
type Ran = Result<(), Box<dyn Error>>;

/// For each `(page, module, key file, path)`: the program of `examples/cookbook/<page>/main.rs`
/// of the `tierstore` crate read in as a module, and the key file of `DIR` its page runs it with.
macro_rules! programs {
    ($(($page:literal, $module:ident, $key:literal, $path:literal)),* $(,)?) => {
        $(
            #[path = $path]
            #[expect(dead_code, reason = "the test runs the program's `run`; `main` is the program's own")]
            mod $module;

            fn $module(args: Vec<String>, out: &mut Vec<u8>) -> Pin<Box<dyn Future<Output = Ran> + '_>> {
                Box::pin($module::run(args, out))
            }
        )*

        /// The pages of the cookbook: each with the key file its program signs with, and the program.
        const PROGRAMS: &[(&str, &str, Program)] = &[$(($page, $key, $module)),*];
    };
}

programs! {
    ("ci-cache", ci_cache, "ci.key", "../../tierstore/examples/cookbook/ci-cache/main.rs"),
    ("create-only-puts", create_only_puts, "access.key", "../../tierstore/examples/cookbook/create-only-puts/main.rs"),
    ("multipart-upload", multipart_upload, "access.key", "../../tierstore/examples/cookbook/multipart-upload/main.rs"),
    ("put-and-get", put_and_get, "access.key", "../../tierstore/examples/cookbook/put-and-get/main.rs"),
    ("range-reads", range_reads, "access.key", "../../tierstore/examples/cookbook/range-reads/main.rs"),
}

/// `tierstore-docs-cookbook NODE PAGE DIR`, with `scratch` a directory of its own: writes why the
/// example failed to `out`. The exit status is 0 when the program printed `expected.txt`, 1 when
/// it did not or could not run, 2 when the arguments are not three.
pub fn cookbook(args: &[OsString], scratch: &Path, out: &mut dyn Write) -> u8 {
    let [node, page, dir] = args else {
        say(out, "usage: tierstore-docs-cookbook NODE PAGE DIR\n");
        return 2;
    };
    match example(Path::new(node), Path::new(page), Path::new(dir), scratch) {
        Ok(()) => 0,
        Err(why) => {
            say(
                out,
                &format!("{}: {}\n", Path::new(page).display(), why.trim_end()),
            );
            1
        }
    }
}

/// Runs the example of `page` and `dir` against the node `node` in `scratch`.
fn example(node: &Path, page: &Path, dir: &Path, scratch: &Path) -> Result<(), String> {
    let name = page.file_stem().unwrap_or_default().to_string_lossy();
    let found = PROGRAMS.iter().find(|(p, ..)| *p == name);
    let (_, key, program) = found.ok_or_else(|| format!("no program is called {name}"))?;
    let file = node_file(&read(page)?).ok_or("the page has no ```toml block, the node file")?;
    let expected = read(&dir.join(EXPECTED))?;

    let root = scratch.join(&*name);
    let root_text = root.to_string_lossy();
    for path in dirs(&file) {
        made(std::fs::create_dir_all(root.join(path)), &root)?;
    }
    for entry in made(std::fs::read_dir(dir), dir)? {
        let from = made(entry, dir)?.path();
        if from.extension().is_some_and(|e| e == "key") {
            let to = root.join(from.file_name().unwrap_or_default());
            made(std::fs::copy(&from, &to), &to)?;
            let private = std::fs::Permissions::from_mode(0o600);
            made(std::fs::set_permissions(&to, private), &to)?;
        }
    }
    let config = root.join("tierstore.toml");
    let text = file.replace(ROOT, &root_text);
    made(
        std::fs::write(&config, text.replace(NODE, "\"127.0.0.1:0\"")),
        &config,
    )?;

    let node = Node::start(node, &config)?;
    let endpoint = format!("http://{}", node.address);
    let mut printed = Vec::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let runtime = runtime.map_err(|why| format!("cannot start a runtime: {why}"))?;
    let args = vec![endpoint, format!("{root_text}/{key}")];
    let ran = runtime.block_on(program(args, &mut printed));
    drop(node);
    ran.map_err(|why| format!("the program failed: {why:?}"))?;
    let printed = String::from_utf8_lossy(&printed);
    let at = dir.join(EXPECTED);
    let differs = format!(
        "the program printed\n{printed}and {} holds\n{expected}",
        at.display()
    );
    (printed == expected).then_some(()).ok_or(differs)
}

/// The node file of a page: the text of its first ```` ```toml ```` block.
fn node_file(page: &str) -> Option<String> {
    let (_, rest) = page.split_once("\n```toml\n")?;
    let (file, _) = rest.split_once("\n```\n")?;
    Some(format!("{file}\n"))
}

/// The directories of the reader's machine that the node file gives a tier as its `path`, each as
/// a path below [`ROOT`]: the page's commands make them before the node starts.
fn dirs(file: &str) -> Vec<&str> {
    let values = file.lines().filter_map(|line| line.split_once('='));
    let paths = values.filter(|(key, _)| key.trim() == "path");
    let below = paths.filter_map(|(_, value)| value.trim().trim_matches('"').strip_prefix(ROOT));
    below.map(|path| path.trim_start_matches('/')).collect()
}

/// A node started on a file: stopped when dropped.
struct Node {
    child: Child,
    /// The address of the S3 front, as the start line names it (`listen=ADDRESS`).
    address: String,
}

impl Node {
    /// Starts `program --config config` and reads its start line from its standard output; the
    /// rest of that output is read and dropped until it ends, so the node never blocks on it.
    fn start(program: &Path, config: &Path) -> Result<Node, String> {
        let mut command = Command::new(program);
        command.arg("--config").arg(config);
        let spawned = command.stdin(Stdio::null()).stdout(Stdio::piped()).spawn();
        let mut child = made(spawned, program)?;
        let stdout = child
            .stdout
            .take()
            .ok_or("the node has no standard output")?;
        let mut stdout = BufReader::new(stdout);
        let mut line = String::new();
        let started = stdout.read_line(&mut line).map(|_| line.split_whitespace());
        let address = started
            .ok()
            .and_then(|mut w| w.find_map(|w| w.strip_prefix("listen=")));
        let address = address.and_then(|a| a.split(',').next()).map(str::to_owned);
        let node = Node {
            child,
            address: address.unwrap_or_default(),
        };
        if node.address.is_empty() {
            return Err(format!(
                "the node printed no start line with listen=, but {line:?}"
            ));
        }
        std::thread::spawn(move || std::io::copy(&mut stdout, &mut std::io::sink()));
        Ok(node)
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        // A node that already ended cannot be stopped, and has nothing more to say.
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// `result`, or the line that says it failed at `path`.
fn made<T>(result: std::io::Result<T>, path: &Path) -> Result<T, String> {
    result.map_err(|why| format!("{}: {why}", path.display()))
}
