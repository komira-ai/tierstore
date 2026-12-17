//! The program's exit status and report, the runtime it runs on and the header's scratch words.

use super::*;

/// Asserts that a run that passed exits 0 and prints nothing, and that one that failed exits 1
/// after a `FAIL` line with its reason.
#[test]
fn a_run_that_passed_exits_0_and_one_that_failed_exits_1_with_its_reason() {
    let mut out = Vec::new();
    assert_eq!(finish(Ok(()), &mut out), 0);
    assert!(out.is_empty());
    assert_eq!(finish(Err("GET k: wrong".to_owned()), &mut out), 1);
    assert_eq!(String::from_utf8(out).unwrap(), "FAIL GET k: wrong\n");
}

/// Asserts that work runs to its end on a runtime that was built and gives its result, and that a
/// runtime that could not be built is reported by that and its cause without running the work.
#[test]
fn work_runs_on_the_runtime_or_the_missing_runtime_is_named() {
    let runtime = tokio::runtime::Builder::new_current_thread().build();
    assert_eq!(in_runtime(runtime, async { Ok(()) }), Ok(()));
    let runtime = tokio::runtime::Builder::new_current_thread().build();
    assert_eq!(
        in_runtime(runtime, async { Err("the work failed".to_owned()) }),
        Err("the work failed".to_owned())
    );
    let missing = in_runtime(
        Err(std::io::Error::other("no threads")),
        std::future::ready(Err("the work ran".to_owned())),
    );
    assert_eq!(missing, Err("the runtime: no threads".to_owned()));
}

/// Asserts the words of the header's scratch line: the device as `major:minor` and the free bytes
/// as a number when they were read, and `unavailable` for each that was not.
#[test]
fn the_scratch_words_name_the_device_and_free_bytes_or_say_unavailable() {
    assert_eq!(
        scratch_words(Some((8, 1)), Some(4096)),
        ("8:1".to_owned(), "4096".to_owned())
    );
    assert_eq!(
        scratch_words(None, None),
        ("unavailable".to_owned(), "unavailable".to_owned())
    );
    assert_eq!(
        scratch_words(None, Some(7)),
        ("unavailable".to_owned(), "7".to_owned())
    );
}

/// Asserts that a bench given its root alone, as the runner of a `blackbox_test` gives it, reads
/// its flags from the file beside the program (one per line, blank lines skipped) before the root,
/// so that `--pass crash` and its tunables reach the parse; that without the file the root alone
/// parses as the passthrough passes; and that a file that cannot be read is said on standard error
/// and refused with status 2, with nothing on standard output.
#[test]
fn a_root_alone_takes_the_benchs_flags_from_the_file_beside_it() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "bench-args-file");
    let exe = dir.path().join("tierstore-bench");
    let argv = || vec![OsString::from("tierstore-bench"), OsString::from("/root")];
    let (mut out, mut err) = (Vec::new(), Vec::new());

    let bare = parse(argv(), &Ok(exe.clone()), &mut out, &mut err).unwrap();
    assert!(bare.crash().is_none());
    assert!(bare.heap().is_none());

    std::fs::write(
        dir.path().join(ARGS_FILE),
        "--pass\ncrash\n\n--crash-objects\n7,9\n",
    )
    .unwrap();
    let args = parse(argv(), &Ok(exe), &mut out, &mut err).unwrap();
    let crash = args.crash().unwrap();
    assert_eq!(crash.objects, vec![7, 9]);
    assert!(out.is_empty() && err.is_empty());

    let blocked = dir.path().join("blocked");
    std::fs::create_dir_all(blocked.join(ARGS_FILE)).unwrap();
    let refused = parse(
        argv(),
        &Ok(blocked.join("tierstore-bench")),
        &mut out,
        &mut err,
    );
    assert_eq!(refused.err(), Some(ExitCode::from(2)));
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!(
            "tierstore-bench: {}: Is a directory (os error 21)\n",
            blocked.join(ARGS_FILE).display()
        )
    );
    assert!(out.is_empty());
}

/// Asserts that refused flags are said on standard error with clap's status 2, and that `--help`
/// is said on standard output with status 0.
#[test]
fn the_benchs_refused_flags_and_help_are_said_where_clap_says_them() {
    let exe = Err(std::io::Error::other("unknown"));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let argv = vec![OsString::from("tierstore-bench"), OsString::from("--nope")];
    assert_eq!(
        parse(argv, &exe, &mut out, &mut err).err(),
        Some(ExitCode::from(2))
    );
    assert!(out.is_empty());
    assert!(String::from_utf8(err).unwrap().contains("--nope"));

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let argv = vec![OsString::from("tierstore-bench"), OsString::from("--help")];
    assert_eq!(
        parse(argv, &exe, &mut out, &mut err).err(),
        Some(ExitCode::from(0))
    );
    assert!(String::from_utf8(out).unwrap().contains("--crash-objects"));
    assert!(err.is_empty());
}
