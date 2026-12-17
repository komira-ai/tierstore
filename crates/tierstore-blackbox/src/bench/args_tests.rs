//! The flags of the bench and the programs they name.

use tierstore_testkit::dir::TestDir;

use super::*;

fn parse(flags: &[&str]) -> Result<Args, clap::Error> {
    Args::try_parse_from(std::iter::once("tierstore-bench").chain(flags.iter().copied()))
}

/// Asserts the defaults of the tunables, the plan they make, and that every tunable is taken from
/// its flag.
#[test]
fn the_tunables_have_their_defaults_and_their_flags() {
    let args = parse(&["--tierstore", "t", "--fake-s3", "f", "--scratch", "s"]).unwrap();
    assert_eq!(
        args.plan(),
        Plan {
            put_count: 30,
            miss_count: 30,
            objects: 32,
            readers: 16,
            hit_rounds: 4,
            object_bytes: 8 << 20,
        }
    );
    assert_eq!(args.upstream_delay_ms(), 10);
    let args = parse(&[
        "--tierstore",
        "t",
        "--fake-s3",
        "f",
        "--scratch",
        "s",
        "--put-count",
        "1",
        "--miss-count",
        "2",
        "--objects",
        "3",
        "--readers",
        "4",
        "--hit-rounds",
        "5",
        "--object-mib",
        "6",
        "--upstream-delay-ms",
        "0",
    ])
    .unwrap();
    assert_eq!(
        args.plan(),
        Plan {
            put_count: 1,
            miss_count: 2,
            objects: 3,
            readers: 4,
            hit_rounds: 5,
            object_bytes: 6 << 20,
        }
    );
    assert_eq!(args.upstream_delay_ms(), 0);
}

/// Asserts the flags the program refuses: a root with a flag of the other form, neither form, a
/// count of 0 and an object of over 64 MiB.
#[test]
fn flags_that_do_not_fit_are_refused() {
    assert!(parse(&["/root", "--scratch", "s"]).is_err());
    assert!(parse(&[]).is_err());
    assert!(parse(&["--tierstore", "t", "--fake-s3", "f"]).is_err());
    for flag in [
        "--put-count",
        "--miss-count",
        "--objects",
        "--readers",
        "--hit-rounds",
    ] {
        assert!(parse(&["/root", flag, "0"]).is_err(), "{flag}");
    }
    assert!(parse(&["/root", "--object-mib", "65"]).is_err());
    assert!(parse(&["/root", "--object-mib", "0"]).is_err());
    assert!(parse(&["/root"]).is_ok());
}

/// Asserts that a run is the passthrough passes unless the heap pass is asked for, and that the heap
/// pass has its defaults (24 minutes, 15 s of rest, a sample every 5 s, the cycle of 64, 256, 512
/// and 128 readers), a plan of its objects alone (no PUT, no miss, one reader the most that is
/// cut to), and each of its flags taken from the command line.
#[test]
fn the_heap_pass_has_its_defaults_and_its_flags() {
    assert_eq!(parse(&["/root"]).unwrap().heap(), None);
    let args = parse(&["/root", "--pass", "heap"]).unwrap();
    assert_eq!(
        args.heap(),
        Some(Heap {
            minutes: 24,
            idle: Duration::from_secs(15),
            sample: Duration::from_secs(5),
            readers: vec![64, 256, 512, 128],
        })
    );
    assert_eq!(
        args.plan(),
        Plan {
            put_count: 0,
            miss_count: 0,
            objects: 32,
            readers: 1,
            hit_rounds: 0,
            object_bytes: 8 << 20,
        }
    );
    let args = parse(&[
        "--pass",
        "heap",
        "--heap-minutes",
        "0",
        "--heap-idle-secs",
        "3",
        "--sample-secs",
        "2",
        "--heap-readers",
        "5,6",
        "--objects",
        "7",
        "--object-mib",
        "2",
        "/root",
    ])
    .unwrap();
    assert_eq!(
        args.heap(),
        Some(Heap {
            minutes: 0,
            idle: Duration::from_secs(3),
            sample: Duration::from_secs(2),
            readers: vec![5, 6],
        })
    );
    assert_eq!(args.plan().objects, 7);
    assert_eq!(args.plan().object_bytes, 2 << 20);
    let passes = parse(&["--pass", "passthrough", "/root"]).unwrap();
    assert_eq!(passes.heap(), None);
    assert_eq!(passes.plan().put_count, 30);
}

/// Asserts that the heap pass's flags that are 0 where they must not be, a list of readers with a
/// zero or a word in it, and a pass that is not one are refused.
#[test]
fn the_heap_flags_are_refused_when_they_do_not_fit() {
    for flags in [
        ["--heap-idle-secs", "0"],
        ["--sample-secs", "0"],
        ["--heap-readers", "0"],
        ["--heap-readers", "4,x"],
        ["--pass", "other"],
        ["--heap-minutes", "-1"],
    ] {
        assert!(parse(&["/root", flags[0], flags[1]]).is_err(), "{flags:?}");
    }
}

/// Asserts that a run is the crash pass only when it is asked for, with its defaults (crashes at
/// 20,000 and 80,000 objects of 1,024 bytes, 16 readers, 35 s to settle, 600 s to wait) and a plan
/// of one object of that size, and each of its flags taken from the command line; and that its
/// flags that do not fit are refused.
#[test]
fn the_crash_pass_has_its_defaults_and_its_flags() {
    assert_eq!(parse(&["/root"]).unwrap().crash(), None);
    assert_eq!(parse(&["/root", "--pass", "heap"]).unwrap().crash(), None);
    let args = parse(&["/root", "--pass", "crash"]).unwrap();
    assert_eq!(args.heap(), None);
    assert_eq!(
        args.crash(),
        Some(Crash {
            objects: vec![20_000, 80_000],
            object_bytes: 1024,
            lanes: 16,
            settle: Duration::from_secs(35),
            wait: Duration::from_secs(600),
        })
    );
    assert_eq!(
        args.plan(),
        Plan {
            put_count: 0,
            miss_count: 0,
            objects: 1,
            readers: 1,
            hit_rounds: 0,
            object_bytes: 1024,
        }
    );
    let args = parse(&[
        "--pass",
        "crash",
        "--crash-objects",
        "3,5",
        "--crash-object-bytes",
        "100",
        "--crash-lanes",
        "2",
        "--crash-settle-secs",
        "0",
        "--crash-wait-secs",
        "9",
        "/root",
    ])
    .unwrap();
    assert_eq!(
        args.crash(),
        Some(Crash {
            objects: vec![3, 5],
            object_bytes: 100,
            lanes: 2,
            settle: Duration::ZERO,
            wait: Duration::from_secs(9),
        })
    );
    for flags in [
        ["--crash-objects", "0"],
        ["--crash-objects", "4,x"],
        ["--crash-object-bytes", "0"],
        ["--crash-object-bytes", "1048577"],
        ["--crash-lanes", "0"],
        ["--crash-settle-secs", "-1"],
        ["--crash-wait-secs", "x"],
    ] {
        assert!(parse(&["/root", flags[0], flags[1]]).is_err(), "{flags:?}");
    }
}

/// Asserts the programs of the flags' form as given, those of a root (the package's binary, the
/// fake beside this program, the root's scratch directory made), and why a root's programs are not
/// known: a path of this program that is not known, or one in no directory, or a root whose scratch
/// directory cannot be made.
#[test]
fn the_programs_are_the_flags_or_those_under_a_root() {
    let args = parse(&["--tierstore", "t", "--fake-s3", "f", "--scratch", "s"]).unwrap();
    let given = args.programs(Err(std::io::Error::other("unused"))).unwrap();
    assert_eq!(
        given,
        Programs {
            tierstore: "t".into(),
            fake_s3: "f".into(),
            scratch: "s".into()
        }
    );
    let dir = TestDir::under(std::env::temp_dir(), "bench-args");
    let root = dir.path().to_str().unwrap();
    let args = parse(&[root]).unwrap();
    let under = args
        .programs(Ok("/farm/bin/tierstore-bench".into()))
        .unwrap();
    assert_eq!(
        under.tierstore,
        dir.path().join("usr/libexec/tierstore/tierstore")
    );
    assert_eq!(under.fake_s3, PathBuf::from("/farm/bin/fake-s3"));
    assert_eq!(under.scratch, dir.path().join("var/tmp/tierstore-bench"));
    assert!(under.scratch.is_dir());
    let unknown = args
        .programs(Err(std::io::Error::other("gone")))
        .unwrap_err();
    assert_eq!(unknown, "the path of this program: gone");
    let nowhere = args.programs(Ok("/".into())).unwrap_err();
    assert_eq!(nowhere, "/ is in no directory");
    let blocked = TestDir::under(std::env::temp_dir(), "bench-args-blocked");
    std::fs::write(blocked.path().join("var"), b"a file").unwrap();
    let refused = parse(&[blocked.path().to_str().unwrap()])
        .unwrap()
        .programs(Ok("/farm/bin/tierstore-bench".into()))
        .unwrap_err();
    assert!(
        refused.starts_with(&format!(
            "{}: ",
            blocked.path().join("var/tmp/tierstore-bench").display()
        )),
        "{refused}"
    );
}

/// Asserts that without a root, a program or directory flag that is missing (which the flag parser
/// itself refuses, so the arguments are taken apart after parsing) is reported by name and
/// the three flags together, for each of the three left out.
#[test]
fn the_programs_without_a_root_need_all_three_flags() {
    let whole = parse(&["--tierstore", "t", "--fake-s3", "f", "--scratch", "s"]).unwrap();
    let mut no_tierstore = whole.clone();
    no_tierstore.tierstore = None;
    let mut no_fake = whole.clone();
    no_fake.fake_s3 = None;
    let mut no_scratch = whole;
    no_scratch.scratch = None;
    for args in [no_tierstore, no_fake, no_scratch] {
        let refused = args
            .programs(Err(std::io::Error::other("unused")))
            .unwrap_err();
        assert_eq!(
            refused,
            "--tierstore, --fake-s3 and --scratch are needed without a root"
        );
    }
}
