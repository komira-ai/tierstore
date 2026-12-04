//! What a case does before and after the update: the reset, the previous release installed, both
//! releases staged, the params file, the node file, the job booted in and waited for, a tree
//! placed, and the teardown.

use std::time::Duration;

use super::*;
use crate::mac::update::NODE_FILE;
use crate::mac::update::cases::Case;
use crate::mac::update::model::{
    CANDIDATE, CANDIDATE_PKG, Model, PREVIOUS, PREVIOUS_PKG, V0_3_203, V0_3_244, inputs,
};

const PREVIOUS_DIR: &str = "/var/lib/tierstore-mac-check/releases/0.3.100+000000000100";
const CANDIDATE_DIR: &str = "/var/lib/tierstore-mac-check/releases/0.3.101+000000000101";
const TREE_AT: &str = "/private/var/tierstore/fs/trees/js.tierstore-mac-check-1/0";

/// Runs `check` on a run of the case `switched` on `model`: what it answered.
fn with_run<T>(model: &mut Model, check: impl FnOnce(&mut Run<'_, Model, Vec<u8>>) -> T) -> T {
    let inputs = inputs(model);
    let mut out = Vec::new();
    let mut run = Run::new(Case::Switched, &inputs, model, &mut out);
    check(&mut run)
}

fn small() -> Arc<Tree> {
    Arc::new(Tree::new("setup", 4, 16).unwrap())
}

/// The setup of a node of `shape` with the job of the two-process layout `fs_job`, on `model`.
fn set_up(model: &mut Model, shape: Shape, fs_job: FsJob) -> Result<String, String> {
    with_run(model, |run| run.setup(shape, fs_job, small()))
}

/// Asserts that a release's version is read without its commit, and whole when it has none.
#[test]
fn a_release_names_its_version_without_the_commit() {
    let release = |version: &str| Release {
        dir: PathBuf::from("/d"),
        version: version.to_owned(),
    };
    assert_eq!(release("0.3.101+000000000101").core(), "0.3.101");
    assert_eq!(release("0.3.101").core(), "0.3.101");
}

/// Asserts the line of a setup of a node that serves a mount: both releases named, how long the
/// node took to answer and mount, and where the tree was placed; and what is on the Mac: the
/// previous release installed and serving, the job of the two-process layout disabled, the node
/// file and each key written for the node's group, the objects of the tree in the upstream.
#[test]
fn a_case_begins_with_the_previous_release_installed_and_serving() {
    let mut model = Model::fixed();
    let said = set_up(&mut model, Shape::WithFs, FsJob::Disabled).unwrap();
    assert_eq!(
        said,
        format!(
            "{PREVIOUS} installed and booted in, {CANDIDATE} staged to follow it; /readyz 200 with its mount listed after 3s; the tree placed and read at {TREE_AT}"
        )
    );
    assert_eq!(model.installed(), Some(PREVIOUS));
    assert_eq!(model.node_version(), Some(PREVIOUS));
    assert!(model.is_disabled("tierstore-fs"));
    assert!(model.files.contains_key(Path::new(FS_PLIST)));
    let node = &model.files[Path::new(NODE_FILE)];
    assert_eq!(node.1, 0o640);
    let text = String::from_utf8(node.0.clone()).unwrap();
    assert!(text.contains("http://127.0.0.1:9999"), "{text}");
    for (n, key) in [
        "/usr/local/tierstore/etc/access.key",
        "/usr/local/tierstore/etc/daemons.key",
        "/usr/local/tierstore/etc/upstream.key",
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            model.files[Path::new(key)],
            (
                format!("mac-check-{n}\nmac-check-secret-of-key-{n}\n").into_bytes(),
                0o640
            )
        );
        assert!(
            model
                .ran_of(CHOWN)
                .contains(&format!("{CHOWN} root:_tierstore {key}"))
        );
    }
    assert_eq!(model.puts.len(), 3);
    assert!(
        model.puts.iter().all(|put| put.starts_with("/build-cas/")),
        "{:?}",
        model.puts
    );
}

/// Asserts that a node that answers `/readyz` 200 before its mount is listed is waited for until the
/// mount is listed too, and that the time said is the time of the mount.
#[test]
fn a_node_is_waited_for_until_its_mount_is_listed() {
    let mut model = Model::fixed();
    model.mount_delay = Duration::from_secs(2);
    let said = set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap();
    assert_eq!(
        said,
        format!(
            "{PREVIOUS} installed and booted in, {CANDIDATE} staged to follow it; /readyz 200 with its mount listed after 5s; the tree placed and read at {TREE_AT}"
        )
    );

    let mut model = Model::fixed();
    model.mount_delay = Duration::from_secs(1000);
    assert_eq!(
        set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap_err(),
        "no /readyz 200 with its mount within 180s of the job's start: /readyz 200, nothing is mounted there"
    );
}

/// Asserts how each release is staged: its package expanded, its binary asked its version, the
/// payload copied below the release's directory, the directory made root's and not writable by
/// group or others, and the expanded copy removed.
#[test]
fn each_release_is_staged_from_its_package() {
    let mut model = Model::fixed();
    set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap();
    assert_eq!(
        model.ran_of(PKGUTIL),
        [
            format!(
                "{PKGUTIL} --expand-full {PREVIOUS_PKG} /var/lib/tierstore-mac-check/expanded-1"
            ),
            format!(
                "{PKGUTIL} --expand-full {CANDIDATE_PKG} /var/lib/tierstore-mac-check/expanded-2"
            ),
        ]
    );
    assert_eq!(
        model.ran_of(CP),
        [
            format!(
                "{CP} -Rp /var/lib/tierstore-mac-check/expanded-1/tierstore.pkg/Payload/. {PREVIOUS_DIR}/tree/"
            ),
            format!(
                "{CP} -Rp /var/lib/tierstore-mac-check/expanded-2/tierstore.pkg/Payload/. {CANDIDATE_DIR}/tree/"
            ),
        ]
    );
    assert_eq!(
        model.ran_of(CHMOD),
        [
            format!("{CHMOD} 755 {CHECK_STATE} {CHECK_STATE}/releases"),
            format!("{CHMOD} -R go-w {PREVIOUS_DIR}"),
            format!("{CHMOD} 755 {CHECK_STATE} {CHECK_STATE}/releases"),
            format!("{CHMOD} -R go-w {CANDIDATE_DIR}"),
        ]
    );
    assert_eq!(
        model.dirs,
        [
            PathBuf::from(CHECK_STATE),
            PathBuf::from(format!("{PREVIOUS_DIR}/tree")),
            PathBuf::from(format!("{CANDIDATE_DIR}/tree")),
        ]
    );
    let chown = model.ran_of(CHOWN);
    assert!(chown.contains(&format!("{CHOWN} -R root:wheel {PREVIOUS_DIR}")));
    assert!(chown.contains(&format!("{CHOWN} -R root:wheel {CANDIDATE_DIR}")));
    assert!(
        model
            .files
            .keys()
            .all(|file| !file.starts_with("/var/lib/tierstore-mac-check/expanded-1"))
    );
    assert_eq!(model.ran_of(INSTALLER).len(), 1);
}

/// Asserts the params file: the daemon's keys, with the staged release's directory and both
/// versions, then every param of the manifest verbatim, in mode 0600; and that the manifest of
/// 0.3.203 adds the job of the two-process layout.
#[test]
fn the_params_file_has_the_daemons_keys_and_the_manifests_params() {
    let mut model = Model::fixed();
    set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap();
    let params = &model.files[Path::new("/var/lib/tierstore-mac-check/params.toml")];
    assert_eq!(params.1, 0o600);
    let table: toml::Table = String::from_utf8(params.0.clone())
        .unwrap()
        .parse()
        .unwrap();
    let expected: toml::Table = format!(
        "\"updater.staged_release\" = \"{CANDIDATE_DIR}\"\n\"updater.target_version\" = \"{CANDIDATE}\"\n\"updater.previous_release\" = \"{PREVIOUS_DIR}\"\n\"updater.previous_version\" = \"{PREVIOUS}\"\n\"updater.promotion_ceiling_secs\" = 3600\nconfig_file = \"/usr/local/tierstore/etc/tierstore.toml\"\nservice_manager = \"launchd\"\nlaunchd_label = \"tierstore\"\n"
    )
    .parse()
    .unwrap();
    assert_eq!(table, expected);

    let mut model = Model::fixed();
    model.set_manifest(V0_3_203);
    set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap();
    let params = &model.files[Path::new("/var/lib/tierstore-mac-check/params.toml")];
    let table: toml::Table = String::from_utf8(params.0.clone())
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(table["fs_launchd_label"].as_str(), Some("tierstore-fs"));

    let mut model = Model::fixed();
    model.set_manifest(&V0_3_244.replace(
        "\"launchd_label\": {\n      \"text\": \"tierstore\"\n    }",
        "\"launchd_label\": {\"integer\": 7}, \"drained\": {\"flag\": true}",
    ));
    set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap();
    let params = &model.files[Path::new("/var/lib/tierstore-mac-check/params.toml")];
    let table: toml::Table = String::from_utf8(params.0.clone())
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(table["launchd_label"].as_integer(), Some(7));
    assert_eq!(table["drained"].as_bool(), Some(true));
}

/// Asserts that a node that serves no mount is waited for by its `/readyz` alone and has no tree
/// placed, that a node file with no `fs` interface is written for it, and that the job of the
/// two-process layout is left absent, present, or present and disabled, as the case says.
#[test]
fn a_node_of_the_two_process_layout_is_waited_for_by_its_readyz_alone() {
    let mut model = Model::fixed();
    let said = set_up(&mut model, Shape::TwoProcess, FsJob::Present).unwrap();
    assert_eq!(
        said,
        format!(
            "{PREVIOUS} installed and booted in, {CANDIDATE} staged to follow it; /readyz 200 after 3s"
        )
    );
    let node = String::from_utf8(model.files[Path::new(NODE_FILE)].0.clone()).unwrap();
    assert!(!node.contains("type = \"fs\""), "{node}");
    assert!(model.files.contains_key(Path::new(FS_PLIST)));
    assert!(!model.is_disabled("tierstore-fs"));
    // The reset looked at the mounts once, and the wait for the node did not.
    assert_eq!(model.ran_of(MOUNT_LISTING).len(), 1);
    // The node was started on the farm's file, with its `fs` interface, and serves its mount
    // though the file that is there now has none.
    let listing = model.run(MOUNT_LISTING, &[]).unwrap().stdout;
    assert!(listing.contains(MOUNT), "{listing}");

    let mut model = Model::fixed();
    set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap();
    assert!(!model.files.contains_key(Path::new(FS_PLIST)));
    assert!(!model.is_disabled("tierstore-fs"));
}

/// Asserts that a reset boots out both jobs and a job of a step that an earlier run left loaded
/// (and no other job), enables both jobs, takes a mount an earlier run left at the mount point
/// away, removes every file the check or the node writes, and leaves nothing loaded; that a clean
/// Mac has no mount to take away; and that a `launchctl` that cannot list the jobs, and a node that
/// stays loaded after its bootout, fail the reset.
#[test]
fn a_reset_leaves_a_clean_mac() {
    let mut model = Model::fixed();
    model.boot();
    for label in ["tierstore-fs", "tierstore"] {
        model
            .run(
                launchctl::LAUNCHCTL,
                &["disable", &format!("system/{label}")],
            )
            .unwrap();
    }
    model.leave_loaded("tierstore-mac-check.step.cutover.7");
    model.leave_loaded("com.example.other");
    model.stale_mount = true;
    for file in [
        "/var/lib/tierstore-hook/state",
        "/var/lib/tierstore-mac-check/params.toml",
        "/var/run/tierstore-mac-check/a/stdout",
        FS_PLIST,
        ERR_LOG,
        OUT_LOG,
        "/usr/local/tierstore/cache/build-cas/x",
    ] {
        model.write(Path::new(file), b"x", 0o600).unwrap();
    }
    with_run(&mut model, |run| run.reset()).unwrap();
    assert!(!model.loaded("tierstore"));
    assert!(!model.loaded("tierstore-mac-check.step.cutover.7"));
    assert!(model.loaded("com.example.other"));
    assert!(!model.is_disabled("tierstore-fs"));
    assert!(!model.is_disabled("tierstore"));
    assert_eq!(model.ran_of(UMOUNT), [format!("{UMOUNT} -f {MOUNT}")]);
    for file in [
        "/var/lib/tierstore-hook/state",
        "/var/lib/tierstore-mac-check/params.toml",
        "/var/run/tierstore-mac-check/a/stdout",
        FS_PLIST,
        ERR_LOG,
        OUT_LOG,
        "/usr/local/tierstore/cache/build-cas/x",
    ] {
        assert!(!model.files.contains_key(Path::new(file)), "{file}");
    }

    let mut model = Model::fixed();
    with_run(&mut model, |run| run.reset()).unwrap();
    assert!(model.ran_of(UMOUNT).is_empty());

    let mut model = Model::fixed();
    model.boot();
    model.fail("/bin/launchctl bootout system/tierstore", "denied\n");
    assert_eq!(
        with_run(&mut model, |run| run.reset()).unwrap_err(),
        "system/tierstore is still loaded after its bootout"
    );

    let mut model = Model::fixed();
    model.fail("/bin/launchctl list", "boom\n");
    assert_eq!(
        with_run(&mut model, |run| run.reset()).unwrap_err(),
        "/bin/launchctl list exited Some(1): boom"
    );
}

/// Asserts the files a node leaves, which a reset removes and a run is refused on: the hook's
/// state, the plist of the old layout's job, the node's file, the cache and the logs, and the three
/// keys.
#[test]
fn the_files_of_a_node_are_the_ones_the_reset_removes() {
    let paths: Vec<String> = node_paths("127.0.0.1:9")
        .unwrap()
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    assert_eq!(
        paths,
        [
            "/var/lib/tierstore-hook",
            "/Library/LaunchDaemons/tierstore-fs.plist",
            "/usr/local/tierstore/etc/tierstore.toml",
            "/usr/local/tierstore/cache/build-cas",
            "/usr/local/tierstore/log/tierstore.out.log",
            "/usr/local/tierstore/log/tierstore.err.log",
            "/usr/local/tierstore/etc/access.key",
            "/usr/local/tierstore/etc/daemons.key",
            "/usr/local/tierstore/etc/upstream.key",
        ]
    );
}

/// Asserts, each with its whole message, what ends a setup: an installer that fails or refuses
/// the package, a binary that does not say its version, a first read through the mount that
/// fails, a node that exits 2, a node that never answers, and a provider that is not ready for
/// the tree, refuses it, or answers a directory outside the mount point; and that a provider that
/// is not ready at first is asked again.
#[test]
fn what_fails_a_setup_is_named() {
    let installer = format!("{INSTALLER} -pkg {PREVIOUS_PKG} -target /");
    let mut model = Model::fixed();
    model.fail(&installer, "denied\n");
    assert_eq!(
        set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap_err(),
        format!("{installer} exited Some(1): denied")
    );

    let mut model = Model::fixed();
    model.pkgs.remove(PREVIOUS_PKG);
    assert_eq!(
        set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap_err(),
        format!("{installer} exited Some(1): installer: Package path does not exist")
    );

    let mut model = Model::fixed();
    model.pkgs.remove(CANDIDATE_PKG);
    assert_eq!(
        set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap_err(),
        format!(
            "{PKGUTIL} --expand-full {CANDIDATE_PKG} /var/lib/tierstore-mac-check/expanded-2 exited Some(1): pkgutil: no such package"
        )
    );

    let mut model = Model::fixed();
    model.version_says = Some("tierstore\n".to_owned());
    let binary =
        format!("/var/lib/tierstore-mac-check/expanded-1/tierstore.pkg/Payload/{PAYLOAD_BINARY}");
    assert_eq!(
        set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap_err(),
        format!("{binary} --version said \"tierstore\", not `tierstore <version>`")
    );

    let mut model = Model::fixed();
    model.read_fails_from = Some(0);
    assert_eq!(
        set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap_err(),
        format!(
            "a read of the tree at {TREE_AT} through the mount: {TREE_AT}/d0000/f0000000: Input/output error (os error 5)"
        )
    );

    let mut model = Model::fixed();
    model.refuses_from = 0;
    assert_eq!(
        set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap_err(),
        "a started job exits 2: system/tierstore has no process and its last exit code is 2 (/readyz GET http://127.0.0.1:9300/readyz: Connection refused)"
    );

    let mut model = Model::fixed();
    model.never_ready = true;
    assert_eq!(
        set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap_err(),
        "no /readyz 200 with its mount within 180s of the job's start: /readyz 503, nothing is mounted there"
    );

    let mut model = Model::fixed();
    model.again = 1000;
    assert_eq!(
        set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap_err(),
        "no tree for js.tierstore-mac-check-1 within 120s: Unavailable: too many placements"
    );

    let mut model = Model::fixed();
    model.refuses_provider = true;
    assert_eq!(
        set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap_err(),
        "the provider refused js.tierstore-mac-check-1: FailedPrecondition: no such tree"
    );

    let mut model = Model::fixed();
    model.outside = true;
    assert_eq!(
        set_up(&mut model, Shape::WithFs, FsJob::Absent).unwrap_err(),
        "the Mount answered /elsewhere/js.tierstore-mac-check-1/0, which is not below the mount point /private/var/tierstore/fs"
    );

    let mut model = Model::fixed();
    model.again = 2;
    assert!(set_up(&mut model, Shape::WithFs, FsJob::Absent).is_ok());
}

/// Asserts that a teardown lets a process the case stopped go on before the reset, and says what
/// the reset did; that one with nothing stopped sends no signal; and that a teardown whose reset
/// fails says why.
#[test]
fn a_teardown_continues_a_stopped_process_and_resets_the_mac() {
    let mut model = Model::fixed();
    let said = with_run(&mut model, |run| {
        run.setup(Shape::WithFs, FsJob::Absent, small()).unwrap();
        run.stop_node().unwrap();
        let said = run.teardown();
        (said, run.stopped)
    });
    assert_eq!(
        said.0.unwrap(),
        "the jobs booted out and enabled, the files of the node and of the check removed; the installed package stays"
    );
    assert_eq!(said.1, None);
    assert!(!model.loaded("tierstore"));
    let kills = model.ran_of(KILL);
    assert_eq!(kills.len(), 2);
    assert!(kills[0].starts_with("/bin/kill -STOP "), "{kills:?}");
    assert!(kills[1].starts_with("/bin/kill -CONT "), "{kills:?}");

    let mut model = Model::fixed();
    with_run(&mut model, |run| run.teardown()).unwrap();
    assert!(model.ran_of(KILL).is_empty());

    let mut model = Model::fixed();
    model.fail("/bin/launchctl enable", "denied\n");
    assert_eq!(
        with_run(&mut model, |run| run.teardown()).unwrap_err(),
        "/bin/launchctl enable system/tierstore exited Some(1): denied"
    );
}
