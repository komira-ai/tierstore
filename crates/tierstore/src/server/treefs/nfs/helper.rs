//! The helper that runs the commands of the mount (`mount.rs`): a process of this program,
//! `tierstore command-helper`, started by the first command of a process (the look at the mount
//! of its start), which runs each command it is asked and answers what the command said.
//!
//! A program is started with the descriptors its output is read through, and macOS refuses to
//! start one with a descriptor of 10240 (`OPEN_MAX`) or more (`posix_spawn_file_actions_adddup2`
//! says `EBADF`), however many the process may open. The node holds a descriptor for each pack of
//! its cache that an attached tree names; a node of the farm's Macs held more than 10240, and from
//! then on every command it ran failed `Bad file descriptor`: its watch could not list the mounts,
//! nor `mount_nfs` make the mount again once it was gone. The helper's table of descriptors is its
//! own, and stays a handful long: it makes the pipes of each command, and its own numbers are
//! always low. The node only writes a line to the helper and reads one back, over the pipes made
//! when the helper started, so how many descriptors the node holds never decides whether a command
//! can be run.
//!
//! The protocol is one line each way, a word and a JSON object: `run {"argv":[...],"limit_ms":N}`
//! in, `ran {"ran":{...}}` (what [`Ran`] holds) or `ran {"failed":{"os":N,"message":"..."}}` out.
//! The helper runs one command at a time, with its limit and its kill as [`run_noting`] has them,
//! and so answers within the limit and [`REAP_WAIT`]; the node waits [`ANSWER_SLACK`] more, and a
//! helper that has not answered by then, or that ended, is killed and collected, and the next
//! command starts another. Lines that are not the protocol's are passed over, both ways. The helper
//! ends when its input ends: when the node lets it go ([`System`] dropped, as a stop or a hand-over
//! does), or when the node's process ends.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt as _;
use std::process::{Child, ChildStdin, Command, ExitCode, ExitStatus, Stdio};
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::mount::{REAP_WAIT, Ran, run_noting};

/// The verb of `tierstore` that is the helper: the node's own, not an operator's.
pub(in crate::server) const VERB: &str = "command-helper";

/// The word of a request.
const REQUEST: &str = "run ";

/// The word of an answer.
const ANSWER: &str = "ran ";

/// How much longer than the command's limit and [`REAP_WAIT`] the node waits for the answer.
const ANSWER_SLACK: Duration = Duration::from_secs(5);

/// How long a helper let go has to exit by itself, at the end of its input, before it is killed.
const END_WAIT: Duration = Duration::from_secs(5);

/// How often the let-go of a helper looks whether it has exited.
const END_LOOK_EVERY: Duration = Duration::from_millis(10);

/// A command to run: the program and its arguments, and its limit.
#[derive(Debug, Serialize, Deserialize)]
struct Request {
    argv: Vec<String>,
    limit_ms: u64,
}

/// What the helper answers.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    /// The command ran.
    Ran(Ran),
    /// It could not be run: the system's error number, if it gave one, and the message.
    Failed { os: Option<i32>, message: String },
}

/// The helper's process: `tierstore command-helper`, as the binary answers its verbs.
pub(in crate::server) fn main() -> ExitCode {
    let (input, output) = (std::io::stdin(), std::io::stdout());
    finished(serve(input.lock(), output.lock()))
}

/// The exit status of a helper whose serving ended with `served`: 0 at the end of its input, 1
/// with the reason on stderr when it could not read or answer.
fn finished(served: std::io::Result<()>) -> ExitCode {
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            tracing::error!("tierstore {VERB}: {why}");
            ExitCode::from(1)
        }
    }
}

/// Answers each request of `input` on `output`, until `input` ends.
///
/// # Errors
/// What reading `input` or writing `output` failed with.
pub(super) fn serve(input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
    for line in input.lines() {
        let line = line?;
        let Some(request) = line.strip_prefix(REQUEST) else {
            continue;
        };
        let answer = match serde_json::from_str::<Request>(request) {
            Ok(request) => run(&request),
            Err(why) => Answer::Failed {
                os: None,
                message: format!("a request the helper cannot read: {why}"),
            },
        };
        let text = serde_json::to_string(&answer).map_err(std::io::Error::other)?;
        writeln!(output, "{ANSWER}{text}")?;
        output.flush()?;
    }
    Ok(())
}

/// Runs `request`'s command within its limit.
fn run(request: &Request) -> Answer {
    match run_noting(
        &request.argv,
        Duration::from_millis(request.limit_ms),
        |_| {},
    ) {
        Ok(ran) => Answer::Ran(ran),
        Err(why) => Answer::Failed {
            os: why.raw_os_error(),
            message: why.to_string(),
        },
    }
}

/// How the helper is started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Program {
    /// This process's program, with the verb.
    Process,
    /// This test binary, running the test of `helper_tests.rs` of that name as the helper.
    #[cfg(test)]
    Tests(&'static str),
}

impl Program {
    /// The command that starts the helper.
    fn command(self) -> std::io::Result<Command> {
        let mut command = Command::new(std::env::current_exe()?);
        match self {
            Self::Process => {
                command.arg(VERB);
            }
            #[cfg(test)]
            Self::Tests(name) => {
                command
                    .args(tests::HELPER_ARGS)
                    .arg(tests::helper_name(name))
                    .env(tests::HELPER_MARKER, "1");
            }
        }
        Ok(command)
    }
}

/// A started helper: its process, its input, and the answers its output gave.
struct Helper {
    child: Child,
    input: Option<ChildStdin>,
    answers: mpsc::Receiver<String>,
}

impl Helper {
    /// Starts the helper of `program`, and the thread that reads its answers.
    ///
    /// The helper is started with the process's own user set, which makes the standard library
    /// fork and execute it instead of `posix_spawn` it: the pipes of a helper started again while
    /// the node holds more than 10240 descriptors are numbered above that, which `posix_spawn`
    /// refuses on macOS and the `dup2` of a forked child takes. The user is the one it runs as
    /// already; as root, the standard library also clears the helper's supplementary groups, which
    /// root needs for none of the commands (those of the mount user go through `sudo`).
    fn start(program: Program) -> std::io::Result<Self> {
        let mut child = program
            .command()?
            .uid(rustix::process::geteuid().as_raw())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        // Both are there: they were asked for. A helper without its output answers nothing, and
        // its first command finds it ended.
        let (input, output) = (child.stdin.take(), child.stdout.take());
        let (answered, answers) = mpsc::channel();
        let read = std::thread::Builder::new()
            .name("tierstore-fs-helper".to_owned())
            .spawn(move || {
                let lines = output
                    .into_iter()
                    .flat_map(|out| BufReader::new(out).lines());
                for answer in lines
                    .map_while(Result::ok)
                    .filter_map(|line| line.strip_prefix(ANSWER).map(str::to_owned))
                {
                    if answered.send(answer).is_err() {
                        break;
                    }
                }
            });
        let helper = Self {
            child,
            input,
            answers,
        };
        read?;
        Ok(helper)
    }

    /// Asks the helper `request`, and waits `wait` at most for its answer.
    fn ask(&mut self, request: &Request, wait: Duration) -> std::io::Result<Answer> {
        let text = serde_json::to_string(request).map_err(std::io::Error::other)?;
        let ended =
            || std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the command helper ended");
        // A helper that ended closed its end of the pipe: the write fails, or the answers end.
        let sent = self.input.as_mut().map_or(Err(ended()), |input| {
            writeln!(input, "{REQUEST}{text}").and_then(|()| input.flush())
        });
        sent.map_err(|_| ended())?;
        let answer = self.answers.recv_timeout(wait).map_err(|gone| match gone {
            mpsc::RecvTimeoutError::Timeout => std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "the command helper did not answer in {}ms",
                    wait.as_millis()
                ),
            ),
            mpsc::RecvTimeoutError::Disconnected => ended(),
        })?;
        serde_json::from_str(&answer).map_err(std::io::Error::other)
    }
}

impl Helper {
    /// Ends the helper: its input closed, then up to [`END_WAIT`] for it to exit by itself, as it
    /// does at the end of its input; killed only if it has not by then. A helper killed while it
    /// exits leaves what it writes at its exit half written (the coverage profile of an
    /// instrumented build). The wait is bounded because the input's end may not reach the helper:
    /// a program started meanwhile holds a copy of the pipe's end until it executes, and one that
    /// never does keeps it. How it ended. No command is in flight: the runner's lock is held for a
    /// command's whole run.
    fn end(&mut self) -> std::io::Result<ExitStatus> {
        self.end_within(END_WAIT)
    }

    /// [`Helper::end`], with `wait` for the helper to exit by itself.
    fn end_within(&mut self, wait: Duration) -> std::io::Result<ExitStatus> {
        drop(self.input.take());
        let mut waited = Duration::ZERO;
        while waited < wait {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(END_LOOK_EVERY);
            waited = waited.saturating_add(END_LOOK_EVERY);
        }
        let _ = self.child.kill();
        self.child.wait()
    }
}

impl Drop for Helper {
    /// [`Helper::end`].
    fn drop(&mut self) {
        let _ = self.end();
    }
}

/// The runner of this machine's commands, through the helper.
pub(super) struct System {
    program: Program,
    helper: Mutex<Option<Helper>>,
}

impl System {
    /// The runner of this process: the helper is this program, started by the first command.
    pub(super) fn of_process() -> Self {
        Self::of(Program::Process)
    }

    /// The runner whose helper `program` starts.
    pub(super) fn of(program: Program) -> Self {
        Self {
            program,
            helper: Mutex::new(None),
        }
    }

    /// The runner of this machine, for a test: its helper is a process of the test binary.
    #[cfg(test)]
    pub(super) fn for_tests() -> Self {
        Self::of(Program::Tests("serves_as_the_helper"))
    }

    /// Runs `argv` within `limit` through the helper, which is started first if there is none.
    pub(super) fn run(&self, argv: &[String], limit: Duration) -> std::io::Result<Ran> {
        if argv.is_empty() {
            return Err(std::io::Error::from(std::io::ErrorKind::InvalidInput));
        }
        let request = Request {
            argv: argv.to_vec(),
            limit_ms: u64::try_from(limit.as_millis()).unwrap_or(u64::MAX),
        };
        let wait = limit.saturating_add(REAP_WAIT).saturating_add(ANSWER_SLACK);
        let mut held = self.helper.lock().unwrap_or_else(PoisonError::into_inner);
        let helper = match held.as_mut() {
            Some(helper) => helper,
            None => held.insert(Helper::start(self.program)?),
        };
        let answer = helper.ask(&request, wait);
        if answer.is_err()
            && let Some(mut gone) = held.take()
        {
            let _ = gone.child.kill();
        }
        match answer? {
            Answer::Ran(ran) => Ok(ran),
            Answer::Failed { os: Some(os), .. } => Err(std::io::Error::from_raw_os_error(os)),
            Answer::Failed { os: None, message } => Err(std::io::Error::other(message)),
        }
    }
}

#[cfg(test)]
#[path = "helper_tests.rs"]
mod tests;
