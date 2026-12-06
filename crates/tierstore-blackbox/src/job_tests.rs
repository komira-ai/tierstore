//! The stand-in job: its arguments, what it does in a tree and a put directory, and its report.

use std::os::unix::ffi::OsStringExt as _;
use std::os::unix::fs::PermissionsExt as _;

use tierstore_testkit::dir::TestDir;

use super::*;

fn job(dir: &Path) -> Job {
    Job {
        tree: dir.join("tree"),
        file: "d/f".to_owned(),
        sha256: TreeDigest::of(b"tree bytes"),
        put: dir.join("put"),
        name: "out".to_owned(),
    }
}

fn ids() -> (u32, u32) {
    (
        rustix::process::getuid().as_raw(),
        rustix::process::getgid().as_raw(),
    )
}

/// Asserts that a job's arguments are read back as the job, and that arguments of another count,
/// a digest that is not one, and an argument that is not text are refused naming what is wrong.
#[test]
fn a_job_is_its_arguments() {
    let given = job(Path::new("/j"));
    let args = given.args();
    assert_eq!(args[0], FLAG);
    assert_eq!(Job::of(&args[1..]), Ok(given));
    assert_eq!(
        Job::of(&args[2..]),
        Err(format!(
            "{FLAG} takes a tree, a file, its sha256, a put directory and a name; got 4 arguments"
        ))
    );
    let mut bad = args[1..].to_vec();
    bad[2] = "abc".into();
    assert_eq!(Job::of(&bad), Err("\"abc\" is not a sha256".to_owned()));
    bad[2] = OsString::from_vec(vec![0xff]);
    assert_eq!(Job::of(&bad), Err("\"\\xFF\" is not text".to_owned()));
}

/// Asserts what a job sees in a tree and a put directory that are as a farm job's are: its own
/// ids, the tree's directory and the put directory as they are, the file's bytes as the tree's,
/// and its file committed, the `.part` renamed to its name with the bytes it wrote.
#[test]
fn a_job_reads_its_tree_and_commits_to_its_put_directory() {
    let scratch = TestDir::under(std::env::temp_dir(), "blackbox-job");
    let dir = scratch.path();
    std::fs::create_dir_all(dir.join("tree/d")).unwrap();
    std::fs::write(dir.join("tree/d/f"), b"tree bytes").unwrap();
    std::fs::create_dir(dir.join("put")).unwrap();
    std::fs::set_permissions(dir.join("put"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let tree_mode = std::fs::metadata(dir.join("tree"))
        .unwrap()
        .permissions()
        .mode()
        & 0o7777;
    let seen = job(dir).run();
    let (uid, gid) = ids();
    assert_eq!(
        seen,
        Seen {
            ids: (uid, gid),
            tree: Ok(Stat {
                uid,
                gid,
                mode: tree_mode,
                dir: true
            }),
            read: Ok(()),
            put: Ok(Stat {
                uid,
                gid,
                mode: 0o700,
                dir: true
            }),
            commit: Ok(()),
        }
    );
    assert_eq!(std::fs::read(dir.join("put/out")).unwrap(), COMMITTED);
    assert!(!dir.join("put/out.part").exists());
}

/// Asserts that each step that fails says so: a file whose bytes are not the tree's, a put
/// directory that is not there (its look and its commit), and a tree that is not there.
#[test]
fn a_job_says_each_step_that_failed() {
    let scratch = TestDir::under(std::env::temp_dir(), "blackbox-job-fails");
    let dir = scratch.path();
    std::fs::create_dir_all(dir.join("tree/d")).unwrap();
    std::fs::write(dir.join("tree/d/f"), b"other bytes").unwrap();
    let seen = job(dir).run();
    let tree = dir.join("tree");
    let put = dir.join("put");
    assert_eq!(
        seen.read,
        Err(format!(
            "{}: 11 bytes that are not the tree's",
            tree.join("d/f").display()
        ))
    );
    assert!(seen.tree.is_ok());
    assert_eq!(
        seen.put,
        Err(format!(
            "{}: No such file or directory (os error 2)",
            put.display()
        ))
    );
    assert_eq!(
        seen.commit,
        Err(format!(
            "{}: No such file or directory (os error 2)",
            put.join("out.part").display()
        ))
    );
    std::fs::remove_dir_all(&tree).unwrap();
    let seen = job(dir).run();
    assert!(
        seen.tree
            .unwrap_err()
            .ends_with("No such file or directory (os error 2)")
    );
    assert!(seen.read.is_err());
}

/// Asserts that a rename that fails is said as the rename's error.
#[test]
fn a_commit_whose_rename_fails_says_so() {
    let scratch = TestDir::under(std::env::temp_dir(), "blackbox-job-rename");
    let dir = scratch.path();
    std::fs::create_dir_all(dir.join("put/out/full")).unwrap();
    let said = job(dir).commit().unwrap_err();
    assert!(
        said.starts_with(&format!(
            "the rename to {}: ",
            dir.join("put/out").display()
        )),
        "{said}"
    );
}

/// Asserts that what a job saw, as it prints it, is read back as itself, a failed step and a file
/// that is not a directory included, with the stat line as the report says it.
#[test]
fn what_a_job_saw_is_read_back_from_its_lines() {
    let stat = Stat {
        uid: 1000,
        gid: 1000,
        mode: 0o700,
        dir: true,
    };
    let all = Seen {
        ids: (1000, 1000),
        tree: Ok(Stat {
            mode: 0o755,
            ..stat.clone()
        }),
        read: Ok(()),
        put: Ok(stat.clone()),
        commit: Ok(()),
    };
    assert_eq!(
        all.text(),
        "ids 1000 1000\ntree ok 1000 1000 755 dir\nread ok\nput ok 1000 1000 700 dir\ncommit ok\n"
    );
    assert_eq!(Seen::parse(&all.text()), Ok(all));
    let failed = Seen {
        ids: (0, 7),
        tree: Ok(Stat {
            dir: false,
            ..stat.clone()
        }),
        read: Err("a\nb".to_owned()),
        put: Err("gone".to_owned()),
        commit: Err("EBUSY".to_owned()),
    };
    let back = Seen::parse(&failed.text()).unwrap();
    assert_eq!(back.read, Err("a b".to_owned()));
    assert_eq!(back.put, failed.put);
    assert_eq!(back.tree, failed.tree);
    assert_eq!(stat.to_string(), "a directory of 1000:1000 mode 0700");
    assert_eq!(
        Stat { dir: false, ..stat }.to_string(),
        "not a directory of 1000:1000 mode 0700"
    );
}

/// Asserts that lines that are not a job's report are refused, quoting them.
#[test]
fn lines_that_are_no_report_are_refused() {
    let good = "ids 1 2\ntree ok 1 2 755 dir\nread ok\nput ok 1 2 700 dir\ncommit ok\n";
    assert!(Seen::parse(good).is_ok());
    for bad in [
        "",
        "ids 1\n",
        "ids 1 x\n",
        "ids 1 2\n",
        "ids 1 2\ntree maybe\n",
        "ids 1 2\nread ok\n",
        "ids 1 2\ntree ok 1 2 755 file\nread ok\nput ok 1 2 700 dir\ncommit ok\n",
        "ids 1 2\ntree ok 1 2 755 dir extra\nread ok\nput ok 1 2 700 dir\ncommit ok\n",
        "ids 1 2\ntree ok 1 2 9 dir\nread ok\nput ok 1 2 700 dir\ncommit ok\n",
        "ids 1 2\ntree ok 1 2\nread ok\nput ok 1 2 700 dir\ncommit ok\n",
        &format!("{good}more\n"),
    ] {
        assert_eq!(
            Seen::parse(bad),
            Err(format!("the stand-in job printed {bad:?}")),
            "{bad:?}"
        );
    }
    let tree_failed = "ids 1 2\ntree error gone\nread ok\nput ok 1 2 700 dir\ncommit ok\n";
    assert_eq!(
        Seen::parse(tree_failed).unwrap().tree,
        Err("gone".to_owned())
    );
}

/// Asserts the driver as the job: what it saw on its output and 0, or 2 and the reason on its
/// error output for arguments it refuses.
#[test]
fn the_driver_as_the_job_prints_what_it_saw() {
    let scratch = TestDir::under(std::env::temp_dir(), "blackbox-job-main");
    let given = job(scratch.path());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(
        main(&given.args()[1..], &mut out, &mut err),
        ExitCode::SUCCESS
    );
    let seen = Seen::parse(&String::from_utf8(out).unwrap()).unwrap();
    assert_eq!(seen.ids, ids());
    assert!(err.is_empty());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(main(&[], &mut out, &mut err), ExitCode::from(2));
    assert!(out.is_empty());
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!(
            "tierstore-blackbox: {FLAG} takes a tree, a file, its sha256, a put directory and a name; got 0 arguments\n"
        )
    );
}
