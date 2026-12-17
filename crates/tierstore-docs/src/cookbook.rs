//! The test of the cookbook (`tierstore-docs-cookbook NODE PAGE DIR`): one example of
//! `crates/tierstore/examples/cookbook`, run as its page of `crates/tierstore/docs/cookbook` says.
//!
//! `NODE` is a `tierstore` binary, `PAGE` the example's page and `DIR` the example's directory. The
//! page holds the node file, its first ```` ```toml ```` block, and the program's command line,
//! the line of its commands with `cargo run -- `; `DIR` holds the key files the page installs
//! (`*.key`) and `expected.txt`, the program's output written by hand. The program is the one this
//! library compiles from `examples/cookbook/<page>/main.rs` for the page's name.
//!
//! The page writes for a reader's machine. The test runs it with three things put in place of the
//! reader's and nothing else changed: the directory `/srv/tierstore-example` is a directory of the
//! scratch directory it is given; the node's address `127.0.0.1:9400` is a free port of loopback
//! (`127.0.0.1:0` in the node file, and for the program the address the node's start line names);
//! and the S3 store at `http://127.0.0.1:9000`, which a page whose node reads a bucket asks the
//! reader for, is the loopback S3 service of `objstore_s3::s3::fake`, started on a free port of
//! loopback and refusing every request not signed with the key of the node file's
//! `credentials_file`. It makes the directories the node file gives the tiers, copies the key
//! files there, starts `NODE --config FILE`, runs the program with the arguments of its command
//! line, stops the node, and compares what the program printed with `expected.txt`, byte for byte.
//! It reads `expected.txt` and never writes it.

use std::error::Error;
use std::ffi::OsString;
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::pin::Pin;
use std::process::{Child, Command, Stdio};

use objstore_s3::s3::fake::FakeS3;

use crate::{EXPECTED, read, say};

/// The reader's directory, which the test replaces with a directory of its scratch directory.
const ROOT: &str = "/srv/tierstore-example";

/// The node's address on the reader's machine, as the node file and the command line give it.
const NODE: &str = "127.0.0.1:9400";

/// The S3 store on the reader's machine that a node of a page reads a bucket of.
const STORE: &str = "http://127.0.0.1:9000";

/// What comes before the program's arguments on its command line.
const COMMAND: &str = "cargo run -- ";

/// A program of the cookbook: its `run` with the arguments, writing what it prints to the buffer.
type Program = for<'a> fn(Vec<String>, &'a mut Vec<u8>) -> Pin<Box<dyn Future<Output = Ran> + 'a>>;

/// What a program's `run` returns.
type Ran = Result<(), Box<dyn Error>>;

/// For each `(page, module, path)`: the program of `examples/cookbook/<page>/main.rs` of the
/// `tierstore` crate read in as a module.
macro_rules! programs {
    ($(($page:literal, $module:ident, $path:literal)),* $(,)?) => {
        $(
            #[path = $path]
            #[expect(dead_code, reason = "the test runs the program's `run`; `main` is the program's own")]
            mod $module;

            fn $module(args: Vec<String>, out: &mut Vec<u8>) -> Pin<Box<dyn Future<Output = Ran> + '_>> {
                Box::pin($module::run(args, out))
            }
        )*

        /// The pages of the cookbook, each with its program.
        const PROGRAMS: &[(&str, Program)] = &[$(($page, $module)),*];
    };
}

programs! {
    ("ci-cache", ci_cache, "../../tierstore/examples/cookbook/ci-cache/main.rs"),
    ("content-addressed-cache", content_addressed_cache, "../../tierstore/examples/cookbook/content-addressed-cache/main.rs"),
    ("create-only-puts", create_only_puts, "../../tierstore/examples/cookbook/create-only-puts/main.rs"),
    ("disk-in-front-of-a-bucket", disk_in_front_of_a_bucket, "../../tierstore/examples/cookbook/disk-in-front-of-a-bucket/main.rs"),
    ("metrics-scrape", metrics_scrape, "../../tierstore/examples/cookbook/metrics-scrape/main.rs"),
    ("multipart-upload", multipart_upload, "../../tierstore/examples/cookbook/multipart-upload/main.rs"),
    ("presigned-urls", presigned_urls, "../../tierstore/examples/cookbook/presigned-urls/main.rs"),
    ("put-and-get", put_and_get, "../../tierstore/examples/cookbook/put-and-get/main.rs"),
    ("range-reads", range_reads, "../../tierstore/examples/cookbook/range-reads/main.rs"),
    ("read-through-cache", read_through_cache, "../../tierstore/examples/cookbook/read-through-cache/main.rs"),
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
    let found = PROGRAMS.iter().find(|(p, _)| *p == name);
    let (_, program) = found.ok_or_else(|| format!("no program is called {name}"))?;
    let text = read(page)?;
    let file = node_file(&text).ok_or("the page has no ```toml block, the node file")?;
    let command = command_line(&text)
        .ok_or("the page has no line with `cargo run -- `, the program's command")?;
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

    // The store's service runs on the runtime's workers, so that it answers while this thread
    // waits for the node's start line, and stops with the runtime, after the node.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build();
    let runtime = runtime.map_err(|why| format!("cannot start a runtime: {why}"))?;
    let file = file.replace(ROOT, &root_text);
    let store = if file.contains(STORE) {
        Some(runtime.block_on(store(&file))?)
    } else {
        None
    };
    let store_endpoint = store.as_ref().map_or(STORE, FakeS3::endpoint);
    let config = root.join("tierstore.toml");
    let text = file.replace(STORE, store_endpoint);
    let text = text.replace(&format!("\"{NODE}\""), "\"127.0.0.1:0\"");
    made(std::fs::write(&config, text), &config)?;

    let node = Node::start(node, &config)?;
    let args = command.split_whitespace().map(|arg| {
        let arg = arg.replace(ROOT, &root_text).replace(STORE, store_endpoint);
        arg.replace(NODE, &node.address)
    });
    let mut printed = Vec::new();
    let ran = runtime.block_on(program(args.collect(), &mut printed));
    drop(node);
    drop(runtime);
    ran.map_err(|why| format!("the program failed: {why:?}"))?;
    let printed = String::from_utf8_lossy(&printed);
    let at = dir.join(EXPECTED);
    let differs = format!(
        "the program printed\n{printed}and {} holds\n{expected}",
        at.display()
    );
    (printed == expected).then_some(()).ok_or(differs)
}

/// The S3 store of the node file `file`, whose paths are already the scratch directory's: the
/// loopback service, refusing every request not signed with the key of the file's
/// `credentials_file` (two lines: the key id, the secret).
async fn store(file: &str) -> Result<FakeS3, String> {
    let mut keys = values(file, "credentials_file");
    let key_file = keys
        .next()
        .ok_or_else(|| format!("the node file gives the store at {STORE} no credentials_file"))?;
    let key = read(Path::new(key_file))?;
    let mut lines = key.lines();
    let (Some(id), Some(secret)) = (lines.next(), lines.next()) else {
        return Err(format!("{key_file}: not two lines, a key id and a secret"));
    };
    let store = FakeS3::start().await;
    store.require_credentials(id, secret);
    Ok(store)
}

/// The arguments of the program on the page `page`: what follows `cargo run -- ` on the first line
/// of its commands that has it.
fn command_line(page: &str) -> Option<&str> {
    page.lines()
        .find_map(|line| line.split_once(COMMAND))
        .map(|(_, args)| args)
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
    let below = values(file, "path").filter_map(|value| value.strip_prefix(ROOT));
    below.map(|path| path.trim_start_matches('/')).collect()
}

/// The values of the node file's lines that set `key` (`key = "value"`), in the file's order.
fn values<'a>(file: &'a str, key: &'a str) -> impl Iterator<Item = &'a str> {
    let lines = file.lines().filter_map(|line| line.split_once('='));
    let set = lines.filter(move |(name, _)| name.trim() == key);
    set.map(|(_, value)| value.trim().trim_matches('"'))
}

/// A node started on a file: stopped when dropped.
pub(crate) struct Node {
    child: Child,
    /// The address of the S3 front, as the start line names it (`listen=ADDRESS`).
    pub(crate) address: String,
}

impl Node {
    /// Starts `program --config config` and reads its start line from its standard output; the
    /// rest of that output is read and dropped until it ends, so the node never blocks on it.
    pub(crate) fn start(program: &Path, config: &Path) -> Result<Node, String> {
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
pub(crate) fn made<T>(result: std::io::Result<T>, path: &Path) -> Result<T, String> {
    result.map_err(|why| format!("{}: {why}", path.display()))
}
