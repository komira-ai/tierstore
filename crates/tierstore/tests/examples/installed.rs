//! The check of a clean install (`tierstore_examples::installed`, the program
//! `tierstore-examples-check`): the examples compiled into it are `examples/` as it is, and the
//! check runs each example against the `tierstore` a package put below a root, with the root's
//! `usr/bin` searched first and Debian's `cc` link made when an unpack left it out. The examples
//! of these tests are stand-ins whose client is this crate's `tierstore` binary under another name
//! (`--version` prints its version), linked into the root as a package would put it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use tierstore_examples::bundled::{Bundled, EXAMPLES, LEFT_OUT, differences};
use tierstore_examples::installed::{WORK, cc_alternative, installed_binary, main_with};
use tierstore_testkit::dir::TestDir;

use crate::runner::{CONFIG, page_of, version};
use crate::{examples, scratch, tierstore};

/// The report of a stand-in example that passes.
const PASSED: &str = "objects 0\ntierstore.stop exit status: 0\n";

/// `text` for as long as the test runs, as a compiled-in example's files are.
fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

/// A stand-in example `name` whose client is the program `client` (found on the commands'
/// `PATH`), with `expected` as its expected.txt.
fn standin(name: &'static str, client: &str, expected: &str) -> Bundled {
    let spec = format!(
        "[client]\nprogram = {client:?}\nversion_args = [\"--version\"]\nversion = {:?}\n\n\
         [[step]]\nname = \"one\"\ncommands = [{{ argv = [{client:?}, \"--version\"] }}]\n\n\
         [[check]]\nname = \"objects\"\nobjects = {{ prefix = \"\" }}\n",
        version()
    );
    let files = [
        ("example.toml", leak(spec)),
        ("expected.txt", leak(expected.to_owned())),
        ("tierstore.toml", CONFIG),
    ];
    let mut all = files.to_vec();
    all.push(("page.md", leak(page_of(&files))));
    Bundled {
        name,
        files: Box::leak(all.into_boxed_slice()),
    }
}

/// Links `path` below `root` to this crate's `tierstore`, making its directories.
fn link(root: &Path, path: &str) {
    let at = root.join(path);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(tierstore(), at).unwrap();
}

/// A root with `tierstore` where the Debian package puts it and the client `standin-client` in
/// `usr/bin`, as the black-box test unpacks them on Linux.
fn linux_root(name: &str) -> TestDir {
    let dir = scratch(name);
    link(dir.path(), "usr/libexec/tierstore/tierstore");
    link(dir.path(), "usr/bin/standin-client");
    dir
}

/// The check run on `os` with `args` after the program's name, and `examples`: its exit status,
/// standard output and standard error.
fn check(args: &[&Path], os: &str, examples: &[Bundled]) -> (u8, String, String) {
    let mut line = vec![OsString::from("tierstore-examples-check")];
    line.extend(args.iter().map(|a| a.as_os_str().to_owned()));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = main_with(line, os, examples, &mut out, &mut err);
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (status, text(out), text(err))
}

/// Asserts the examples compiled into the program and those left out are the repository's
/// `examples/`: each example compiled in or left out by name, and each compiled in with the same
/// files and the same text.
#[test]
fn the_compiled_in_examples_are_the_examples_directory() {
    assert_eq!(
        differences(&examples(), EXAMPLES, LEFT_OUT).unwrap(),
        Vec::<String>::new()
    );
    assert!(!EXAMPLES.is_empty());
}

/// Asserts the comparison names an example only on disk and one only compiled in, a file only
/// on disk, a file only compiled in, and a file whose text differs, and nothing for a file that
/// is the same or an example on disk that is left out; that it names an example left out that is
/// compiled in, and one left out that is not on disk; and that a directory that is not there is an
/// error.
#[test]
fn the_comparison_names_each_example_and_file_that_differs() {
    let dir = scratch("installed-differences");
    let on_disk = dir.path().join("examples");
    for (path, text) in [
        ("both/same.txt", "same\n"),
        ("both/other.txt", "on disk\n"),
        ("both/extra.txt", "x\n"),
        ("disk-only/a.txt", "a\n"),
        ("skipped/a.txt", "a\n"),
    ] {
        let file = on_disk.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    let bundled = [
        Bundled {
            name: "both",
            files: &[
                ("missing.txt", "m\n"),
                ("other.txt", "compiled in\n"),
                ("same.txt", "same\n"),
            ],
        },
        Bundled {
            name: "compiled-only",
            files: &[],
        },
    ];
    let shown = on_disk.display();
    let left_out = ["both", "gone-skipped", "skipped"];
    assert_eq!(
        differences(&on_disk, &bundled, &left_out).unwrap(),
        [
            format!("disk-only: in {shown} and not compiled in"),
            "both: compiled in and left out".to_owned(),
            format!("gone-skipped: left out and not in {shown}"),
            format!("compiled-only: compiled in and not in {shown}"),
            "both/extra.txt: not compiled in".to_owned(),
            "both/missing.txt: compiled in and not there".to_owned(),
            "both/other.txt: compiled in with other text".to_owned(),
        ]
    );
    let gone = dir.path().join("gone");
    let error = differences(&gone, &bundled, &[]).unwrap_err().to_string();
    assert!(
        error.starts_with(&format!("{}: ", gone.display())),
        "{error}"
    );
}

/// Asserts where each system's release package puts `tierstore` below the root, and that a
/// system with no release has no such place.
#[test]
fn the_binary_is_where_each_systems_package_puts_it() {
    assert_eq!(
        installed_binary("linux"),
        Some("usr/libexec/tierstore/tierstore")
    );
    assert_eq!(installed_binary("macos"), Some("tierstore"));
    assert_eq!(installed_binary("windows"), None);
}

/// Asserts a check on Linux runs the example against the root's `tierstore`, finds the client
/// in the root's `usr/bin` (on no `PATH` of the test), exits 0 with `PASS` and the report on
/// standard output, and writes below `<root>/e` alone.
#[test]
fn a_check_on_linux_runs_each_example_against_the_installed_binary() {
    let root = linux_root("installed-linux");
    let example = standin("standin", "standin-client", PASSED);
    let (status, out, err) = check(&[root.path()], "linux", &[example]);
    assert_eq!(
        (status, out.as_str(), err.as_str()),
        (0, format!("PASS standin\n{PASSED}").as_str(), "")
    );
    let mut top: Vec<String> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    top.sort();
    assert_eq!(top, [WORK, "usr"]);
    let written = root.path().join(WORK).join("examples/standin/example.toml");
    assert_eq!(
        std::fs::read_to_string(written).unwrap(),
        example.files[0].1
    );
}

/// Asserts a check on macOS takes `tierstore` from the top of the root, where the release's
/// tarball puts it.
#[test]
fn a_check_on_macos_takes_the_binary_from_the_top_of_the_root() {
    let root = scratch("installed-macos");
    link(root.path(), "tierstore");
    link(root.path(), "usr/bin/standin-client");
    let example = standin("standin", "standin-client", PASSED);
    let (status, out, err) = check(&[root.path()], "macos", &[example]);
    assert_eq!(
        (status, out.as_str(), err.as_str()),
        (0, format!("PASS standin\n{PASSED}").as_str(), "")
    );
}

/// Asserts an example whose report differs from its expected.txt fails with `FAIL` and what
/// differs on standard error, an example whose client is not installed fails with why, every
/// example still runs (the one after them passes), and the check exits 1.
#[test]
fn a_failing_example_fails_the_check_and_the_others_still_run() {
    let root = linux_root("installed-fail");
    let wrong = standin(
        "wrong",
        "standin-client",
        "objects 1\ntierstore.stop exit status: 0\n",
    );
    let missing = standin("missing", "no-such-client", PASSED);
    let good = standin("good", "standin-client", PASSED);
    let (status, out, err) = check(&[root.path()], "linux", &[wrong, missing, good]);
    assert_eq!(status, 1);
    assert_eq!(out, format!("PASS good\n{PASSED}"));
    let failures = "FAIL wrong\n- expected: objects 1\n+ found:    objects 0\n\
                    FAIL missing: the client no-such-client is not installed: ";
    assert!(err.starts_with(failures), "{err}");
    assert_eq!(err.lines().count(), 4, "{err}");
}

/// Asserts that when the root's `usr/bin` has `gcc` and no `cc` (Debian's gcc unpacked without
/// the maintainer script that makes the link), the check links `<root>/e/alternatives/cc` to that
/// `gcc`, says so, and searches the link's directory first, so an example's `cc` runs the root's
/// `gcc`.
#[test]
fn a_root_with_gcc_and_no_cc_gets_the_cc_link_debian_makes() {
    let root = linux_root("installed-cc");
    link(root.path(), "usr/bin/gcc");
    let example = standin("compiles", "cc", PASSED);
    let (status, out, err) = check(&[root.path()], "linux", &[example]);
    let alternatives = root.path().join(WORK).join("alternatives");
    let gcc = root.path().join("usr/bin/gcc");
    assert_eq!(
        (status, out, err),
        (
            0,
            format!(
                "cc: {} -> {}\nPASS compiles\n{PASSED}",
                alternatives.join("cc").display(),
                gcc.display()
            ),
            String::new()
        )
    );
    assert_eq!(std::fs::read_link(alternatives.join("cc")).unwrap(), gcc);
}

/// Asserts no `cc` link is made when the root's `usr/bin` has its own `cc`, or has no `gcc`.
#[test]
fn no_cc_link_is_made_when_there_is_a_cc_or_no_gcc() {
    let with_cc = scratch("installed-has-cc");
    link(with_cc.path(), "usr/bin/gcc");
    link(with_cc.path(), "usr/bin/cc");
    let work = with_cc.path().join(WORK);
    std::fs::create_dir(&work).unwrap();
    assert_eq!(cc_alternative(with_cc.path(), &work).unwrap(), None);
    let without_gcc = scratch("installed-no-gcc");
    let work = without_gcc.path().join(WORK);
    std::fs::create_dir_all(&work).unwrap();
    assert_eq!(cc_alternative(without_gcc.path(), &work).unwrap(), None);
    assert!(!work.join("alternatives").exists());
}

/// Asserts a root whose package put no `tierstore` where the system's package puts it, and a
/// root the check already wrote to, are refused with exit 1 and the reason, before any example
/// runs.
#[test]
fn a_root_without_the_binary_or_already_used_is_refused() {
    let empty = scratch("installed-empty");
    let example = standin("standin", "standin-client", PASSED);
    let binary = empty.path().join("usr/libexec/tierstore/tierstore");
    assert_eq!(
        check(&[empty.path()], "linux", &[example]),
        (
            1,
            String::new(),
            format!(
                "tierstore-examples-check: {}: the release's package did not put tierstore here\n",
                binary.display()
            )
        )
    );
    let used = linux_root("installed-used");
    std::fs::create_dir(used.path().join(WORK)).unwrap();
    let (status, out, err) = check(&[used.path()], "linux", &[example]);
    assert_eq!((status, out.as_str()), (1, ""));
    let prefix = format!(
        "tierstore-examples-check: {}: ",
        used.path().join(WORK).display()
    );
    assert!(err.starts_with(&prefix), "{err}");
}

/// Asserts the command line is refused with exit 2 and the usage unless it is one absolute
/// path, and a system with no release is refused with exit 2, naming it.
#[test]
fn a_command_line_that_is_not_one_absolute_root_is_refused() {
    let usage = "usage: tierstore-examples-check <root>, the root an absolute path\n";
    let root = PathBuf::from("/");
    let relative = PathBuf::from("root");
    for args in [
        vec![],
        vec![relative.as_path()],
        vec![root.as_path(), root.as_path()],
    ] {
        assert_eq!(
            check(&args, "linux", EXAMPLES),
            (2, String::new(), usage.to_owned()),
            "{args:?}"
        );
    }
    assert_eq!(
        check(&[root.as_path()], "windows", EXAMPLES),
        (
            2,
            String::new(),
            "tierstore-examples-check: no release of tierstore is packaged for windows\n"
                .to_owned()
        )
    );
}
