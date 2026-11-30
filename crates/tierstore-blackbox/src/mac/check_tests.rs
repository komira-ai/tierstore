//! The check against the model of a Mac and its node (`model.rs`): a release that keeps its mount
//! passes every step; 0.3.215, which lost its mount after a config update and went on answering
//! `/readyz` 200, fails; and each other thing a release, the package or the machine can get wrong
//! fails the step it belongs to, with a line that says what.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::*;
use crate::mac::model::{Model, POINT, UPSTREAM};

/// The farm's Mac node file, as the release job gives it.
const FARM: &str = include_str!("../../../tierstore/tests/live_configs/mac-build-node.toml");

const PKG: &str = "/dist/tierstore-0.3.230-macos-arm64.pkg";

fn plan() -> Plan {
    Plan {
        pkg: PathBuf::from(PKG),
        version: "0.3.230".to_owned(),
        farm: FARM.to_owned(),
        scratch: PathBuf::from("/scratch"),
    }
}

/// The check on `mac`: whether it passed, and its lines.
fn checked(mac: &mut Model) -> (bool, Vec<String>) {
    let mut out = Vec::new();
    let passed = check(&plan(), mac, &mut out).is_ok();
    let text = String::from_utf8(out).unwrap();
    (passed, text.lines().map(str::to_owned).collect())
}

/// The step names of `lines`, with PASS or FAIL.
fn steps(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| line.split(':').next().unwrap().to_owned())
        .collect()
}

/// The last line of a run that failed.
fn failed(mac: &mut Model) -> String {
    let (passed, lines) = checked(mac);
    assert!(!passed, "{lines:#?}");
    lines.last().unwrap().clone()
}

const ALL: [&str; 9] = [
    "PASS upstream",
    "PASS install",
    "PASS serves after the install",
    "PASS config update",
    "PASS serves after the config update",
    "PASS mount taken away",
    "PASS serves after the mount came back",
    "PASS another file system at the mount point",
    "PASS serves after the other file system left",
];

/// Asserts that a release that keeps its mount passes every step, in order; that the package
/// was staged, installed and its job enabled as hostkeeper's installer does, the update hook run
/// for a first install from the staged release and the config hook from the installed binary,
/// each step in hostkeeper's order with `prepare` given the staged directory; that the tree was
/// put into the upstream; and what the steps of the mount say.
#[test]
fn a_release_that_keeps_its_mount_passes_every_step() {
    let mut mac = Model::healthy();
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert_eq!(steps(&lines), ALL);
    let tree = Tree::new("mac-check", TREE_FILES, TREE_FILE_BYTES).unwrap();
    assert_eq!(
        lines[0],
        format!("PASS upstream: {UPSTREAM}, the tree {}", tree.key())
    );
    assert_eq!(
        mac.puts,
        tree.objects()
            .iter()
            .map(|(key, _)| format!("/build-cas/{key}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        mac.ran_of("/usr/sbin/pkgutil"),
        [format!(
            "/usr/sbin/pkgutil --expand-full {PKG} /scratch/expanded"
        )]
    );
    assert_eq!(
        mac.ran_of("/usr/bin/ditto"),
        ["/usr/bin/ditto /scratch/expanded/tierstore.pkg/Payload /scratch/release/tree"]
    );
    assert_eq!(
        mac.ran_of("/usr/sbin/installer"),
        [format!(
            "/usr/sbin/installer -allowUntrusted -pkg {PKG} -target /"
        )]
    );
    assert_eq!(
        mac.ran_of("/bin/launchctl"),
        ["/bin/launchctl enable system/tierstore"]
    );
    let staged = "/scratch/release/tree/Library/Application Support/tierstore/bin/tierstore";
    assert_eq!(
        mac.ran_of(staged),
        [
            format!(
                "{staged} update-hook prepare /scratch/release --params /scratch/release.params"
            ),
            format!("{staged} update-hook cutover --params /scratch/release.params"),
            format!("{staged} update-hook verify --params /scratch/release.params"),
            format!("{staged} update-hook cleanup --params /scratch/release.params"),
        ]
    );
    assert_eq!(
        mac.ran_of(INSTALLED),
        [
            format!(
                "{INSTALLED} config-hook prepare /scratch/config --params /scratch/config.params"
            ),
            format!("{INSTALLED} config-hook cutover --params /scratch/config.params"),
            format!("{INSTALLED} config-hook verify --params /scratch/config.params"),
            format!("{INSTALLED} config-hook cleanup --params /scratch/config.params"),
        ]
    );
    assert_eq!(
        lines[2],
        format!(
            "PASS serves after the install: {POINT} mounted, /readyz 200, the tree read at {POINT}/trees/js.tierstore-mac-check-1/0"
        )
    );
    assert_eq!(
        lines[5],
        "PASS mount taken away: mounted again and /readyz 200 after 5s"
    );
    assert_eq!(
        lines[7],
        format!(
            "PASS another file system at the mount point: /readyz 503 not tierstore's mount: {POINT} has /dev/disk4s1 on {POINT} (hfs, local, nodev, nosuid, mounted by root); then mounted again and /readyz 200 after 5s"
        )
    );
    assert!(lines[3].ends_with(&format!(
        "/metricz names the file {}",
        tierstore::TreeDigest::of(&mac.files[Path::new(hook::CONFIG_FILE)].0)
    )));
}

/// Asserts what the check installs: its scratch directory root's alone, the farm's file with the check's upstream and the first
/// budget, root's and the account's to read (0640, chowned `root:_tierstore`), each key file the
/// file names the account's alone (0600), the cache and put directories made and the account's,
/// the params of both hooks, and the config package's copy of the updated file at the path
/// hostkeeper stages it and then in place.
#[test]
fn the_check_installs_the_farms_file_with_its_upstream_and_keys() {
    let mut mac = Model::healthy();
    assert!(checked(&mut mac).0);
    let (updated, layout) = node::derive(FARM, UPSTREAM, node::UPDATED_BUDGET).unwrap();
    assert_eq!(
        mac.files[Path::new(hook::CONFIG_FILE)],
        (updated.clone().into_bytes(), 0o640)
    );
    assert_eq!(
        mac.files[Path::new("/scratch/config/tree/usr/local/tierstore/etc/tierstore.toml")],
        (updated.into_bytes(), 0o640)
    );
    for (n, key) in layout.keys.iter().chain([&layout.upstream_key]).enumerate() {
        assert_eq!(
            mac.files[key.as_path()],
            (
                format!("mac-check-{n}\nmac-check-secret-of-key-{n}\n").into_bytes(),
                0o600
            )
        );
    }
    assert_eq!(
        mac.ran_of("/usr/sbin/chown"),
        [
            "/usr/sbin/chown _tierstore:_tierstore /usr/local/tierstore/etc/access.key",
            "/usr/sbin/chown _tierstore:_tierstore /usr/local/tierstore/etc/daemons.key",
            "/usr/sbin/chown _tierstore:_tierstore /usr/local/tierstore/etc/upstream.key",
            "/usr/sbin/chown root:_tierstore /usr/local/tierstore/etc/tierstore.toml",
            "/usr/sbin/chown _tierstore:_tierstore /usr/local/tierstore/cache/build-cas",
            "/usr/sbin/chown _tierstore:_tierstore /usr/local/tierstore/put",
            "/usr/sbin/chown root:_tierstore /usr/local/tierstore/etc/tierstore.toml",
        ]
    );
    assert_eq!(
        mac.ran_of("/bin/mkdir"),
        [
            "/bin/mkdir -p -m 0700 /scratch",
            "/bin/mkdir -p /usr/local/tierstore/cache/build-cas",
            "/bin/mkdir -p /usr/local/tierstore/put",
        ]
    );
    assert_eq!(
        mac.files[Path::new("/scratch/release.params")],
        (
            hook::params(Path::new("/scratch/release"), "0.3.230").into_bytes(),
            0o600
        )
    );
    assert_eq!(
        mac.files[Path::new("/scratch/config.params")],
        (
            hook::params(Path::new("/scratch/config"), CONFIG_VERSION).into_bytes(),
            0o600
        )
    );
}

/// Asserts that 0.3.215, which looked at its mount once at its start, fails when its mount goes
/// after the config update: the mount is never made again and `/readyz` answered 200 without
/// it. Every step before passes, so the failure is the lost mount and nothing else.
#[test]
fn release_0_3_215_fails_when_its_mount_goes_after_the_config_update() {
    let mut mac = Model::release_0_3_215();
    let (passed, lines) = checked(&mut mac);
    assert!(!passed);
    assert_eq!(
        steps(&lines),
        [&ALL[..5], &["FAIL mount taken away"]].concat()
    );
    assert_eq!(
        lines[5],
        format!(
            "FAIL mount taken away: tierstore's mount was not at {POINT} with /readyz 200 within 180s: nothing is mounted there, /readyz 200 ready; /readyz answered 200 while it was not"
        )
    );
    assert_eq!(mac.now(), BACK_WITHIN);
}

/// Asserts that a release that mounts again but answers `/readyz` 200 with another file system
/// at its mount point fails, and that the image is taken away before the check ends.
#[test]
fn a_release_that_answers_200_over_another_file_system_fails() {
    let mut mac = Model::healthy();
    mac.notices_other = false;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL another file system at the mount point: /readyz answered 200 ready for 60s while {POINT} held another file system (/dev/disk4s1 on {POINT} (hfs, local, nodev, nosuid, mounted by root))"
        )
    );
    assert_eq!(
        mac.ran_of("/usr/bin/hdiutil").last().unwrap(),
        &format!("/usr/bin/hdiutil detach -force {POINT}")
    );
}

/// Asserts that a mount the watch makes again before the image is attached is taken away and the
/// image attached again, that the check gives up after three tries naming both file systems, and
/// that a try that finds nothing mounted attaches without an unmount.
#[test]
fn an_image_over_tierstores_mount_is_tried_again() {
    // The first remount at once is the mount taken away's; the next two beat the image.
    let mut mac = Model::healthy();
    mac.eager_remounts = 3;
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert_eq!(
        mac.ran_of("/usr/bin/hdiutil attach").len(),
        3,
        "{:#?}",
        mac.ran_of("/usr/bin/hdiutil")
    );

    let mut mac = Model::healthy();
    mac.eager_remounts = u32::MAX;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL another file system at the mount point: the image never covered {POINT} alone in 3 tries: 2 file systems: 127.0.0.1:/ on {POINT} (nfs, nodev, nosuid, read-only, mounted by _tierstore); /dev/disk4s1 on {POINT} (hfs, local, nodev, nosuid, mounted by root)"
        )
    );

    let mut mac = Model::healthy();
    mac.eager_remounts = 2;
    mac.detach_takes_all = true;
    assert!(checked(&mut mac).0);
    let umounts = mac.ran_of("/sbin/umount");
    // The mount taken away, then the first try's; the second try found nothing to take away.
    assert_eq!(umounts.len(), 2, "{umounts:#?}");
}

/// Asserts that a hand-over of the config update that loses the mount fails at once, before the
/// watch could make it again: the node must serve when the config hook's verify ends.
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

/// A change to a healthy model, and the last line of the check on it.
type Spoiled = (fn(&mut Model), String);

/// Asserts each way the node may not serve after its install, each with its line.
#[test]
fn a_node_that_does_not_serve_fails_naming_what() {
    let cases: [Spoiled; 6] = [
        (
            |mac| mac.mounts = false,
            format!(
                "FAIL serves after the install: {POINT} is not tierstore's mount: nothing is mounted there"
            ),
        ),
        (
            |mac| mac.trees_dir = false,
            format!(
                "FAIL serves after the install: {POINT}/trees is not a directory: the mount does not answer as tierstore's"
            ),
        ),
        (
            |mac| mac.readyz = Some((503, "draining\n".to_owned())),
            "FAIL serves after the install: /readyz answered 503 draining with the mount in place"
                .to_owned(),
        ),
        (
            |mac| mac.front_down = true,
            "FAIL serves after the install: GET http://127.0.0.1:9300/readyz: Connection refused"
                .to_owned(),
        ),
        (
            |mac| mac.refuses = true,
            "FAIL serves after the install: the provider refused js.tierstore-mac-check-1: FailedPrecondition: no such tree"
                .to_owned(),
        ),
        (
            |mac| mac.outside = true,
            format!(
                "FAIL serves after the install: the Mount answered /elsewhere/js.tierstore-mac-check-1/0, which is not below the mount point {POINT}"
            ),
        ),
    ];
    for (spoil, line) in cases {
        let mut mac = Model::healthy();
        spoil(&mut mac);
        assert_eq!(failed(&mut mac), line);
    }
}

/// Asserts that a tree read through the mount that fails, and a Release that is not answered,
/// fail the step, and that the source is released when its read failed.
#[test]
fn a_tree_that_cannot_be_read_or_released_fails() {
    let mut mac = Model::healthy();
    mac.read_fails = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL serves after the install: the tree at {POINT}/trees/js.tierstore-mac-check-1/0: d0000/f0000000: Operation not permitted"
        )
    );
    let mut mac = Model::healthy();
    mac.release_fails = true;
    assert_eq!(
        failed(&mut mac),
        "FAIL serves after the install: the Release of js.tierstore-mac-check-1: not now (no answer within 5s)"
    );
}

/// Asserts that a provider that answers "not now" is asked again a second later, as the agent
/// asks, and that one that answers it past the agent's 120 s fails naming its last answer.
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
        "FAIL serves after the install: no tree for js.tierstore-mac-check-1 within 120s: Unavailable: too many placements"
    );
    assert_eq!(mac.now(), TREE_WITHIN);
}

/// Asserts that the install fails at the first thing that does not succeed, naming it: the
/// upstream, the expansion of the package, its components, the installer, a file the check
/// writes, a directory it makes, and a hook step.
#[test]
fn an_install_that_cannot_be_done_fails_naming_what() {
    let mut mac = Model::healthy();
    mac.put_fails = true;
    let tree = Tree::new("mac-check", TREE_FILES, TREE_FILE_BYTES).unwrap();
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL install: PUT /build-cas/{} to the upstream answered 500",
            tree.objects()[0].0
        )
    );

    let mut mac = Model::healthy();
    mac.fail("/usr/sbin/pkgutil", "pkgutil: no such file");
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL install: /usr/sbin/pkgutil --expand-full {PKG} /scratch/expanded exited Some(1): pkgutil: no such file"
        )
    );

    let mut mac = Model::healthy();
    mac.components = Some(vec![
        "a.pkg".to_owned(),
        "Distribution".to_owned(),
        "b.pkg".to_owned(),
    ]);
    assert_eq!(
        failed(&mut mac),
        format!("FAIL install: {PKG} expanded to 2 components, not one: a.pkg, b.pkg")
    );

    let mut mac = Model::healthy();
    mac.components = None;
    assert_eq!(
        failed(&mut mac),
        "FAIL install: /scratch/expanded: No such file or directory"
    );

    let mut mac = Model::healthy();
    mac.unstartable("/usr/sbin/installer");
    assert_eq!(
        failed(&mut mac),
        "FAIL install: /usr/sbin/installer could not be started"
    );

    let mut mac = Model::healthy();
    mac.unwritable = Some(PathBuf::from("/usr/local/tierstore/etc/access.key"));
    assert_eq!(
        failed(&mut mac),
        "FAIL install: /usr/local/tierstore/etc/access.key: Permission denied"
    );

    let mut mac = Model::healthy();
    mac.unwritable = Some(PathBuf::from(hook::CONFIG_FILE));
    assert_eq!(
        failed(&mut mac),
        "FAIL install: /usr/local/tierstore/etc/tierstore.toml: Permission denied"
    );

    let mut mac = Model::healthy();
    mac.unwritable = Some(PathBuf::from("/scratch/release.params"));
    assert_eq!(
        failed(&mut mac),
        "FAIL install: /scratch/release.params: Permission denied"
    );

    let mut mac = Model::healthy();
    mac.fail("/bin/mkdir -p /usr", "mkdir: Read-only file system");
    assert_eq!(
        failed(&mut mac),
        "FAIL install: /bin/mkdir -p /usr/local/tierstore/cache/build-cas exited Some(1): mkdir: Read-only file system"
    );

    let mut mac = Model::healthy();
    mac.script_err(
        "update-hook verify",
        Some(1),
        "{\"reason\":\"not_ready\"}",
        "",
    );
    assert_eq!(
        failed(&mut mac),
        "FAIL install: update-hook verify exited 1: {\"reason\":\"not_ready\"} (standard error: )"
    );
}

/// Asserts that a farm file the check cannot read stops it before it installs anything.
#[test]
fn a_farm_file_without_a_mount_point_stops_the_install() {
    let mut mac = Model::healthy();
    let mut out = Vec::new();
    let plan = Plan {
        farm: FARM.replace("mountpoint   =", "elsewhere   ="),
        ..plan()
    };
    assert!(check(&plan, &mut mac, &mut out).is_err());
    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        text.lines().last().unwrap(),
        format!("FAIL install: {}", node_error(&plan.farm))
    );
    assert_eq!(
        node_error(&plan.farm),
        "the farm's node file has no mountpoint"
    );
    assert!(mac.ran_of("/usr/sbin/installer").is_empty());
}

/// What [`node::derive`] says of `farm`.
fn node_error(farm: &str) -> String {
    node::derive(farm, UPSTREAM, node::BUDGET).unwrap_err()
}

/// Asserts that the config update fails at the first thing that does not succeed, naming it: a
/// config hook step, the file put in place, and a `/metricz` that does not name the new file.
#[test]
fn a_config_update_that_cannot_be_applied_fails_naming_what() {
    let mut mac = Model::healthy();
    mac.script_err(
        "config-hook cutover",
        Some(1),
        "{\"reason\":\"probe_failed\"}",
        "",
    );
    assert_eq!(
        failed(&mut mac),
        "FAIL config update: config-hook cutover exited 1: {\"reason\":\"probe_failed\"} (standard error: )"
    );

    let mut mac = Model::healthy();
    mac.unwritable = Some(PathBuf::from(
        "/scratch/config/tree/usr/local/tierstore/etc/tierstore.toml",
    ));
    assert_eq!(
        failed(&mut mac),
        "FAIL config update: /scratch/config/tree/usr/local/tierstore/etc/tierstore.toml: Permission denied"
    );

    let mut mac = Model::healthy();
    mac.unwritable = Some(PathBuf::from("/scratch/config.params"));
    assert_eq!(
        failed(&mut mac),
        "FAIL config update: /scratch/config.params: Permission denied"
    );

    let mut mac = Model::healthy();
    mac.digest_shown = false;
    let (updated, _) = node::derive(FARM, UPSTREAM, node::UPDATED_BUDGET).unwrap();
    let digest = tierstore::TreeDigest::of(updated.as_bytes());
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL config update: /metricz (200) does not name the installed file: no line tierstore_config_info{{sha256=\"{digest}\"}} 1"
        )
    );

    let mut mac = Model::healthy();
    mac.metricz_down = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL config update: /metricz (503) does not name the installed file: no line tierstore_config_info{{sha256=\"{digest}\"}} 1"
        )
    );
}

/// Asserts that a node whose mount is made again at once but whose `/readyz` stays 503 fails the
/// step: the mount back is not enough, the node must say it is ready, and the line does not say
/// it answered 200 without its mount, since it never did.
#[test]
fn a_node_that_mounts_again_but_stays_not_ready_fails() {
    let mut mac = Model::healthy();
    mac.eager_remounts = 1;
    mac.stuck_not_ready = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL mount taken away: tierstore's mount was not at {POINT} with /readyz 200 within 180s: tierstore's mount, /readyz 503 not mounted: {POINT}"
        )
    );
}

/// Asserts that a mount that cannot be taken away, a listing of the mounts that fails, and an
/// image that cannot be made or taken away each fail their step, naming the command.
#[test]
fn a_command_of_the_mount_steps_that_fails_is_named() {
    let mut mac = Model::healthy();
    mac.fail("/sbin/umount -f", "umount: Resource busy");
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL mount taken away: /sbin/umount -f {POINT} exited Some(1): umount: Resource busy"
        )
    );

    let mut mac = Model::healthy();
    mac.fail("/sbin/mount", "mount: cannot list");
    assert_eq!(
        failed(&mut mac),
        "FAIL serves after the install: /sbin/mount  exited Some(1): mount: cannot list"
    );

    let mut mac = Model::healthy();
    mac.fail("/usr/bin/hdiutil create", "hdiutil: create failed");
    assert_eq!(
        failed(&mut mac),
        "FAIL another file system at the mount point: /usr/bin/hdiutil create -size 8m -fs HFS+ -volname mac-check -ov /scratch/other.dmg exited Some(1): hdiutil: create failed"
    );

    let mut mac = Model::healthy();
    mac.fail("/usr/bin/hdiutil detach", "hdiutil: detach failed");
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL another file system at the mount point: /usr/bin/hdiutil detach -force {POINT} exited Some(1): hdiutil: detach failed"
        )
    );

    // The detach of a try whose image went over tierstore's mount.
    let mut mac = Model::healthy();
    mac.eager_remounts = 2;
    mac.fail("/usr/bin/hdiutil detach", "hdiutil: detach failed");
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL another file system at the mount point: /usr/bin/hdiutil detach -force {POINT} exited Some(1): hdiutil: detach failed"
        )
    );
}

/// Asserts that the steps that need the tree or the installed node file say so when they run
/// without them, rather than look at a node that was never set up.
#[test]
fn a_step_without_its_tree_or_node_file_says_so() {
    let mut mac = Model::healthy();
    let mut out = Vec::new();
    let mut run = Run {
        mac: &mut mac,
        out: &mut out,
        tree: None,
        layout: None,
        asked: 0,
    };
    assert_eq!(run.install(&plan()).unwrap_err(), "no tree");
    assert_eq!(run.serves().unwrap_err(), "no node file was installed");
    assert_eq!(run.taken_away().unwrap_err(), "no node file was installed");
    assert_eq!(
        run.covered(&plan()).unwrap_err(),
        "no node file was installed"
    );
    let (_, layout) = node::derive(FARM, UPSTREAM, node::BUDGET).unwrap();
    assert_eq!(run.read(&layout).unwrap_err(), "no tree");
    assert_eq!(
        run.config_update(&plan()).unwrap_err(),
        "no node file was installed"
    );
    let bad = Plan {
        farm: "not = [toml".to_owned(),
        ..plan()
    };
    assert!(
        run.config_update(&bad)
            .unwrap_err()
            .starts_with("the farm's node file is not TOML: ")
    );
}

/// Asserts that the waits are bounds on what the check looks for, not pauses: a release that
/// comes back at once is taken at its first look, so the check's clock moved only by the looks.
#[test]
fn a_mount_that_is_back_at_the_first_look_is_taken_at_once() {
    let mut mac = Model::healthy();
    mac.eager_remounts = 1;
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert_eq!(
        lines[5],
        "PASS mount taken away: mounted again and /readyz 200 after 0s"
    );
    assert!(mac.now() < Duration::from_secs(60));
}
