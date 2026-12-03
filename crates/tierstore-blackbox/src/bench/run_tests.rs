//! The program's exit status and report, the runtime it runs on, the node's command and the
//! header's scratch words.

use std::ffi::OsStr;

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

/// Asserts the node's command: the binary with `--config` and the file, and the variables given
/// set in its environment alone (the command's own record of them); and that
/// with none given it sets none.
#[test]
fn the_node_command_has_the_config_and_the_variables_of_the_node_alone() {
    let plain = node_command(PathBuf::from("/usr/bin/node"), Vec::new())(Path::new("/x/node.toml"));
    assert_eq!(plain.get_program(), "/usr/bin/node");
    assert_eq!(
        plain.get_args().collect::<Vec<_>>(),
        [OsStr::new("--config"), OsStr::new("/x/node.toml")]
    );
    assert_eq!(plain.get_envs().count(), 0);
    let env = vec![
        ("A".to_owned(), "1".to_owned()),
        (
            "GLIBC_TUNABLES".to_owned(),
            "glibc.malloc.arena_max=2".to_owned(),
        ),
    ];
    let set = node_command(PathBuf::from("/usr/bin/node"), env)(Path::new("/y/node.toml"));
    assert_eq!(
        set.get_envs().collect::<Vec<_>>(),
        [
            (OsStr::new("A"), Some(OsStr::new("1"))),
            (
                OsStr::new("GLIBC_TUNABLES"),
                Some(OsStr::new("glibc.malloc.arena_max=2"))
            ),
        ]
    );
}
