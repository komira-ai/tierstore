//! The parts of the runner as functions: the placeholders, what a spec refuses, the metrics page
//! and a reading of it, and tierstore's start line.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use tierstore_examples::metrics::{Reading, parse, rise, scrape};
use tierstore_examples::server::listen_address;
use tierstore_examples::spec::{Example, expand, port_names};
use tierstore_examples::steps::{DEFAULT_PATH, command_path, program_dir, runner_path};

use crate::scratch;

fn vars() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("work".to_owned(), "/w".to_owned()),
        ("port:a".to_owned(), "1".to_owned()),
    ])
}

/// Asserts a placeholder is its value, `$$` is one `$`, a `$` before anything else is itself, and
/// an unknown name or a `${` with no `}` is refused with what is wrong.
#[test]
fn a_placeholder_is_its_value_and_an_unknown_one_is_refused() {
    let vars = vars();
    assert_eq!(
        expand("${work}/x:${port:a}", &vars),
        Ok("/w/x:1".to_owned())
    );
    assert_eq!(expand("$$ $(CC) a$", &vars), Ok("$ $(CC) a$".to_owned()));
    assert_eq!(
        expand("${nope}", &vars),
        Err("${nope} is not a value of the run".to_owned())
    );
    assert_eq!(
        expand("x ${work", &vars),
        Err("a ${ has no } after it".to_owned())
    );
    let names = port_names(&["${port:b} ${port:a}", "${port:a}", "${port:open"]);
    assert_eq!(names.into_iter().collect::<Vec<_>>(), ["a", "b"]);
}

/// Asserts the commands' `PATH` is the runner's own when no directory is searched first (unset
/// is empty), the directories to search first before it otherwise (alone when the runner's own
/// is unset or empty), and that a directory holding `:` is refused, naming it.
#[test]
fn the_commands_path_puts_the_directories_to_search_first_before_the_runners() {
    let os = |s: &str| OsString::from(s);
    let first = [PathBuf::from("/r/alt"), PathBuf::from("/r/usr/bin")];
    assert_eq!(
        command_path(&[], Some(os("/bin::/x"))).unwrap(),
        os("/bin::/x")
    );
    assert_eq!(command_path(&[], None).unwrap(), os(""));
    assert_eq!(
        command_path(&first, Some(os("/usr/bin:/bin"))).unwrap(),
        os("/r/alt:/r/usr/bin:/usr/bin:/bin")
    );
    assert_eq!(command_path(&first, None).unwrap(), os("/r/alt:/r/usr/bin"));
    assert_eq!(
        command_path(&first, Some(os(""))).unwrap(),
        os("/r/alt:/r/usr/bin")
    );
    let error = command_path(&[PathBuf::from("/a:b")], None).unwrap_err();
    assert_eq!(
        error.to_string(),
        "/a:b: a directory to search first holds the separator of a PATH"
    );
}

/// Asserts the runner's search path is its `PATH` as it is when that is set, and the system's
/// default, `/usr/bin:/bin`, when it is unset or empty, as a farm Mac's job starts it; so that the
/// commands of an install check, whose `PATH` puts `<root>/usr/bin` first, still find the system's
/// `make` there. Catches the check that gave such commands `<root>/usr/bin` alone, where
/// examples/build-cache's `make` could not be started.
#[test]
fn the_runners_search_path_is_the_systems_default_when_it_has_none() {
    let os = |s: &str| OsString::from(s);
    assert_eq!(DEFAULT_PATH, "/usr/bin:/bin");
    assert_eq!(runner_path(None), os("/usr/bin:/bin"));
    assert_eq!(runner_path(Some(os(""))), os("/usr/bin:/bin"));
    assert_eq!(runner_path(Some(os("/opt/x:/bin"))), os("/opt/x:/bin"));
    let first = [PathBuf::from("/r/usr/bin")];
    assert_eq!(
        command_path(&first, Some(runner_path(None))).unwrap(),
        os("/r/usr/bin:/usr/bin:/bin")
    );
}

/// The smallest spec that parses, with `step` and `check` as its last tables.
fn spec(step: &str, check: &str) -> String {
    format!(
        "[client]\nprogram = \"c\"\nversion_args = []\nversion = \"c 1\"\n\n[[step]]\n{step}\n\n[[check]]\n{check}\n"
    )
}

const STEP: &str = "name = \"one\"\ncommands = [{ argv = [\"c\"], stdout = \"o.txt\" }]";
const CHECK: &str = "name = \"c\"\nobjects = { prefix = \"\" }";

/// Asserts the spec refuses each malformed table with what is wrong: step names that are empty,
/// badly formed or used twice; a step with no command and a command with no program; paths that
/// are absolute or leave the directory; a stdout named twice; a generator with no `${n}` or a
/// count of 0; check names that are not one word or are used twice; a check of no kind or two;
/// and a metric of a step that does not exist.
#[test]
fn a_spec_refuses_each_malformed_table() {
    let good = spec(STEP, CHECK);
    assert!(Example::parse(&good).is_ok());
    let two_steps = |second: &str| format!("{STEP}\n\n[[step]]\n{second}");
    let cases = [
        (
            spec("name = \"\"\ncommands = [{ argv = [\"c\"] }]", CHECK),
            "step \"\": a name is lowercase letters, digits and -, and is not used twice",
        ),
        (
            spec("name = \"One\"\ncommands = [{ argv = [\"c\"] }]", CHECK),
            "step \"One\": a name is lowercase letters, digits and -, and is not used twice",
        ),
        (
            spec(
                &two_steps("name = \"one\"\ncommands = [{ argv = [\"c\"] }]"),
                CHECK,
            ),
            "step \"one\": a name is lowercase letters, digits and -, and is not used twice",
        ),
        (
            spec("name = \"one\"\ncommands = []", CHECK),
            "step one: it has no command",
        ),
        (
            spec("name = \"one\"\ncommands = [{ argv = [] }]", CHECK),
            "a command has no program",
        ),
        (
            spec(
                "name = \"one\"\ncommands = [{ argv = [\"c\"], stdout = \"/o\" }]",
                CHECK,
            ),
            "\"/o\" is not a relative path inside the directory",
        ),
        (
            spec(
                "name = \"one\"\ncommands = [{ argv = [\"c\"], stdout = \"a/../o\" }]",
                CHECK,
            ),
            "\"a/../o\" is not a relative path inside the directory",
        ),
        (
            spec(
                "name = \"one\"\ncommands = [{ argv = [\"c\"], stdout = \"\" }]",
                CHECK,
            ),
            "\"\" is not a relative path inside the directory",
        ),
        (
            spec(
                &two_steps("name = \"two\"\ncommands = [{ argv = [\"c\"], stdout = \"o.txt\" }]"),
                CHECK,
            ),
            "o.txt is the stdout of two commands",
        ),
        (
            spec(STEP, "name = \"a b\"\nobjects = { prefix = \"\" }"),
            "check \"a b\": a name is one word",
        ),
        (
            spec(STEP, "name = \"\"\nobjects = { prefix = \"\" }"),
            "check \"\": a name is one word",
        ),
        (
            spec(STEP, &format!("{CHECK}\n\n[[check]]\n{CHECK}")),
            "check c: the name is used twice",
        ),
        (
            spec(STEP, "name = \"c\""),
            "check c: give exactly one of json, metric, same and objects",
        ),
        (
            spec(
                STEP,
                "name = \"c\"\nobjects = { prefix = \"\" }\nsame = { a = \"x\", b = \"y\" }",
            ),
            "check c: give exactly one of json, metric, same and objects",
        ),
        (
            spec(
                STEP,
                "name = \"c\"\nmetric = { series = \"s\", step = \"two\" }",
            ),
            "check c: there is no step two",
        ),
        (
            spec(
                STEP,
                "name = \"c\"\njson = { file = \"../x\", pointer = \"\" }",
            ),
            "\"../x\" is not a relative path inside the directory",
        ),
        (
            spec(STEP, "name = \"c\"\nsame = { a = \"x\", b = \"/y\" }"),
            "\"/y\" is not a relative path inside the directory",
        ),
        (
            spec(STEP, "name = \"c\"\nsame = { a = \"/x\", b = \"y\" }"),
            "\"/x\" is not a relative path inside the directory",
        ),
        (
            format!("[[generate]]\ntemplate = \"t\"\npath = \"x\"\ncount = 1\n\n{good}"),
            "generate x: the path needs ${n} and the count at least 1",
        ),
        (
            format!("[[generate]]\ntemplate = \"t\"\npath = \"x${{n}}\"\ncount = 0\n\n{good}"),
            "generate x${n}: the path needs ${n} and the count at least 1",
        ),
        (
            format!("[[generate]]\ntemplate = \"/t\"\npath = \"x${{n}}\"\ncount = 1\n\n{good}"),
            "\"/t\" is not a relative path inside the directory",
        ),
        (
            format!("[[generate]]\ntemplate = \"t\"\npath = \"/x${{n}}\"\ncount = 1\n\n{good}"),
            "\"/x${n}\" is not a relative path inside the directory",
        ),
    ];
    for (text, why) in cases {
        assert_eq!(Example::parse(&text), Err(why.to_owned()), "{text}");
    }
    let cleanup = format!("[[cleanup]]\nargv = [\"c\"]\nstdout = \"o.txt\"\n\n{good}");
    assert_eq!(
        Example::parse(&cleanup),
        Err("o.txt is the stdout of two commands".to_owned())
    );
}

/// Asserts the reading of a metrics page: comments and blank lines skipped; labels with spaces,
/// quotes, escapes and braces in their values, and spaces between labels, kept whole as the
/// series; a quote or backslash outside labels taken as part of the name; a timestamp dropped;
/// and a line with no value left out.
#[test]
fn a_metrics_page_is_read_by_series() {
    let page = "# TYPE a counter\n\na 1\nb{op=\"get\"} 2 1700000000\nc{l=\"x y\\\" }{\"} 3\nd{l=\"v\"}\ne\t4\n\
                q\"x 5\nr\\y 6\ns{a=\"1\", b=\"2\"} 7\n";
    let reading = parse(page);
    let expected: Reading = [
        ("a", "1"),
        ("b{op=\"get\"}", "2"),
        ("c{l=\"x y\\\" }{\"}", "3"),
        ("e", "4"),
        ("q\"x", "5"),
        ("r\\y", "6"),
        ("s{a=\"1\", b=\"2\"}", "7"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    assert_eq!(reading, expected);
}

/// Asserts how a series' rise reads: a whole number (negative too), a fraction, a number too
/// large to be an exact integer, `absent` in either reading or both, and `not a number`.
#[test]
fn a_rise_is_a_whole_number_or_says_why_it_is_not() {
    let before = parse("a 3\nb 1.5\nc 2\nd x\nf 1e3\nh 0\n");
    let after = parse("a 5\nb 2\nc 1\nd 1\ne 1\nf 1e3\nh 1e20\n");
    let rises: Vec<String> = ["a", "b", "c", "d", "e", "f", "g", "h"]
        .iter()
        .map(|s| rise(&before, &after, s))
        .collect();
    assert_eq!(
        rises,
        [
            "2",
            "0.5",
            "-1",
            "not a number",
            "absent before",
            "0",
            "absent",
            "100000000000000000000"
        ]
    );
    assert_eq!(rise(&after, &before, "e"), "absent after");
}

/// Asserts the start line gives its first address, and that other lines and a start line with no
/// address give none.
#[test]
fn the_start_line_gives_the_first_address() {
    let line = "tierstore 0.1.0+abc listen=127.0.0.1:9000,127.0.0.1:9001 mode=write-through-cache commit=abc";
    assert_eq!(
        listen_address(line),
        Some("127.0.0.1:9000".parse().unwrap())
    );
    assert_eq!(listen_address("INFO listen=127.0.0.1:1"), None);
    assert_eq!(listen_address("tierstore 0.1.0 mode=x"), None);
    assert_eq!(listen_address("tierstore 0.1.0 listen=nowhere"), None);
}

/// Asserts a read of `/metricz` that is not answered 200, or whose server is gone, is an error
/// naming the address.
#[test]
fn a_metrics_page_that_cannot_be_read_is_an_error() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let answering = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut byte = [0_u8; 1];
        while !request.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        stream
            .write_all(b"HTTP/1.0 404 Not Found\r\n\r\nno")
            .unwrap();
    });
    let error = scrape(addr).err().unwrap();
    answering.join().unwrap();
    assert_eq!(
        error.to_string(),
        format!("reading /metricz of {addr}: the answer is \"HTTP/1.0 404 Not Found\"")
    );
    let gone = tierstore_testkit::port::dead_addr();
    let error = scrape(gone).err().unwrap();
    assert!(
        error
            .to_string()
            .starts_with(&format!("reading /metricz of {gone}: ")),
        "{error}"
    );
}

/// Asserts where the runner finds the client's program, as `${client_dir}`: a name with a `/` is
/// its own directory (taken from the work directory when relative, and none for `/`); a bare name
/// is in the first directory of the search path that holds an executable file of that name,
/// passing a directory of that name and a file without an execute bit, with relative and empty
/// directories taken from the work directory and no search path searching the work directory
/// alone; and a name no directory holds is nowhere.
#[test]
fn the_client_is_found_where_the_system_would_start_it() {
    let dir = scratch("program-dir");
    let work = dir.path().join("work");
    let make = |path: &Path, mode: u32| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let (subdir, plain, exec) = (
        dir.path().join("a"),
        dir.path().join("b"),
        dir.path().join("c"),
    );
    std::fs::create_dir_all(subdir.join("tool")).unwrap();
    make(&plain.join("tool"), 0o644);
    make(&exec.join("tool"), 0o700);
    make(&work.join("rel/tool"), 0o755);
    make(&work.join("tool"), 0o755);

    assert_eq!(
        program_dir("/opt/x/tool", None, &work),
        Some(PathBuf::from("/opt/x"))
    );
    assert_eq!(program_dir("bin/tool", None, &work), Some(work.join("bin")));
    assert_eq!(program_dir("/", None, &work), None);

    let path = std::env::join_paths([&subdir, &plain, &exec, &work.join("rel")]).unwrap();
    assert_eq!(program_dir("tool", Some(&path), &work), Some(exec.clone()));
    let path = std::env::join_paths([subdir.as_path(), Path::new("rel"), exec.as_path()]).unwrap();
    assert_eq!(
        program_dir("tool", Some(&path), &work),
        Some(work.join("rel"))
    );
    let path = std::env::join_paths([plain.as_path(), Path::new("")]).unwrap();
    assert_eq!(program_dir("tool", Some(&path), &work), Some(work.clone()));
    assert_eq!(program_dir("tool", None, &work), Some(work.clone()));
    assert_eq!(
        program_dir("tool", Some(OsStr::new("")), &work),
        Some(work.clone())
    );
    let path = std::env::join_paths([&subdir, &plain]).unwrap();
    assert_eq!(program_dir("tool", Some(&path), &work), None);
    assert_eq!(program_dir("other", Some(&path), &work), None);
}
