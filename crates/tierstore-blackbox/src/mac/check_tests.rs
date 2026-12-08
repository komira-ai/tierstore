//! The check against the model of a Mac and its node (`model.rs`): a release that keeps its mount
//! passes every step; a release whose Mac binary cannot mount fails at its start; 0.3.215, which
//! lost its mount after a config update and went on answering `/readyz` 200, fails; and each
//! other thing a release or the machine can get wrong fails the step it belongs to, with a line
//! that says what, followed by the node's last lines of standard error, and the node is stopped.
//! The steps of the mount's life (`lifecycle.rs`) have tests of their own, `lifecycle_tests.rs`.

use std::path::{Path, PathBuf};

use super::*;
use crate::mac::model::{
    CONFIG, FRONT, IDS, MOUNTED_FROM, Model, PID, POINT, ROOT, START_LINE, UPSTREAM,
};
use crate::mac::{FARM, Reads};

/// The check on `mac`: whether it passed, and its lines.
pub(super) fn checked(mac: &mut Model) -> (bool, Vec<String>) {
    checked_with(mac, FARM)
}

/// The check on `mac` with the farm's file `farm`: whether it passed, and its lines.
fn checked_with(mac: &mut Model, farm: &str) -> (bool, Vec<String>) {
    let mut out = Vec::new();
    let passed = check(Path::new(ROOT), farm, mac, &mut out).is_ok();
    let text = String::from_utf8(out).unwrap();
    (passed, text.lines().map(str::to_owned).collect())
}

/// The step names of `lines`, with PASS or FAIL.
pub(super) fn steps(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| line.split(':').next().unwrap().to_owned())
        .collect()
}

/// The FAIL line of a run that failed: the last line that is not the node's log.
pub(super) fn failed(mac: &mut Model) -> String {
    let (passed, lines) = checked(mac);
    assert!(!passed, "{lines:#?}");
    lines
        .iter()
        .rev()
        .find(|line| !line.starts_with("LOG "))
        .unwrap()
        .clone()
}

pub(in crate::mac) const ALL: &[&str] = &[
    "PASS upstream",
    "PASS start",
    "PASS serves after the start",
    "PASS config update",
    "PASS serves after the config update",
    "PASS config update under load",
    "PASS serves after the config update under load",
    "PASS mount taken away",
    "PASS serves after the mount came back",
    "PASS another file system at the mount point",
    "PASS serves after the other file system left",
    "PASS mount taken away while the node holds more than 10240 descriptors",
    "PASS stop",
    "PASS a start whose mount cannot be made",
];

/// The digest of the node file the check writes with the budget `budget`.
pub(super) fn digest(budget: &str) -> String {
    let dir = Path::new(ROOT).join("n");
    let (text, _) = node::derive(
        FARM,
        &node::Place {
            dir: &dir,
            upstream: UPSTREAM,
            ids: IDS,
        },
        budget,
    )
    .unwrap();
    tierstore::TreeDigest::of(text.as_bytes()).to_string()
}

/// The command line of the check's mount of its other file system, the node's NFS server on the
/// model's port 49153.
fn cover_command() -> String {
    format!(
        "/sbin/mount_nfs -o vers=3,tcp,ro,soft,intr,locallocks,port=49153,mountport=49153 127.0.0.1:/trees {POINT}"
    )
}

/// Asserts that a release that keeps its mount passes every step, in order, each with its exact
/// line: the start names the node's start line, the config update the digest of the new file, the
/// config update under load the trees, readers and passes, a mount taken away and held is said
/// to be gone and comes back once its mount point is free, another file system is noticed and the
/// mount comes back once it left, the stop leaves nothing mounted, and the start whose mount
/// cannot be made serves not ready, saying why, for every look; that the trees were put into
/// the upstream; that the node was started from the root with its file, sent `SIGUSR2` twice and
/// `SIGTERM` once, and the second node `SIGTERM`; and what the steps of the mount ran.
#[test]
fn a_release_that_keeps_its_mount_passes_every_step() {
    let mut mac = Model::healthy();
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert_eq!(steps(&lines), ALL);
    let tree = Tree::new("mac-check", TREE_FILES, TREE_FILE_BYTES).unwrap();
    let read = |n: u32| {
        format!(
            "{POINT} mounted, /readyz 200, the tree read at {POINT}/trees/js.tierstore-mac-check-{n}/0"
        )
    };
    let empty = "/private/var/empty";
    assert_eq!(
        lines,
        [
            format!("PASS upstream: {UPSTREAM}, the tree {}", tree.key()),
            format!("PASS start: {START_LINE}; {POINT} mounted and /readyz 200 after 0s"),
            format!("PASS serves after the start: {}", read(1)),
            format!(
                "PASS config update: SIGUSR2; /metricz names the file {} after 0s",
                digest(node::UPDATED_BUDGET)
            ),
            format!("PASS serves after the config update: {}", read(2)),
            format!(
                "PASS config update under load: 20 trees of 32 files read by 8 readers, the upstream holding each answer 250ms; SIGUSR2; /metricz names the file {} after 0s; every reader read every tree again, 16 passes, none failed, tierstore's mount at every look",
                digest(node::LOADED_BUDGET)
            ),
            format!(
                "PASS serves after the config update under load: {}",
                read(23)
            ),
            format!(
                "PASS mount taken away: umount -f with 2 readers reading, the mount point held; /readyz 503 {} after 3s, not 200 at 12 looks more; then {POINT} mounted and /readyz 200 after 3s; the readers read the tree whole again (36 passes failed while it was gone)",
                Model::held_reason()
            ),
            format!("PASS serves after the mount came back: {}", read(25)),
            format!(
                "PASS another file system at the mount point: /readyz 503 not tierstore's mount: {POINT} has {}; then {POINT} mounted and /readyz 200 after 5s",
                Model::cover_line()
            ),
            format!("PASS serves after the other file system left: {}", read(26)),
            format!(
                "PASS mount taken away while the node holds more than 10240 descriptors: 10400 connections held to the S3 front, process_open_fds 12500; umount -f; then {POINT} mounted and /readyz 200 after 5s; the tree read at {POINT}/trees/js.tierstore-mac-check-27/0"
            ),
            format!("PASS stop: the node exited 0 after 0s; nothing is mounted at {POINT}"),
            format!(
                "PASS a start whose mount cannot be made: {START_LINE}; pid {PID} ran through 180 looks, at each /readyz 503 {}, or without the why while a look of the watch tried the mount; the node exited 0 after 0s; nothing is mounted at {empty}",
                Model::unmountable_reason()
            ),
        ]
    );
    let mut objects: Vec<String> = tree
        .objects()
        .iter()
        .map(|(key, _)| format!("/build-cas/{key}"))
        .collect();
    for n in 0..20 {
        let load = lifecycle::load_tree(n).unwrap();
        objects.extend(
            load.objects()
                .iter()
                .map(|(key, _)| format!("/build-cas/{key}")),
        );
    }
    assert_eq!(mac.puts, objects);
    assert_eq!(
        mac.upstream_delays,
        [Duration::from_millis(250), Duration::ZERO]
    );
    assert_eq!(mac.readers_started, [(20, 8), (1, 2)]);
    assert_eq!(
        mac.started(),
        Some(&(
            PathBuf::from(format!("{ROOT}/tierstore")),
            vec![
                "--config".to_owned(),
                format!("{ROOT}/u/etc/tierstore.toml")
            ]
        ))
    );
    assert_eq!(
        mac.signals,
        [Signal::Usr2, Signal::Usr2, Signal::Term, Signal::Term]
    );
    // The mount taken away, tierstore's mount and then the other file system at the other file
    // system's step, and the mount taken away with the descriptors held.
    assert_eq!(
        mac.ran_of("/sbin/umount"),
        vec![format!("/sbin/umount -f {POINT}"); 4]
    );
    let away = format!("{POINT}.away");
    assert_eq!(
        mac.ran_of("/bin/mv"),
        [
            format!("/bin/mv {POINT} {away}"),
            format!("/bin/mv {away} {POINT}")
        ]
    );
    assert_eq!(mac.ran_of("/bin/rm"), [format!("/bin/rm {POINT}")]);
    assert!(!mac.files.contains_key(Path::new(POINT)));
    // The other file system is the node's own export of `trees`, on the port the node recorded:
    // no disk image, which a farm Mac job may not make.
    assert_eq!(mac.ran_of("/bin/cat"), [format!("/bin/cat {MOUNTED_FROM}")]);
    assert_eq!(mac.ran_of("/sbin/mount_nfs"), [cover_command()]);
    assert_eq!(mac.ran_of("/usr/bin/hdiutil"), Vec::<String>::new());
}

/// Asserts that the check writes the farm's file moved below the root, as `node::derive` makes
/// it, mode 0600, at the node's `--config`, and its file of the config update in its place; that
/// each key file the file names is written once, the account's alone (0600), with a key of its
/// own; and that the mount point, the runtime directory and the cache's and put ingest's
/// directories are made before the node starts.
#[test]
fn the_node_starts_with_the_farms_file_below_the_root() {
    let mut mac = Model::healthy();
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    let (bytes, mode) = &mac.files[Path::new(CONFIG)];
    assert_eq!(*mode, 0o600);
    assert_eq!(
        tierstore::TreeDigest::of(bytes).to_string(),
        digest(node::LOADED_BUDGET)
    );
    let keys: Vec<(PathBuf, String, u32)> = mac
        .files
        .iter()
        .filter(|(path, _)| path.extension().is_some_and(|end| end == "key"))
        .map(|(path, (bytes, mode))| {
            (
                path.clone(),
                String::from_utf8(bytes.clone()).unwrap(),
                *mode,
            )
        })
        .collect();
    let key = |node: &str, name: &str, n: u32| {
        (
            PathBuf::from(format!("{ROOT}/{node}/etc/{name}")),
            format!("mac-check-{n}\nmac-check-secret-of-key-{n}\n"),
            0o600,
        )
    };
    assert_eq!(
        keys,
        [
            key("n", "access.key", 0),
            key("n", "daemons.key", 1),
            key("n", "upstream.key", 2),
            key("u", "access.key", 0),
            key("u", "daemons.key", 1),
            key("u", "upstream.key", 2),
        ]
    );
    // The second node's mount point is root's directory, which the check does not make.
    assert_eq!(
        mac.dirs,
        [
            PathBuf::from(POINT),
            PathBuf::from(format!("{ROOT}/n/f")),
            PathBuf::from(format!("{ROOT}/n/cache/build-cas")),
            PathBuf::from(format!("{ROOT}/n/put")),
            PathBuf::from(format!("{ROOT}/u/f")),
            PathBuf::from(format!("{ROOT}/u/cache/build-cas")),
            PathBuf::from(format!("{ROOT}/u/put")),
        ]
    );
}

/// Asserts that a release whose Mac binary cannot mount (its `mount_nfs` fails at its start and at
/// every look of its watch) fails the start, naming the empty mount point and `/readyz`'s 503,
/// then prints the node's standard error, and that the node is then stopped.
#[test]
fn a_release_whose_mac_binary_cannot_mount_fails_at_its_start() {
    let mut mac = Model::cannot_mount();
    let (passed, lines) = checked(&mut mac);
    assert!(!passed);
    let tree = Tree::new("mac-check", TREE_FILES, TREE_FILE_BYTES).unwrap();
    assert_eq!(
        lines,
        [
            format!("PASS upstream: {UPSTREAM}, the tree {}", tree.key()),
            format!(
                "FAIL start: tierstore's mount was not at {POINT} with /readyz 200 within 180s: nothing is mounted there, /readyz 503 not mounted: {POINT}"
            ),
            format!(
                "LOG tierstore: mount_nfs of 127.0.0.1:/ at {POINT} failed: Operation not permitted"
            ),
        ]
    );
    assert_eq!(mac.signals, [Signal::Term]);
}

/// Asserts that 0.3.215's behaviour (no watch of its mount) passes every step up to the mount
/// taken away, which fails naming the 200 `/readyz` gave for the whole bound while nothing was
/// mounted; and that after its log the readers are stopped, the mount point's directory put back,
/// and the node stopped.
#[test]
fn release_0_3_215_fails_when_its_mount_is_taken_away() {
    let mut mac = Model::release_0_3_215();
    let (passed, lines) = checked(&mut mac);
    assert!(!passed);
    assert_eq!(
        steps(&lines),
        [
            "PASS upstream",
            "PASS start",
            "PASS serves after the start",
            "PASS config update",
            "PASS serves after the config update",
            "PASS config update under load",
            "PASS serves after the config update under load",
            "FAIL mount taken away",
            "LOG tierstore",
        ]
    );
    assert_eq!(
        lines[7],
        format!(
            "FAIL mount taken away: /readyz answered 200 ready read-only for 60s while nothing was mounted at {POINT}"
        )
    );
    assert_eq!(mac.signals, [Signal::Usr2, Signal::Usr2, Signal::Term]);
    assert_eq!(mac.reads(), Reads::default());
    assert_eq!(
        mac.ran_of("/bin/mv").last(),
        Some(&format!("/bin/mv {POINT}.away {POINT}"))
    );
    assert!(!mac.files.contains_key(Path::new(POINT)));
}

/// Asserts that a release that answers `/readyz` 200 with another file system at its mount point
/// fails, naming it, and that the other file system is unmounted and the node stopped.
#[test]
fn a_release_that_answers_200_over_another_file_system_fails() {
    let mut mac = Model::healthy();
    mac.notices_other = false;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL another file system at the mount point: /readyz answered 200 ready read-only for 60s while {POINT} held another file system ({})",
            Model::cover_line()
        )
    );
    // Step 6's, tierstore's mount at step 7, and the other file system after the failure.
    assert_eq!(
        mac.ran_of("/sbin/umount"),
        vec![format!("/sbin/umount -f {POINT}"); 3]
    );
    assert!(!mac.covered());
    assert_eq!(mac.signals, [Signal::Usr2, Signal::Usr2, Signal::Term]);
}

/// Asserts that when tierstore's watch mounts again before the other file system is mounted, the
/// other is unmounted and mounted again; that after three tries the check gives up naming both
/// file systems, the other unmounted; and that a try that finds nothing mounted mounts the other
/// without an unmount of tierstore's.
#[test]
fn another_file_system_over_tierstores_mount_is_tried_again() {
    let mut mac = Model::healthy();
    // The umount of the mount taken away is a plain one; the first try's is followed by a mount
    // again.
    mac.plain_umounts = 1;
    mac.eager_remounts = 1;
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert_eq!(mac.ran_of("/sbin/mount_nfs"), vec![cover_command(); 2]);
    // Step 6's; at each of the two tries tierstore's mount, then the other file system; step 8's.
    assert_eq!(mac.ran_of("/sbin/umount").len(), 6);

    let mut mac = Model::healthy();
    mac.plain_umounts = 1;
    mac.eager_remounts = 10;
    let nfs =
        format!("127.0.0.1:/ on {POINT} (nfs, nodev, nosuid, read-only, mounted by mac-check)");
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL another file system at the mount point: 127.0.0.1:/trees never covered {POINT} alone in 3 tries: 2 file systems: {nfs}; {}",
            Model::cover_line()
        )
    );
    assert_eq!(mac.ran_of("/sbin/mount_nfs").len(), 3);
    // Step 6's; tierstore's mount at each of the three tries and the other file system after
    // each, the third's after the failure.
    assert_eq!(mac.ran_of("/sbin/umount").len(), 7);
    assert!(!mac.covered());

    let mut mac = Model::healthy();
    mac.plain_umounts = 1;
    mac.eager_remounts = 1;
    mac.uncover_takes_all = true;
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert_eq!(mac.ran_of("/sbin/mount_nfs").len(), 2);
    // Step 6's; the first try's of tierstore's mount (the second try found nothing); the other
    // file system after each try; step 8's.
    assert_eq!(mac.ran_of("/sbin/umount").len(), 5);
}

/// Asserts that the port of the node's NFS server is read from the file the node records it in,
/// and that a file that cannot be read, or that holds no port of the loopback address, fails the
/// step naming the file and what it holds, before anything is mounted.
#[test]
fn the_port_of_the_nfs_server_comes_from_the_nodes_record() {
    let mut mac = Model::healthy();
    mac.mounted_from = None;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL another file system at the mount point: /bin/cat {MOUNTED_FROM} exited Some(1): cat: {MOUNTED_FROM}: No such file or directory"
        )
    );
    assert_eq!(mac.ran_of("/sbin/mount_nfs"), Vec::<String>::new());
    for (held, said) in [
        ("", "\"\""),
        ("127.0.0.1", "\"127.0.0.1\""),
        ("127.0.0.1:", "\"127.0.0.1:\""),
        ("127.0.0.1:nfs", "\"127.0.0.1:nfs\""),
        ("127.0.0.1:65536", "\"127.0.0.1:65536\""),
        ("192.0.2.7:2049", "\"192.0.2.7:2049\""),
        ("127.0.0.10:2049", "\"127.0.0.10:2049\""),
    ] {
        let mut mac = Model::healthy();
        mac.mounted_from = Some(format!("{held}\n"));
        assert_eq!(
            failed(&mut mac),
            format!(
                "FAIL another file system at the mount point: {MOUNTED_FROM} holds {said}, not 127.0.0.1:<port> of the node's NFS server"
            )
        );
        assert_eq!(mac.ran_of("/sbin/mount_nfs"), Vec::<String>::new());
    }
    let mut mac = Model::healthy();
    mac.mounted_from = Some("127.0.0.1:2049\n".to_owned());
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert_eq!(
        mac.ran_of("/sbin/mount_nfs"),
        [format!(
            "/sbin/mount_nfs -o vers=3,tcp,ro,soft,intr,locallocks,port=2049,mountport=2049 127.0.0.1:/trees {POINT}"
        )]
    );
}

/// Asserts that a mount that is back at the first look is taken at once: the wait ends with no
/// pause, so it is a bound and not a sleep (the start's own wait, which finds the mount made).
#[test]
fn a_mount_that_is_back_at_the_first_look_is_taken_at_once() {
    let mut mac = Model::healthy();
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert_eq!(
        lines[1],
        format!("PASS start: {START_LINE}; {POINT} mounted and /readyz 200 after 0s")
    );
}

/// Asserts that a hand-over of a config update that drops the mount fails where the node serves
/// next, naming the empty mount point.
#[test]
fn a_config_update_that_loses_the_mount_fails_where_it_serves() {
    let mut mac = Model::healthy();
    mac.handover_drops_mount = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL serves after the config update: {POINT} is not tierstore's mount: nothing is mounted there"
        )
    );
}

/// Asserts that a config update the node does not take fails, each with its exact line: a node
/// that ignores `SIGUSR2`, one that ends on it (and is then sent nothing more), one whose front
/// answers nothing after it, a `/metricz` that answers 503, and a signal that cannot be sent.
#[test]
fn a_config_update_the_node_does_not_take_fails_naming_what() {
    let named = format!(
        "tierstore_config_info{{sha256=\"{}\"}} 1",
        digest(node::UPDATED_BUDGET)
    );
    let mut mac = Model::healthy();
    mac.ignores_usr2 = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL config update: no line {named} within 180s of SIGUSR2: /metricz answered 200 without it"
        )
    );
    let mut mac = Model::healthy();
    mac.handover_ends = Some(Exit::Code(1));
    assert_eq!(
        failed(&mut mac),
        "FAIL config update: the node exited 1 after SIGUSR2, the hand-over to the new file"
    );
    assert_eq!(mac.signals, [Signal::Usr2]);
    let mut mac = Model::healthy();
    mac.handover_front_gone = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL config update: no line {named} within 180s of SIGUSR2: GET http://{FRONT}/metricz: Connection refused"
        )
    );
    let mut mac = Model::healthy();
    mac.metricz_down = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL config update: no line {named} within 180s of SIGUSR2: /metricz answered 503 without it"
        )
    );
    let mut mac = Model::healthy();
    mac.digest_shown = false;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL config update: no line {named} within 180s of SIGUSR2: /metricz answered 200 without it"
        )
    );
    let mut mac = Model::healthy();
    mac.signal_fails = true;
    assert_eq!(
        failed(&mut mac),
        "FAIL config update: Usr2 to the node: No such process"
    );
}

/// Asserts that a node that does not serve fails the step, each with its exact line: `/readyz`
/// not 200 at its start, the S3 front answering nothing, `trees` not a directory, `/readyz` not
/// 200 once it served, a refusal of the provider, and a Mount answered outside the mount point.
#[test]
fn a_node_that_does_not_serve_fails_naming_what() {
    let mut mac = Model::healthy();
    mac.readyz = Some((503, "draining\n".to_owned()));
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL start: tierstore's mount was not at {POINT} with /readyz 200 within 180s: tierstore's mount, /readyz 503 draining"
        )
    );
    let mut mac = Model::healthy();
    mac.front_down = true;
    assert_eq!(
        failed(&mut mac),
        format!("FAIL start: GET http://{FRONT}/readyz: Connection refused")
    );
    let mut mac = Model::healthy();
    mac.trees_dir = false;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL serves after the start: {POINT}/trees is not a directory: the mount does not answer as tierstore's"
        )
    );
    let mut mac = Model::healthy();
    mac.readyz = Some((503, "draining\n".to_owned()));
    mac.readyz_good = 1;
    assert_eq!(
        failed(&mut mac),
        "FAIL serves after the start: /readyz answered 503 draining with the mount in place"
    );
    let mut mac = Model::healthy();
    mac.refuses = true;
    assert_eq!(
        failed(&mut mac),
        "FAIL serves after the start: the provider refused js.tierstore-mac-check-1: FailedPrecondition: no such tree"
    );
    let mut mac = Model::healthy();
    mac.outside = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL serves after the start: the Mount answered /elsewhere/js.tierstore-mac-check-1/0, which is not below the mount point {POINT}"
        )
    );
}

/// Asserts that a read error through the mount, or a Release with no answer, fails the step.
#[test]
fn a_tree_that_cannot_be_read_or_released_fails() {
    let mut mac = Model::healthy();
    mac.read_fails = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL serves after the start: the tree at {POINT}/trees/js.tierstore-mac-check-1/0: d0000/f0000000: Operation not permitted"
        )
    );
    let mut mac = Model::healthy();
    mac.release_fails = true;
    assert_eq!(
        failed(&mut mac),
        "FAIL serves after the start: the Release of js.tierstore-mac-check-1: not now (no answer within 5s)"
    );
}

/// Asserts that a provider that answers "not now" is asked again a second later, and that the
/// check gives up after the agent's 120 s, naming the last answer.
#[test]
fn a_provider_that_answers_not_now_is_asked_again_within_the_bound() {
    let mut mac = Model::healthy();
    mac.again = 3;
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    let mut mac = Model::healthy();
    mac.again = u32::MAX;
    assert_eq!(
        failed(&mut mac),
        "FAIL serves after the start: no tree for js.tierstore-mac-check-1 within 120s: Unavailable: too many placements"
    );
}

/// Asserts that a Release answered "not now" is asked again a second later, and that one never
/// answered fails the step only once the agent's 120 s are spent, naming the last answer.
#[test]
fn a_release_answered_not_now_is_asked_again_within_the_bound() {
    let mut mac = Model::healthy();
    mac.release_fails = true;
    assert_eq!(
        failed(&mut mac),
        "FAIL serves after the start: the Release of js.tierstore-mac-check-1: not now (no answer within 5s)"
    );
    assert!(mac.now() >= TREE_WITHIN, "{:?}", mac.now());
}

/// Asserts that a start that cannot be done fails it, naming what, each with its exact line: a
/// farm file that cannot be used (and then nothing is started and no log printed), the upstream
/// refusing the tree, a directory or a file that cannot be made, and a node that ends before its
/// start line (its log printed, no signal sent).
#[test]
fn a_start_that_cannot_be_done_fails_naming_what() {
    let mut mac = Model::healthy();
    let (passed, lines) = checked_with(&mut mac, "[[x");
    assert!(!passed);
    assert_eq!(
        lines[1],
        "FAIL start: the farm's node file is not TOML: unclosed array table, expected `]]`"
    );
    assert_eq!(lines.len(), 2, "{lines:#?}");
    assert_eq!(mac.started(), None);

    let mut mac = Model::healthy();
    mac.put_fails = true;
    let first = Tree::new("mac-check", TREE_FILES, TREE_FILE_BYTES).unwrap();
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL start: PUT /build-cas/{} to the upstream answered 500",
            first.objects()[0].0
        )
    );
    let mut mac = Model::healthy();
    mac.unmakeable = Some(PathBuf::from(POINT));
    assert_eq!(
        failed(&mut mac),
        format!("FAIL start: {POINT}: Operation not permitted")
    );
    let key = format!("{ROOT}/n/etc/daemons.key");
    let mut mac = Model::healthy();
    mac.unwritable = Some(PathBuf::from(&key));
    assert_eq!(
        failed(&mut mac),
        format!("FAIL start: {key}: Permission denied")
    );
    let mut mac = Model::healthy();
    mac.unwritable = Some(PathBuf::from(CONFIG));
    assert_eq!(
        failed(&mut mac),
        format!("FAIL start: {CONFIG}: Permission denied")
    );

    let mut mac = Model::healthy();
    let ended = format!(
        "{ROOT}/tierstore exited 2 before its start line: tierstore: the file {CONFIG}: unknown key"
    );
    mac.start_fails = Some(ended.clone());
    mac.log = vec!["tierstore: the file: unknown key".to_owned()];
    let (passed, lines) = checked(&mut mac);
    assert!(!passed);
    assert_eq!(
        lines[1..],
        [
            format!("FAIL start: {ended}"),
            "LOG tierstore: the file: unknown key".to_owned(),
        ]
    );
    assert_eq!(mac.signals, []);
}

/// Asserts that a node that ends by itself fails the step it ends in, naming how it ended, and is
/// sent no signal after; and that a node whose standard error is empty says so.
#[test]
fn a_node_that_ends_fails_the_step_it_ends_in() {
    let mut mac = Model::healthy();
    mac.dies = Some(Exit::Signal(6));
    mac.log.clear();
    let (passed, lines) = checked(&mut mac);
    assert!(!passed);
    assert_eq!(
        lines[1..],
        [
            "FAIL start: the node ended by signal 6".to_owned(),
            format!("LOG {ROOT}/n/log/tierstore.err: nothing"),
        ]
    );
    assert_eq!(mac.signals, []);
}

/// Asserts that the stop fails, each with its exact line, when the node does not end within the
/// launchd job's 210 s of `SIGTERM` (it is then sent `SIGKILL`), ends with another status, leaves
/// its mount behind, or had ended before it was asked to stop.
#[test]
fn the_stop_fails_when_the_node_does_not_end_as_asked() {
    let mut mac = Model::healthy();
    mac.term_ends = None;
    assert_eq!(
        failed(&mut mac),
        "FAIL stop: the node did not end within 210s of SIGTERM"
    );
    assert_eq!(
        mac.signals,
        [
            Signal::Usr2,
            Signal::Usr2,
            Signal::Term,
            Signal::Term,
            Signal::Kill
        ]
    );
    // The killed node's mount is taken away (after step 6's, and tierstore's and the other file
    // system's at step 7, and step 8's).
    assert_eq!(mac.ran_of("/sbin/umount").len(), 5);
    assert!(!mac.mounted());
    let mut mac = Model::healthy();
    mac.term_ends = Some(Exit::Code(1));
    assert_eq!(
        failed(&mut mac),
        "FAIL stop: the node exited 1 on SIGTERM, not 0"
    );
    let mut mac = Model::healthy();
    mac.leaves_mount = true;
    assert_eq!(
        failed(&mut mac),
        format!("FAIL stop: the node exited 0 and left {POINT} with tierstore's mount")
    );
    // The mount left behind is taken away after the failure: the four of the steps (step 7's
    // two), then this one.
    assert_eq!(
        mac.ran_of("/sbin/umount"),
        vec![format!("/sbin/umount -f {POINT}"); 5]
    );
    assert!(!mac.mounted());
    // The node that ends at the last look before the stop: the first count of looks at its
    // process whose run fails at the stop.
    let ends_at_the_stop = |after: u32| {
        let mut mac = Model::healthy();
        mac.dies = Some(Exit::Code(0));
        mac.dies_after = after;
        let line = failed(&mut mac);
        (line, mac.signals)
    };
    let (line, signals) = (0..10_000)
        .map(ends_at_the_stop)
        .find(|(line, _)| line.starts_with("FAIL stop"))
        .unwrap();
    assert_eq!(
        line,
        "FAIL stop: the node exited 0 before it was asked to stop"
    );
    assert_eq!(signals, [Signal::Usr2, Signal::Usr2]);
}

/// Asserts that a command of the steps that fails is named with its line, status and standard
/// error: the listing of the mounts, `umount`, the mount of the other file system, and the
/// unmount of it (the plain one, and the retry's).
#[test]
fn a_command_of_the_steps_that_fails_is_named() {
    let mut mac = Model::healthy();
    mac.fail("/sbin/mount", "mount: sysctl failed");
    assert_eq!(
        failed(&mut mac),
        "FAIL start: /sbin/mount  exited Some(1): mount: sysctl failed"
    );
    let mut mac = Model::healthy();
    mac.unstartable("/sbin/mount");
    assert_eq!(
        failed(&mut mac),
        "FAIL start: /sbin/mount could not be started"
    );
    let mut mac = Model::healthy();
    mac.fail("/sbin/umount", "umount: busy");
    assert_eq!(
        failed(&mut mac),
        format!("FAIL mount taken away: /sbin/umount -f {POINT} exited Some(1): umount: busy")
    );
    let mut mac = Model::healthy();
    mac.fail(
        "/sbin/mount_nfs",
        "mount_nfs: can't mount /trees from 127.0.0.1",
    );
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL another file system at the mount point: {} exited Some(1): mount_nfs: can't mount /trees from 127.0.0.1",
            cover_command()
        )
    );
    assert!(!mac.covered());
    let uncover = format!(
        "FAIL another file system at the mount point: /sbin/umount -f {POINT} exited Some(1): umount: busy"
    );
    let mut mac = Model::healthy();
    mac.uncover_fails = Some("umount: busy".to_owned());
    assert_eq!(failed(&mut mac), uncover);
    let mut mac = Model::healthy();
    mac.plain_umounts = 1;
    mac.eager_remounts = 1;
    mac.uncover_fails = Some("umount: busy".to_owned());
    assert_eq!(failed(&mut mac), uncover);
    assert_eq!(mac.ran_of("/sbin/mount_nfs").len(), 1);
}

/// Asserts that each step called without what an earlier step makes says what is missing.
#[test]
fn a_step_without_what_an_earlier_one_makes_says_so() {
    let mut mac = Model::healthy();
    let mut out = Vec::new();
    let mut run = Run {
        mac: &mut mac,
        out: &mut out,
        root: Path::new(ROOT),
        farm: FARM,
        tree: None,
        layout: None,
        front: None,
        cover: None,
        held: None,
        asked: 0,
    };
    assert_eq!(run.start().unwrap_err(), "no tree");
    let no_file = "the node has no file";
    assert_eq!(run.serves().unwrap_err(), no_file);
    assert_eq!(run.config_update().unwrap_err(), no_file);
    assert_eq!(run.update_under_load().unwrap_err(), no_file);
    assert_eq!(run.taken_away().unwrap_err(), no_file);
    assert_eq!(run.covered().unwrap_err(), no_file);
    assert_eq!(run.stop().unwrap_err(), no_file);
    let (_, layout) = run.derive(node::BUDGET).unwrap();
    run.layout = Some(layout.clone());
    let not_started = "the node has not started";
    assert_eq!(run.serves().unwrap_err(), not_started);
    assert_eq!(run.config_update().unwrap_err(), not_started);
    assert_eq!(run.update_under_load().unwrap_err(), not_started);
    assert_eq!(run.taken_away().unwrap_err(), not_started);
    assert_eq!(run.covered().unwrap_err(), not_started);
    assert_eq!(run.back(Path::new(POINT)).unwrap_err(), not_started);
    assert_eq!(run.read(&layout).unwrap_err(), "no tree");
    // A run that failed before the node started (which has no layout: the start sets it as the
    // node's program is started) prints no log and signals nothing.
    run.layout = None;
    run.after_failure();
    drop(run);
    assert!(out.is_empty());
    assert_eq!(mac.signals, []);
}
