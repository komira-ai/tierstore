//! The helper of the mount's commands: its protocol on buffers, and the runner over helpers that
//! are processes of this test binary (each a test below, run alone in a process of its own with
//! a marker, which it refuses to run without).

use std::io::Cursor;
use std::process::ExitCode;
use std::time::Duration;

use super::{Answer, Helper, Program, Request, System, finished, serve};
use crate::server::treefs::nfs::mount::{Ran, Runner as _};

/// The arguments of this test binary that run one test, alone, with its output not captured: the
/// test's name follows them.
pub(super) const HELPER_ARGS: [&str; 4] =
    ["--exact", "--ignored", "--nocapture", "--test-threads=1"];

/// The marker a test helper is started with.
pub(super) const HELPER_MARKER: &str = "TIERSTORE_TEST_COMMAND_HELPER";

/// The name libtest knows the test `name` of this module by: the module path without the name of
/// the crate.
pub(super) fn helper_name(name: &str) -> String {
    let here = module_path!().split_once("::").unwrap().1;
    format!("{here}::{name}")
}

/// A limit no command here comes near: each ends by itself.
const AMPLE: Duration = Duration::from_secs(3600);

/// `argv` as the runner takes it.
fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

/// The pid of the helper `system` holds, if it holds one.
fn helper_pid(system: &System) -> Option<u32> {
    system
        .helper
        .lock()
        .unwrap()
        .as_ref()
        .map(|helper| helper.child.id())
}

/// Refuses to run a test helper without its marker; then ends the line libtest began on the
/// standard output with the name of the test (`test <name> ... `, before the test runs), so that
/// the helper's first answer is a line of its own, as `tierstore command-helper`'s are.
#[expect(
    clippy::disallowed_methods,
    reason = "the marker a test sets for the helper it starts: a test's own plumbing, not configuration"
)]
fn as_a_helper_only() {
    assert!(
        std::env::var_os(HELPER_MARKER).is_some(),
        "this test runs only as a helper that another test starts"
    );
    let mut output = std::io::stdout();
    std::io::Write::write_all(&mut output, b"\n").unwrap();
    std::io::Write::flush(&mut output).unwrap();
}

/// The helper of the tests: the helper's process, as `tierstore command-helper` runs it.
#[test]
#[ignore = "the helper of the tests of the runner, which start it with its marker; it reads its standard input to the end"]
fn serves_as_the_helper() {
    as_a_helper_only();
    assert_eq!(super::main(), ExitCode::SUCCESS);
}

/// A helper that answers every request with a failure that names no error number.
#[test]
#[ignore = "a helper of the tests of the runner, which start it with its marker; it reads its standard input to the end"]
fn answers_without_an_error_number() {
    as_a_helper_only();
    let answer = r#"ran {"failed":{"os":null,"message":"refused by the helper"}}"#;
    let (input, mut output) = (std::io::stdin(), std::io::stdout());
    for line in std::io::BufRead::lines(input.lock()) {
        line.unwrap();
        std::io::Write::write_all(&mut output, format!("{answer}\n").as_bytes()).unwrap();
        std::io::Write::flush(&mut output).unwrap();
    }
}

/// A helper that reads its input to the end and then does not exit.
#[test]
#[ignore = "a helper of the tests of the runner, which start it with its marker; it never exits by itself"]
fn outlives_its_input() {
    as_a_helper_only();
    for line in std::io::BufRead::lines(std::io::stdin().lock()) {
        line.unwrap();
    }
    loop {
        std::thread::park();
    }
}

/// A helper that answers nothing.
#[test]
#[ignore = "a helper of the tests of the runner, which start it with its marker; it reads its standard input to the end"]
fn answers_nothing() {
    as_a_helper_only();
    for line in std::io::BufRead::lines(std::io::stdin().lock()) {
        line.unwrap();
    }
}

/// Asserts the helper's protocol, line for line: a request is answered with what its command
/// printed and how it exited; a program that is not there with its error number; a request that
/// cannot be read with a failure that says so; a line that is not a request is passed over, with
/// no answer; and the input's end ends it. Catches a helper that answers a line out of turn (the
/// node would read another command's answer), or that ends at a request it cannot run.
#[test]
fn the_helper_answers_each_request_and_passes_over_other_lines() {
    let input = [
        "running 1 test",
        r#"run {"argv":["/bin/sh","-c","echo out; echo err >&2; exit 3"],"limit_ms":3600000}"#,
        r#"run {"argv":["/nonexistent/program"],"limit_ms":3600000}"#,
        "run {not json",
        r#"run {"argv":["/bin/echo","last"],"limit_ms":3600000}"#,
    ]
    .join("\n");
    let mut output = Vec::new();
    serve(Cursor::new(input), &mut output).unwrap();
    let output = String::from_utf8(output).unwrap();
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), 4, "{output}");
    assert_eq!(
        lines[0],
        r#"ran {"ran":{"success":false,"stdout":"out\n","stderr":"err\n","timed_out":false}}"#
    );
    assert_eq!(
        lines[1],
        r#"ran {"failed":{"os":2,"message":"No such file or directory (os error 2)"}}"#
    );
    assert!(
        lines[2].starts_with(
            r#"ran {"failed":{"os":null,"message":"a request the helper cannot read: "#
        ),
        "{}",
        lines[2]
    );
    assert_eq!(
        lines[3],
        r#"ran {"ran":{"success":true,"stdout":"last\n","stderr":"","timed_out":false}}"#
    );
}

/// A writer that takes every write and refuses to flush it, as a pipe whose reader is gone.
struct Refusing;

impl std::io::Write for Refusing {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
    }
}

/// Asserts that the helper stops serving, with the error, when its input is not text or its
/// answer cannot be written (the node that reads it is gone): the exit of status 1.
#[test]
fn the_helper_stops_at_input_it_cannot_read_and_an_answer_it_cannot_write() {
    let unreadable = serve(Cursor::new(b"run \xff\n".to_vec()), Vec::new()).unwrap_err();
    assert_eq!(unreadable.kind(), std::io::ErrorKind::InvalidData);
    let request = r#"run {"argv":["/bin/echo","one"],"limit_ms":3600000}"#;
    let unwritten = serve(Cursor::new(request), Refusing).unwrap_err();
    assert_eq!(unwritten.kind(), std::io::ErrorKind::BrokenPipe);
}

/// Asserts that a command the helper runs past its limit is killed there, as the runner of the
/// node's own process killed it: the answer says it timed out. The command never ends by itself.
#[test]
fn the_helper_kills_a_command_at_its_limit() {
    let input = r#"run {"argv":["/bin/sleep","3600"],"limit_ms":5}"#;
    let mut output = Vec::new();
    serve(Cursor::new(input), &mut output).unwrap();
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "ran {\"ran\":{\"success\":false,\"stdout\":\"\",\"stderr\":\"\",\"timed_out\":true}}\n"
    );
}

/// Asserts the exit status of the helper's process: 0 when its input ended, 1 when it could not
/// read it or answer.
#[test]
fn the_helper_exits_0_at_the_end_of_its_input_and_1_when_it_cannot_answer() {
    assert_eq!(finished(Ok(())), ExitCode::SUCCESS);
    assert_eq!(
        finished(Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))),
        ExitCode::from(1)
    );
}

/// Asserts that the runner runs its commands in one helper process, started by its first command
/// and not before, another process than this one, which the next command uses again; and that
/// what each command said is what the runner gives. Catches a runner that starts a program of its
/// own for a command (its descriptors would be the node's) and one that starts a helper for each.
#[test]
fn the_runner_runs_every_command_in_one_helper_started_by_the_first() {
    let system = System::for_tests();
    assert_eq!(helper_pid(&system), None);
    let first = system
        .run_within(&argv(&["/bin/echo", "one"]), AMPLE)
        .unwrap();
    let helper = helper_pid(&system).unwrap();
    assert_ne!(helper, std::process::id());
    let second = system
        .run_within(&argv(&["/bin/sh", "-c", "echo two >&2; exit 4"]), AMPLE)
        .unwrap();
    assert_eq!(helper_pid(&system), Some(helper));
    assert_eq!(
        (first, second),
        (
            Ran {
                success: true,
                stdout: "one\n".to_owned(),
                stderr: String::new(),
                timed_out: false,
            },
            Ran {
                success: false,
                stdout: String::new(),
                stderr: "two\n".to_owned(),
                timed_out: false,
            }
        )
    );
}

/// Asserts that a helper that ended (killed here) fails the command asked of it, which says so,
/// and is let go: the next command starts another helper, and runs. Catches a runner that keeps
/// asking a helper that is gone, so that no command of the node ever runs again.
#[test]
fn a_helper_that_ended_fails_its_command_and_the_next_starts_another() {
    let system = System::for_tests();
    system
        .run_within(&argv(&["/bin/echo", "one"]), AMPLE)
        .unwrap();
    let first = helper_pid(&system).unwrap();
    {
        // Killed and collected, so that the next request finds the pipe closed.
        let mut held = system.helper.lock().unwrap();
        let child = &mut held.as_mut().unwrap().child;
        child.kill().unwrap();
        child.wait().unwrap();
    }
    let failed = system
        .run_within(&argv(&["/bin/echo", "two"]), AMPLE)
        .unwrap_err();
    assert_eq!(
        (failed.kind(), failed.to_string()),
        (
            std::io::ErrorKind::BrokenPipe,
            "the command helper ended".to_owned()
        )
    );
    assert_eq!(helper_pid(&system), None);
    let again = system
        .run_within(&argv(&["/bin/echo", "three"]), AMPLE)
        .unwrap();
    assert_eq!(again.stdout, "three\n");
    assert_ne!(helper_pid(&system), Some(first));
}

/// Asserts that a helper let go (as when its runner is dropped, at a stop or a hand-over) ends by
/// itself at the end of its input, with status 0, and is not killed: a helper killed while it
/// exits leaves what it writes at its exit half written, as the coverage profile of an
/// instrumented build, whose merge then fails. Catches a let-go that kills the helper as soon as
/// its input is closed.
#[test]
fn a_helper_let_go_ends_by_itself_at_the_end_of_its_input() {
    let system = System::for_tests();
    system
        .run_within(&argv(&["/bin/echo", "one"]), AMPLE)
        .unwrap();
    let mut helper = system.helper.lock().unwrap().take().unwrap();
    let ended = helper.end().unwrap();
    assert_eq!(ended.code(), Some(0), "{ended:?}");
}

/// Asserts that a helper let go that has not exited at the end of the let-go's wait is killed,
/// so that a stop or a hand-over never waits on a helper for good: here one that does not exit
/// at the end of its input, with no wait.
#[test]
fn a_helper_let_go_that_does_not_exit_is_killed() {
    use std::os::unix::process::ExitStatusExt as _;
    let mut helper = Helper::start(Program::Tests("outlives_its_input")).unwrap();
    let ended = helper.end_within(Duration::ZERO).unwrap();
    assert_eq!(ended.signal(), Some(9), "{ended:?}");
}

/// Asserts that a helper's answer of a failure is the runner's error: the system's error, by its
/// number, as a program that is not there gives `NotFound`; or the helper's message when it names
/// no number; and that an empty command is refused before any helper is asked.
#[test]
fn a_failure_the_helper_answers_is_the_runners_error() {
    let system = System::for_tests();
    let missing = system
        .run_within(&argv(&["/nonexistent/program"]), AMPLE)
        .unwrap_err();
    assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
    let empty = system.run_within(&[], AMPLE).unwrap_err();
    assert_eq!(empty.kind(), std::io::ErrorKind::InvalidInput);
    let refusing = System::of(Program::Tests("answers_without_an_error_number"));
    let refused = refusing
        .run_within(&argv(&["/bin/echo", "one"]), AMPLE)
        .unwrap_err();
    assert_eq!(refused.to_string(), "refused by the helper");
}

/// Asserts that a helper that does not answer within the wait is an error that says so (the node
/// waits the command's limit, the helper's own wait for it to be collected, and some more), not a
/// wait without end. The helper here answers nothing, so the outcome does not depend on time.
#[test]
fn a_helper_that_does_not_answer_within_the_wait_is_an_error() {
    let mut silent = Helper::start(Program::Tests("answers_nothing")).unwrap();
    let request = Request {
        argv: argv(&["/bin/echo", "one"]),
        limit_ms: 1,
    };
    let late = silent.ask(&request, Duration::from_millis(1)).unwrap_err();
    assert_eq!(
        (late.kind(), late.to_string()),
        (
            std::io::ErrorKind::TimedOut,
            "the command helper did not answer in 1ms".to_owned()
        )
    );
    // Its input closed, it ends: the drop collects it.
    drop(silent);
}

/// Asserts that the helper of a process is this program with the verb: here the test binary, which
/// takes `command-helper` as the name of tests to run, runs none and ends, and the runner says the
/// helper ended. Catches a helper started with no verb, which would start a node.
#[test]
fn the_helper_of_the_process_is_this_program_with_the_verb() {
    let command = Program::Process.command().unwrap();
    assert_eq!(
        command.get_program(),
        std::env::current_exe().unwrap().as_os_str()
    );
    assert_eq!(command.get_args().collect::<Vec<_>>(), ["command-helper"]);
    let gone = System::of_process()
        .run_within(&argv(&["/bin/echo", "one"]), AMPLE)
        .unwrap_err();
    assert_eq!(gone.to_string(), "the command helper ended");
}

/// Asserts the answer of a request as the protocol writes it, both ways.
#[test]
fn an_answer_reads_back_as_it_was_written() {
    let ran = Answer::Ran(Ran {
        success: true,
        stdout: "a\n".to_owned(),
        stderr: String::new(),
        timed_out: false,
    });
    let text = serde_json::to_string(&ran).unwrap();
    assert_eq!(serde_json::from_str::<Answer>(&text).unwrap(), ran);
}
