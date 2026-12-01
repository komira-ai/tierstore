//! The commands of a cookbook page, run as they are written, against a local tierstore and a
//! local S3.
//!
//! The page writes for a reader's machine; the test runs the same commands with four things put
//! in place of the reader's, and nothing else changed:
//!
//! - the directory `/srv/tierstore-example` is a scratch directory of the test;
//! - the node's address `127.0.0.1:9400` is a free port: `127.0.0.1:0` in the node file, and in
//!   the program's arguments the address the node's start line names;
//! - the S3 service at `http://127.0.0.1:9000` (and a second at `http://127.0.0.1:9001`), which on
//!   the reader's machine is MinIO or another S3-compatible store, is the loopback S3 service of
//!   `objstore_s3::s3::fake`, which refuses every request not signed with the key the node file
//!   gives it;
//! - `tierstore` is this commit's binary (`cookbook-tierstore`).

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use objstore_s3::s3::fake::FakeS3;
use tierstore_testkit::dir::TestDir;
use tierstore_testkit::reaped::{Reaped, first_line, spawn};

use crate::commands::{Step, commands_of, missing_files};

/// The reader's directory, which the test replaces with its own.
pub const ROOT: &str = "/srv/tierstore-example";
/// The node's address on the reader's machine.
pub const NODE: &str = "127.0.0.1:9400";
/// The S3 services on the reader's machine.
pub const STORES: [&str; 2] = ["http://127.0.0.1:9000", "http://127.0.0.1:9001"];

/// The longest the test waits for the node's start line. It only stops a test whose node hangs;
/// no test asserts how long a start takes.
const SAFETY: Duration = Duration::from_secs(60);

/// The cookbook's directory: the programs, the node files and the outputs.
pub fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples")
}

/// The page of the guide named `page` (`docs/examples/<page>.md` of the `tierstore` crate).
pub fn page_text(page: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tierstore/docs/examples")
        .join(format!("{page}.md"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A page's commands run up to its program: the node running, the stores serving, and the
/// arguments the program is to be run with.
pub struct Rig {
    /// The example the page runs.
    pub example: String,
    /// The program's arguments, as the page gives them with this rig's places put in.
    pub args: Vec<String>,
    /// The S3 services, at `STORES[0]` and `STORES[1]` on the reader's machine: kept, so that
    /// they serve until the rig is dropped.
    _stores: [FakeS3; 2],
    _node: Reaped,
    _stdout: std::io::BufReader<std::process::ChildStdout>,
    /// Holds the scratch directory until the rig is dropped.
    _dir: TestDir,
}

impl Rig {
    /// Runs the commands of `page`, which must run `example` and show its files.
    pub async fn page(page: &str, example: &str) -> Rig {
        let text = page_text(page);
        assert_eq!(
            missing_files(&text, example),
            Vec::<String>::new(),
            "{page}.md"
        );
        let steps = commands_of(&text).unwrap_or_else(|e| panic!("{page}.md: {e}"));
        let stores = [FakeS3::start().await, FakeS3::start().await];
        let dir = TestDir::under(env!("CARGO_TARGET_TMPDIR"), page);
        let mut node = None;
        let mut run = None;
        for step in steps {
            match step {
                Step::Mkdir(dirs) => {
                    for d in dirs {
                        std::fs::create_dir_all(local(&dir, &d)).unwrap();
                    }
                }
                Step::Write { path, text } => std::fs::write(local(&dir, &path), text).unwrap(),
                Step::Private(path) => std::fs::set_permissions(
                    local(&dir, &path),
                    std::fs::Permissions::from_mode(0o600),
                )
                .unwrap(),
                Step::Start { config } => {
                    assert_eq!(
                        config,
                        format!("{ROOT}/{example}.toml"),
                        "{page}.md starts the node on a file that is not the node file it shows"
                    );
                    node = Some(start(&dir, &config, &stores));
                }
                Step::Run {
                    example: named,
                    args,
                } => run = Some((named, args)),
            }
        }
        let (node, stdout, address) = node.expect("the commands start the node");
        let (named, args) = run.expect("the commands run the program");
        assert_eq!(named, example, "{page}.md runs another example");
        let args = args
            .iter()
            .map(|a| {
                let a = a.replace(ROOT, &dir.path().to_string_lossy());
                let a = a.replace(NODE, &address);
                a.replace(STORES[0], stores[0].endpoint())
                    .replace(STORES[1], stores[1].endpoint())
            })
            .collect();
        Rig {
            example: named,
            args,
            _stores: stores,
            _node: node,
            _stdout: stdout,
            _dir: dir,
        }
    }

    /// The output the page shows for the program (`examples/<example>.out`).
    pub fn expected(&self) -> String {
        let path = examples_dir().join(format!("{}.out", self.example));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }
}

/// `path` of the reader's machine in the test's directory; any other path is refused, so that
/// a page never has the test write outside its scratch directory.
fn local(dir: &TestDir, path: &str) -> PathBuf {
    let rest = path
        .strip_prefix(ROOT)
        .unwrap_or_else(|| panic!("{path} is not under {ROOT}"));
    dir.path().join(rest.trim_start_matches('/'))
}

/// Starts the node on the node file the page shows (`examples/<name>.toml`), with the rig's
/// places put in, after giving each S3 service the key the file gives the node for it. Returns
/// the node, its stdout and its address.
fn start(
    dir: &TestDir,
    config: &str,
    stores: &[FakeS3; 2],
) -> (
    Reaped,
    std::io::BufReader<std::process::ChildStdout>,
    String,
) {
    let name = Path::new(config)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let shown = std::fs::read_to_string(examples_dir().join(&name))
        .unwrap_or_else(|e| panic!("{config} is not a node file of the cookbook ({name}): {e}"));
    let text = shown
        .replace(ROOT, &dir.path().to_string_lossy())
        .replace(&format!("\"{NODE}\""), "\"127.0.0.1:0\"")
        .replace(STORES[0], stores[0].endpoint())
        .replace(STORES[1], stores[1].endpoint());
    require_keys(&text, stores);
    let file = local(dir, config);
    std::fs::write(&file, text).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_cookbook-tierstore"));
    command
        .arg("--config")
        .arg(&file)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = spawn(&mut command, 3).unwrap();
    let stdout = child.stdout.take().unwrap();
    let (line, reader) = first_line(stdout, SAFETY).unwrap();
    let address = line
        .split_whitespace()
        .find_map(|w| w.strip_prefix("listen="))
        .unwrap_or_else(|| panic!("no listen= in the start line {line:?}"))
        .split(',')
        .next()
        .unwrap()
        .to_owned();
    (child, reader, address)
}

/// Makes each S3 service that a tier of the node file `text` reaches refuse every request not
/// signed with that tier's key (its `credentials_file`, two lines).
fn require_keys(text: &str, stores: &[FakeS3; 2]) {
    let file: toml::Table = toml::from_str(text).unwrap();
    for tier in ["hot_store", "cold_store"] {
        let Some(table) = file.get(tier).and_then(|t| t.as_table()) else {
            continue;
        };
        let (Some(endpoint), Some(key)) = (
            table.get("endpoint").and_then(|e| e.as_str()),
            table.get("credentials_file").and_then(|k| k.as_str()),
        ) else {
            continue;
        };
        let store = stores
            .iter()
            .find(|s| s.endpoint() == endpoint)
            .unwrap_or_else(|| panic!("{tier}.endpoint {endpoint} is not a store of the rig"));
        let key = std::fs::read_to_string(key)
            .unwrap_or_else(|e| panic!("{tier}.credentials_file {key}: {e}"));
        let mut lines = key.lines();
        store.require_credentials(lines.next().unwrap(), lines.next().unwrap());
    }
}
