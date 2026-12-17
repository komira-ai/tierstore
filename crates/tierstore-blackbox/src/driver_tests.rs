//! The driver's flags, and its run of the cases over rigs of the tests (the model of a node of
//! the cases' tests); the program itself is in `tests/driver.rs`.

use std::collections::VecDeque;

use super::*;
use crate::cases::model::Model;

fn args(flags: &[&str]) -> Result<Args, clap::Error> {
    let mut all = vec![
        "tierstore-blackbox",
        "--tierstore",
        "/t",
        "--fake-s3",
        "/f",
        "--scratch",
        "/s",
    ];
    all.extend_from_slice(flags);
    Args::try_parse_from(all)
}

/// Asserts that with no flag but the three paths the cases' numbers are the plan's, and that
/// each number's flag sets it.
#[test]
fn the_numbers_are_the_plans_unless_a_flag_sets_them() {
    assert_eq!(args(&[]).unwrap().params(), Params::defaults());
    let set = args(&[
        "--cycles",
        "7",
        "--max-placements",
        "4",
        "--burst",
        "2",
        "--prepares",
        "30",
        "--arrival-secs",
        "3",
        "--stall-secs",
        "9",
        "--stall-files",
        "100",
        "--memory-bound-mib",
        "64",
        "--errors-secs",
        "5",
        "--handover-trees",
        "12",
        "--sample-secs",
        "2",
    ])
    .unwrap()
    .params();
    assert_eq!(
        set,
        Params {
            cycles: 7,
            max_placements: 4,
            burst: 2,
            prepares: 30,
            arrival: Duration::from_secs(3),
            stall: Duration::from_secs(9),
            stall_files: 100,
            memory_bound: 64 << 20,
            errors_for: Duration::from_secs(5),
            handover_trees: 12,
            sample: Duration::from_secs(2),
            ..Params::defaults()
        }
    );
}

/// Asserts that flags the cases cannot run with are refused: a case of no name (the names
/// given), no `--max-placements`, `--prepares` or `--sample-secs` of 0, and a missing path.
#[test]
fn flags_the_cases_cannot_run_with_are_refused() {
    let refused = args(&["--case", "t9"]).unwrap_err().to_string();
    assert!(
        refused.contains(
            "no case \"t9\"; the cases: start-without-fs, node-file, presentation, t1-cycles, t2-placements, release-burst, t3-stall, restart, restart-held, upstream-errors, disk-full, fuse-handover, fuse-stalled, fuse-lost-reply, fuse-ways, switch"
        ),
        "{refused}"
    );
    for zero in ["--max-placements", "--prepares", "--sample-secs"] {
        assert!(args(&[zero, "0"]).is_err(), "{zero}");
    }
    assert!(Args::try_parse_from(["tierstore-blackbox", "--tierstore", "/t"]).is_err());
}

/// Asserts that the cases run in the driver's order whatever order they are named in, each once;
/// that with none named every case runs; and that `disk-full` is refused without a small disk,
/// named or not.
#[test]
fn the_cases_run_in_order_and_disk_full_needs_a_small_disk() {
    let named = args(&[
        "--case",
        "restart",
        "--case",
        "t1-cycles",
        "--case",
        "restart",
    ]);
    assert_eq!(
        named.unwrap().cases(),
        Ok(vec![Case::Cycles, Case::Restart])
    );
    let every = args(&["--small-disk", "/d"]).unwrap().cases();
    let unnamed: Vec<Case> = Case::ALL.into_iter().filter(|c| !c.named_only()).collect();
    assert_eq!(every, Ok(unnamed));
    let refused = "the case disk-full needs --small-disk, a file system of its own that it fills; give one, or name the other cases with --case";
    assert_eq!(args(&[]).unwrap().cases(), Err(refused.to_owned()));
    assert_eq!(
        args(&["--case", "disk-full"]).unwrap().cases(),
        Err(refused.to_owned())
    );
}

/// Asserts that the three flags are the programs and the scratch directory as given, and that a
/// root is the package's binary under it, the `fake-s3` beside the driver and a scratch directory
/// under it, made (again, when it is there); that under a root only the cases with no mount run
/// unless cases are named; and that a root does not go with the three flags.
#[test]
fn a_root_stands_for_the_packages_binary_the_fake_beside_the_driver_and_its_scratch() {
    let given = args(&[]).unwrap().programs(Ok(PathBuf::from("/b/d")));
    let flagged = Programs {
        tierstore: PathBuf::from("/t"),
        fake_s3: PathBuf::from("/f"),
        scratch: PathBuf::from("/s"),
        switch: None,
    };
    assert_eq!(given, Ok(flagged));

    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "blackbox-root");
    let root = dir.path().to_str().unwrap();
    let rooted = Args::try_parse_from(["tierstore-blackbox", root]).unwrap();
    let want = Programs {
        tierstore: dir.path().join("usr/libexec/tierstore/tierstore"),
        fake_s3: PathBuf::from("/b/fake-s3"),
        scratch: dir.path().join("var/tmp/tierstore-blackbox"),
        switch: None,
    };
    for _ in 0..2 {
        assert_eq!(rooted.programs(Ok(PathBuf::from("/b/d"))), Ok(want.clone()));
        assert!(want.scratch.is_dir());
    }
    let under_root = rooted.cases().unwrap();
    assert!(under_root.contains(&Case::NoFs), "{under_root:?}");
    assert!(!under_root.contains(&Case::OwnerReads), "{under_root:?}");
    let named = Args::try_parse_from(["tierstore-blackbox", root, "--case", "t1-cycles"]).unwrap();
    assert_eq!(named.cases(), Ok(vec![Case::Cycles]));

    for flag in ["--tierstore", "--fake-s3", "--scratch"] {
        let both = Args::try_parse_from(["tierstore-blackbox", root, flag, "/x"]);
        assert!(both.is_err(), "{flag}");
    }
}

/// Asserts that `--tierstore-from` and `--tierstore-to` are the binaries of the units `a` and `b`
/// of the case `switch`, with the three flags or with a root, beside `--tierstore`, which the other
/// cases keep; and that either one alone is refused, naming the other. Catches a driver that runs
/// the switch on one binary when two are given, or takes half of the pair.
#[test]
fn the_two_binaries_of_the_switch_are_given_together() {
    let pair = Some((PathBuf::from("/r"), PathBuf::from("/m")));
    let both = args(&["--tierstore-from", "/r", "--tierstore-to", "/m"]).unwrap();
    let flagged = Programs {
        tierstore: PathBuf::from("/t"),
        fake_s3: PathBuf::from("/f"),
        scratch: PathBuf::from("/s"),
        switch: pair.clone(),
    };
    assert_eq!(both.programs(Ok(PathBuf::from("/b/d"))), Ok(flagged));

    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "blackbox-root-pair");
    let root = dir.path().to_str().unwrap();
    let rooted = Args::try_parse_from([
        "tierstore-blackbox",
        root,
        "--tierstore-from",
        "/r",
        "--tierstore-to",
        "/m",
    ])
    .unwrap();
    let programs = rooted.programs(Ok(PathBuf::from("/b/d"))).unwrap();
    assert_eq!(programs.switch, pair);
    assert_eq!(
        programs.tierstore,
        dir.path().join("usr/libexec/tierstore/tierstore")
    );

    for (given, missing) in [
        ("--tierstore-from", "--tierstore-to"),
        ("--tierstore-to", "--tierstore-from"),
    ] {
        let refused = args(&[given, "/x"]).unwrap_err();
        assert_eq!(
            refused.kind(),
            clap::error::ErrorKind::MissingRequiredArgument,
            "{given}"
        );
        assert!(refused.to_string().contains(missing), "{given}: {refused}");
    }
}

/// Asserts that each binary a flag names (`--tierstore`, `--tierstore-from`, `--tierstore-to`)
/// must be there: the first one that is not is refused with its flag, its path and the system's
/// reason; when every one is there, or a root stands for `--tierstore`, nothing is refused.
/// Catches a run that starts its cases with a binary that is not there and reports each case
/// failed in place of naming the flag.
#[test]
fn a_missing_binary_is_refused_by_name() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "blackbox-binaries");
    let there = dir.path().join("there");
    std::fs::write(&there, b"x").unwrap();
    let gone = dir.path().join("gone");
    let (there, gone) = (there.to_str().unwrap(), gone.to_str().unwrap());
    let run = |tierstore: &str, pair: Option<(&str, &str)>| {
        let mut all = vec!["tierstore-blackbox", "--tierstore", tierstore];
        all.extend(["--fake-s3", "/f", "--scratch", "/s"]);
        if let Some((from, to)) = pair {
            all.extend(["--tierstore-from", from, "--tierstore-to", to]);
        }
        Args::try_parse_from(all).unwrap().binaries()
    };
    let absent = "No such file or directory (os error 2)";
    assert_eq!(run(there, None), Ok(()));
    assert_eq!(run(there, Some((there, there))), Ok(()));
    assert_eq!(
        run(gone, Some((there, there))),
        Err(format!("--tierstore {gone}: {absent}"))
    );
    assert_eq!(
        run(there, Some((gone, there))),
        Err(format!("--tierstore-from {gone}: {absent}"))
    );
    assert_eq!(
        run(there, Some((there, gone))),
        Err(format!("--tierstore-to {gone}: {absent}"))
    );
    assert_eq!(
        run(gone, Some((gone, gone))),
        Err(format!("--tierstore {gone}: {absent}"))
    );

    let rooted = Args::try_parse_from(["tierstore-blackbox", "/no/such/root"]).unwrap();
    assert_eq!(rooted.binaries(), Ok(()));
    let rooted_pair = Args::try_parse_from([
        "tierstore-blackbox",
        "/no/such/root",
        "--tierstore-from",
        there,
        "--tierstore-to",
        gone,
    ])
    .unwrap();
    assert_eq!(
        rooted_pair.binaries(),
        Err(format!("--tierstore-to {gone}: {absent}"))
    );
}

/// Asserts what a run that cannot find its programs says: the driver's own path not read, a
/// driver in no directory, a scratch directory that cannot be made, and no root and no flags.
#[test]
fn a_run_that_cannot_find_its_programs_says_why() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "blackbox-root-refused");
    let file = dir.path().join("a-file");
    std::fs::write(&file, b"x").unwrap();
    let rooted = Args::try_parse_from(["tierstore-blackbox", file.to_str().unwrap()]).unwrap();
    let unread = std::io::Error::new(std::io::ErrorKind::NotFound, "gone");
    assert_eq!(
        rooted.programs(Err(unread)),
        Err("the path of this program: gone".to_owned())
    );
    assert_eq!(
        rooted.programs(Ok(PathBuf::from("/"))),
        Err("/ is in no directory".to_owned())
    );
    let blocked = rooted.programs(Ok(PathBuf::from("/b/d"))).unwrap_err();
    let scratch = file.join("var/tmp/tierstore-blackbox");
    assert!(
        blocked.starts_with(&format!("{}: ", scratch.display())),
        "{blocked}"
    );

    let mut bare = rooted;
    bare.root = None;
    assert_eq!(
        bare.programs(Ok(PathBuf::from("/b/d"))),
        Err("--tierstore, --fake-s3 and --scratch are needed without a root".to_owned())
    );
}

/// Rigs of the tests: a healthy model for each case but those it fails to start, and models whose
/// stop fails, if set.
struct Models {
    refused: Vec<Case>,
    stop: VecDeque<Option<String>>,
    started: Vec<Case>,
}

impl Rigs for Models {
    type Rig = Model;

    async fn start(&mut self, case: Case, _params: &Params) -> Result<Model, String> {
        self.started.push(case);
        if self.refused.contains(&case) {
            return Err("no node".to_owned());
        }
        let mut model = Model::healthy();
        model.stop_fails = self.stop.pop_front().flatten();
        Ok(model)
    }
}

/// Asserts that the driver runs each case on a rig of its own and prints a line for it: PASS
/// with what it saw, and FAIL with what failed, for a rig that did not start and for one that
/// did not stop; and that it says whether every case passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_case_runs_on_its_own_rig_and_gets_a_line() {
    let mut models = Models {
        refused: Vec::new(),
        stop: VecDeque::new(),
        started: Vec::new(),
    };
    let mut out = Vec::new();
    let cases = [Case::Cycles, Case::Restart];
    assert!(drive(&mut models, &cases, &Params::defaults(), &mut out).await);
    assert_eq!(models.started, cases);
    let text = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "PASS t1-cycles: 2100 cycles in 0ns; no placement left 0ns after the last Release"
    );
    assert!(lines[1].starts_with("PASS restart: "), "{text}");

    let mut models = Models {
        refused: vec![Case::Cycles],
        stop: VecDeque::from([Some("SIGTERM to tierstore: no such process".to_owned())]),
        started: Vec::new(),
    };
    let mut out = Vec::new();
    assert!(!drive(&mut models, &cases, &Params::defaults(), &mut out).await);
    let text = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "FAIL t1-cycles: the rig did not start: no node (saw: )"
    );
    assert!(
        lines[1].starts_with(
            "FAIL restart: stopping the rig: SIGTERM to tierstore: no such process (saw: killed right after"
        ),
        "{text}"
    );
}

/// Asserts the exit status of a run: 0 when every case passed, 1 when one failed, and 1, said on
/// standard error, when the run's runtime could not be made.
#[test]
fn a_run_exits_0_when_every_case_passed_and_1_otherwise() {
    let mut err = Vec::new();
    assert_eq!(exit_of(Ok(true), &mut err), ExitCode::SUCCESS);
    assert_eq!(exit_of(Ok(false), &mut err), ExitCode::from(1));
    assert!(err.is_empty());
    let refused = std::io::Error::other("no threads");
    assert_eq!(exit_of(Err(refused), &mut err), ExitCode::from(1));
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "tierstore-blackbox: the runtime: no threads\n"
    );
}

/// Asserts that a cache's budget is half its file system's size: at most 1024 MiB on the scratch,
/// so a farm job's file system of 1 GiB gets 512 MiB, which the node takes under its free floor
/// of 10 percent; on the case's own small disk, half of it however large; never under 1 MiB.
#[test]
fn a_budget_is_half_its_file_system_and_at_most_1024_mib_on_the_scratch() {
    const GIB: u64 = 1 << 30;
    assert_eq!(budget_mib(GIB, false), 512);
    assert_eq!(budget_mib(100 * GIB, false), 1024);
    assert_eq!(budget_mib(100 * GIB, true), 51_200);
    assert_eq!(budget_mib(256 << 20, true), 128);
    assert_eq!(budget_mib(1 << 20, true), 1);
}

/// Asserts the command that runs a stand-in job: this program in a user namespace of its own
/// whose uid and gid are 1000, a farm job's in its container; and that a program whose path
/// cannot be had is run by its name.
#[test]
fn a_stand_in_job_is_this_program_as_uid_1000_of_a_namespace_of_its_own() {
    assert_eq!(
        stand_in_job(Path::new("/b/tierstore-blackbox")),
        [
            "unshare",
            "--user",
            "--map-user=1000",
            "--map-group=1000",
            "/b/tierstore-blackbox"
        ]
        .map(OsString::from)
    );
    assert_eq!(
        exe_or_name(Ok(PathBuf::from("/b/d"))),
        PathBuf::from("/b/d")
    );
    assert_eq!(
        exe_or_name(Err(std::io::Error::other("gone"))),
        PathBuf::from("tierstore-blackbox")
    );
}

/// Asserts when a run goes into namespaces of its own: only when it selects a case that mounts, is
/// not inside them already, and is not root.
#[test]
fn a_run_that_mounts_and_is_not_root_goes_into_namespaces_of_its_own() {
    let mounting = [Case::NoFs, Case::Switch];
    assert!(needs_namespace(&mounting, false, false));
    assert!(!needs_namespace(&mounting, true, false));
    assert!(!needs_namespace(&mounting, false, true));
    assert!(!needs_namespace(&[Case::NoFs], false, false));
    assert!(!needs_namespace(&[], false, false));
}

/// Asserts the command that runs the program again: `unshare` with a user namespace whose user is
/// mapped to root and a mount namespace, then the program, its own arguments in order, and last the
/// flag that says it is inside, which the driver's flags take.
#[test]
fn the_program_runs_again_under_unshare_with_its_arguments_and_the_inside_flag() {
    let command = in_namespace(
        Path::new("/b/tierstore-blackbox"),
        ["--case", "switch", "/root"].map(OsString::from),
    );
    assert_eq!(command.get_program(), "unshare");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        [
            "--user",
            "--map-root-user",
            "--mount",
            "/b/tierstore-blackbox",
            "--case",
            "switch",
            "/root",
            "--in-namespace"
        ]
    );
    assert!(args(&["--in-namespace"]).unwrap().in_namespace);
    assert!(!args(&[]).unwrap().in_namespace);
}

/// Asserts that a program run again gives its exit status as the run's, 1 for one that a signal
/// ended, and 1 with the reason on standard error for one that cannot be started.
#[test]
fn a_run_again_exits_as_the_program_does() {
    let mut err = Vec::new();
    let sh = |script: &str| {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(script);
        command
    };
    assert_eq!(rerun(&mut sh("exit 0"), &mut err), ExitCode::SUCCESS);
    assert_eq!(rerun(&mut sh("exit 3"), &mut err), ExitCode::from(3));
    assert_eq!(rerun(&mut sh("kill -9 $$"), &mut err), ExitCode::from(1));
    assert!(err.is_empty());
    let mut missing = Command::new("/no/such/unshare");
    assert_eq!(rerun(&mut missing, &mut err), ExitCode::from(1));
    let said = String::from_utf8(err).unwrap();
    assert!(said.starts_with("tierstore-blackbox: unshare: "), "{said}");
}

/// Asserts that the program runs itself again by `unshare` with its arguments, and exits as that
/// run does, and that a path of the program that cannot be had is said and is status 1. Catches a
/// driver that runs the mounting cases outside the namespaces it needs, or ends without a reason.
#[test]
fn the_program_runs_itself_again_in_namespaces_or_says_why_it_cannot() {
    let mut err = Vec::new();
    let mut ran = Vec::new();
    let code = into_namespaces_saying(
        Ok(PathBuf::from("/root/tierstore-blackbox")),
        ["--case", "switch", "/root"].map(OsString::from),
        |command| {
            ran.push(command.get_program().to_owned());
            ExitCode::from(4)
        },
        &mut err,
    );
    assert_eq!(code, ExitCode::from(4));
    assert_eq!(ran, [OsString::from("unshare")]);
    assert!(err.is_empty());
    let code = into_namespaces_saying(
        Err(std::io::Error::other("gone")),
        Vec::<OsString>::new(),
        |_| panic!("nothing runs without the program's path"),
        &mut err,
    );
    assert_eq!(code, ExitCode::from(1));
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "tierstore-blackbox: the path of this program: gone\n"
    );
}

/// Asserts that the namespaces' entry with this program's own standard error runs the command it
/// is given. Catches a wrapper that drops the program's arguments.
#[test]
fn the_entry_with_the_programs_own_error_runs_the_command() {
    let mut args = Vec::new();
    let code = into_namespaces(
        Ok(PathBuf::from("/x")),
        [OsString::from("/root")],
        |command| {
            args = command.get_args().map(OsString::from).collect();
            ExitCode::SUCCESS
        },
    );
    assert_eq!(code, ExitCode::SUCCESS);
    assert!(args.contains(&OsString::from("/root")), "{args:?}");
    assert_eq!(args.last(), Some(&OsString::from("--in-namespace")));
}

/// Asserts that a run given the root alone reads its cases and flags from the file beside the
/// program (one per line, blank lines skipped) before the root; that the file is not read when
/// more than the root is given or the program's path is not known; that a missing file leaves the
/// root alone; and that a file that cannot be read is said and refused with status 2.
#[test]
fn a_root_alone_takes_its_flags_from_the_file_beside_the_driver() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "blackbox-args-file");
    let exe = dir.path().join("tierstore-blackbox");
    let root = OsString::from("/root");
    let none = with_args_file(vec![root.clone()], &Ok(exe.clone()), ARGS_FILE).unwrap();
    assert_eq!(none, vec![root.clone()]);

    std::fs::write(
        dir.path().join(ARGS_FILE),
        "--case\nfuse-handover\n\n--fs-threads\n64\n",
    )
    .unwrap();
    let argv = vec![OsString::from("tierstore-blackbox"), root.clone()];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (args, given) = parse(argv, &Ok(exe.clone()), &mut out, &mut err).unwrap();
    let want: Vec<OsString> = ["--case", "fuse-handover", "--fs-threads", "64", "/root"]
        .into_iter()
        .map(OsString::from)
        .collect();
    assert_eq!(given, want);
    assert_eq!(args.cases().unwrap(), vec![Case::FuseHandOver]);
    assert_eq!(args.params().fs_threads, 64);
    assert_eq!(args.root, Some(PathBuf::from("/root")));

    let two = vec![OsString::from("--case"), OsString::from("switch")];
    assert_eq!(
        with_args_file(two.clone(), &Ok(exe.clone()), ARGS_FILE).unwrap(),
        two
    );
    let unknown = Err(std::io::Error::other("gone"));
    assert_eq!(
        with_args_file(vec![root.clone()], &unknown, ARGS_FILE).unwrap(),
        vec![root.clone()]
    );

    let blocked = dir.path().join("blocked");
    std::fs::create_dir_all(blocked.join(ARGS_FILE)).unwrap();
    let argv = vec![OsString::from("tierstore-blackbox"), root];
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let refused = parse(
        argv,
        &Ok(blocked.join("tierstore-blackbox")),
        &mut out,
        &mut err,
    );
    assert_eq!(refused.err(), Some(ExitCode::from(2)));
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!(
            "tierstore-blackbox: {}: Is a directory (os error 21)\n",
            blocked.join(ARGS_FILE).display()
        )
    );
    assert!(out.is_empty());
}

/// Asserts that refused flags are said on standard error with clap's status 2, and that `--help`
/// is said on standard output with status 0; an empty command line parses as no program.
#[test]
fn refused_flags_and_help_are_said_where_clap_says_them() {
    let exe = Err(std::io::Error::other("gone"));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let argv = vec![
        OsString::from("tierstore-blackbox"),
        OsString::from("--nope"),
    ];
    assert_eq!(
        parse(argv, &exe, &mut out, &mut err).err(),
        Some(ExitCode::from(2))
    );
    assert!(out.is_empty());
    assert!(String::from_utf8(err).unwrap().contains("--nope"));

    let (mut out, mut err) = (Vec::new(), Vec::new());
    let argv = vec![
        OsString::from("tierstore-blackbox"),
        OsString::from("--help"),
    ];
    assert_eq!(
        parse(argv, &exe, &mut out, &mut err).err(),
        Some(ExitCode::SUCCESS)
    );
    assert!(err.is_empty());
    assert!(String::from_utf8(out).unwrap().contains("fuse-lost-reply"));

    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert!(parse(Vec::new(), &exe, &mut out, &mut err).is_err());
}

/// Asserts the tuning of each case's node: the node's defaults but for the fuse cases, which have
/// the fs threads of the params and the put interface, and, for the two that stall the upstream,
/// the fill's timeout of the params and trees whose first Mount reads no file.
#[test]
fn the_fuse_cases_tune_their_node() {
    let mut params = Params::defaults();
    params.fs_threads = 64;
    assert_eq!(tuning(Case::Switch, &params), Tuning::default());
    let handover = tuning(Case::FuseHandOver, &params);
    assert_eq!(
        handover,
        Tuning {
            fs_threads: Some(64),
            fetch_timeout: None,
            put: true,
            lazy_trees: false,
        }
    );
    assert_eq!(tuning(Case::FuseWays, &params), handover);
    let stalled = Tuning {
        fs_threads: Some(64),
        fetch_timeout: Some(params.cold_fetch_timeout),
        put: true,
        lazy_trees: true,
    };
    assert_eq!(tuning(Case::FuseStalled, &params), stalled);
    assert_eq!(tuning(Case::FuseLostReply, &params), stalled);
}

/// Asserts that the cases of write-behind ownership run only when they are named: a run of every
/// case and a run under a root leave them out, and `--case` names them (with any other case).
#[test]
fn the_ownership_cases_run_only_when_named() {
    let named = args(&[
        "--small-disk",
        "/d",
        "--case",
        "claims-upstream",
        "--case",
        "owner-reads",
    ])
    .unwrap();
    assert_eq!(
        named.cases(),
        Ok(vec![Case::OwnerReads, Case::ClaimsUpstream])
    );
    let every = args(&["--small-disk", "/d"]).unwrap().cases().unwrap();
    assert!(!every.contains(&Case::OwnerReads) && !every.contains(&Case::ClaimsUpstream));
    let rooted = Args::try_parse_from(["tierstore-blackbox", "/r"]).unwrap();
    let under_root = rooted.cases().unwrap();
    assert!(under_root.contains(&Case::NoFs), "{under_root:?}");
    assert!(!under_root.contains(&Case::OwnerReads), "{under_root:?}");
    let owned =
        Args::try_parse_from(["tierstore-blackbox", "/r", "--case", "owner-reads"]).unwrap();
    assert_eq!(owned.cases(), Ok(vec![Case::OwnerReads]));
    // They need no namespace: they mount nothing.
    assert!(!needs_namespace(
        &[Case::OwnerReads, Case::ClaimsUpstream],
        false,
        false
    ));
}

/// Asserts that the SeaweedFS program is the flag's, or `usr/bin/weed` of the root, or none;
/// that a flag that names a program that is not there is refused by name like the other binaries;
/// and that each ownership case gets the rig it needs: `owner-reads` a second node and the peer
/// channel, `claims-upstream` the program, or a refusal that says what to give without one, and
/// every other case none.
#[test]
fn the_seaweed_program_and_the_rig_of_each_ownership_case() {
    assert_eq!(args(&[]).unwrap().weed(), None);
    assert_eq!(
        args(&["--weed", "/w/weed"]).unwrap().weed(),
        Some(PathBuf::from("/w/weed"))
    );
    let rooted = Args::try_parse_from(["tierstore-blackbox", "/r"]).unwrap();
    assert_eq!(rooted.weed(), Some(PathBuf::from("/r/usr/bin/weed")));
    let flagged = Args::try_parse_from(["tierstore-blackbox", "/r", "--weed", "/w/weed"]).unwrap();
    assert_eq!(flagged.weed(), Some(PathBuf::from("/w/weed")));

    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "blackbox-weed");
    let (there, gone) = (dir.path().join("there"), dir.path().join("gone"));
    std::fs::write(&there, b"x").unwrap();
    let missing = Args::try_parse_from([
        "tierstore-blackbox",
        "--tierstore",
        there.to_str().unwrap(),
        "--fake-s3",
        "/f",
        "--scratch",
        "/s",
        "--weed",
        gone.to_str().unwrap(),
    ])
    .unwrap();
    let refused = missing.binaries().unwrap_err();
    assert_eq!(
        refused,
        format!(
            "--weed {}: No such file or directory (os error 2)",
            gone.display()
        )
    );

    assert_eq!(ownership_of(Case::Cycles, None), Ok(None));
    assert_eq!(
        ownership_of(Case::OwnerReads, None),
        Ok(Some(Ownership {
            second: true,
            peers: true,
            weed: None
        }))
    );
    assert_eq!(
        ownership_of(Case::ClaimsUpstream, Some(PathBuf::from("/w/weed"))),
        Ok(Some(Ownership {
            second: false,
            peers: false,
            weed: Some(PathBuf::from("/w/weed"))
        }))
    );
    assert_eq!(
        ownership_of(Case::ClaimsUpstream, None),
        Err("the case claims-upstream needs the SeaweedFS program: give --weed, or a root that has usr/bin/weed".to_owned())
    );
}
