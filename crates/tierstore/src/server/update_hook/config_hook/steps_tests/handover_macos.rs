//! A config update of a Mac whose one process serves the volume (the farm's file, with its `fs`
//! interface): the hand-over to the next image of the job's process, as the update of the release
//! is, so that the mount stays under the jobs. The new image is told from the one before by the
//! digest of the file it read (`tierstore_config_info`), since both are the same build.
//!
//! What the tests cover, and why it is all of it: the way `prepare` chooses for each kind of
//! change of the file that serves (one the next image takes over, none at all, one it could not
//! take over, the listening addresses, the `mode = "restart"` override, a binary that lacks the
//! word, a staged file the binary refuses); what `cutover` does with each recorded way (the
//! signal, a job already on the file, a run again, a new image that does not serve); `verify`'s
//! proof of the volume; the `rollback` of a hand-over; and a second update after the first. Every
//! branch of the Mac's part of `prepare_params` and of the arm's config package is one of them.

use std::path::{Path, PathBuf};

use super::super::super::launchd_tests::fake as mac;
use super::super::super::{Class, Marker, Mode, Reason, Record, Step};
use super::macos::{Mac, mac_update};
use super::{PKG_NEW, lin, staged};
use crate::server::config_testing::live_configs::{MAC, MAC_MOUNT, swap};
use Step::{Cleanup, Cutover, Prepare, Rollback, Verify};

/// The config package after `PKG_NEW`.
const PKG_NEWER: &str = "/var/lib/hostkeeper/packages/tierstore-config/1.2.0";

/// The farm's file with a cache budget the next image takes over as it is.
fn bigger_cache() -> String {
    swap(
        MAC,
        "budget           = \"200GiB\"",
        "budget           = \"300GiB\"",
        1,
    )
}

/// The farm's Mac serving the farm's file, its mount listed, with `staged` staged.
fn farm_mac(staged_file: &str) -> Mac {
    let node = Mac::new();
    node.files.put(Path::new(mac::CONFIG), MAC);
    node.files.put(&staged(mac::CONFIG), staged_file);
    node.files
        .mounts
        .borrow_mut()
        .insert(PathBuf::from(MAC_MOUNT));
    // The job runs on the farm's file.
    node.fake.set_job(Some(mac::OLD));
    node
}

/// The launchd calls that act: every call but the looks.
fn acts(node: &Mac) -> Vec<String> {
    node.fake
        .launchd_calls()
        .into_iter()
        .filter(|call| !call.starts_with("launchd.loaded"))
        .collect()
}

fn kill() -> String {
    format!("launchd.kill SIGUSR2 {}", mac::LABEL)
}

/// Asserts that a config update of the farm's Mac whose change the next image takes over (a
/// bigger cache) is the hand-over: `prepare` records `mode = "handover"` and stops nothing;
/// `cutover` sends the job `SIGUSR2` once, boots nothing out and in (the mount stays listed under
/// the jobs throughout), and ends with the job's process on the new file; `verify` proves the
/// volume and `cleanup` commits with no mode left on record. Catches the refusal of every config
/// update of a Mac that serves (`mode_unsupported`), and a config update that restarts the job.
#[test]
fn a_config_update_of_the_farms_mac_hands_over_and_keeps_the_mount() {
    let node = farm_mac(&bigger_cache());
    let p = mac_update();
    let before = node.fake.read_sha();
    let prepared = node.step(Prepare, &p);
    lin::assert_ok(&prepared);
    assert!(lin::detail(&prepared).contains("hands over to the next image"));
    assert_eq!(node.fake.record().mode, Some(Mode::Handover));
    assert!(acts(&node).is_empty());

    lin::assert_ok(&node.step(Cutover, &p));
    assert_eq!(acts(&node), [kill()]);
    assert!(node.files.mounts.borrow().contains(Path::new(MAC_MOUNT)));
    assert_eq!(node.fake.read_sha(), Some(node.installed_sha()));
    assert_ne!(node.fake.read_sha(), before);

    node.go(&p, &[Verify, Cleanup]);
    let end = node.fake.record();
    assert_eq!((end.updating, end.mode), (false, None));
    assert!(end.committed());
    assert_eq!(acts(&node), [kill()]);
    assert_eq!(node.fake.snapshot().job, Some(PathBuf::from(mac::OLD)));
}

/// Asserts that a second config update right after the first is the hand-over again: from the
/// package the first installed, to a third file, with one more `SIGUSR2` and the job's process on
/// the third file. Catches a record the first update leaves that the next `prepare` refuses, or a
/// mode on record that makes the second a restart.
#[test]
fn a_second_config_update_of_the_farms_mac_right_after_the_first_hands_over_again() {
    let node = farm_mac(&bigger_cache());
    node.go(&mac_update(), &[Prepare, Cutover, Verify, Cleanup]);
    let third = swap(
        &bigger_cache(),
        "whole_fill_limit = \"128MiB\"",
        "whole_fill_limit = \"256MiB\"",
        1,
    );
    let next = mac::params_for(PKG_NEWER, "1.2.0", Some((PKG_NEW, "1.1.0")));
    node.files.put(
        &super::super::staged_copy(Path::new(PKG_NEWER), Path::new(mac::CONFIG)),
        &third,
    );
    node.go(&next, &[Prepare]);
    assert_eq!(node.fake.record().mode, Some(Mode::Handover));
    node.go(&next, &[Cutover, Verify, Cleanup]);
    assert_eq!(acts(&node), [kill(), kill()]);
    assert_eq!(
        node.fake.read_sha(),
        Some(crate::server::build_info::config_sha256(&third))
    );
    assert!(node.fake.record().committed());
}

/// Asserts that a config package whose file is the one that serves (the version moved, the bytes
/// did not) commits with no signal at all: the job already serves the installed file. Catches a
/// drain of every Mac's process for a package that changes nothing.
#[test]
fn an_unchanged_file_commits_without_a_hand_over() {
    let node = farm_mac(MAC);
    node.go(&mac_update(), &[Prepare, Cutover, Verify, Cleanup]);
    assert!(acts(&node).is_empty());
    assert!(node.fake.record().committed());
}

/// Asserts that a `cutover` run again after it handed over sends no second `SIGUSR2`: the job
/// already serves the installed file. Catches a second drain of the node by a re-run.
#[test]
fn a_cutover_run_again_after_the_hand_over_sends_no_second_signal() {
    let node = farm_mac(&bigger_cache());
    let p = mac_update();
    node.go(&p, &[Prepare, Cutover, Cutover]);
    assert_eq!(acts(&node), [kill()]);
    assert!(node.fake.record().has(Marker::Swapped));
}

/// Asserts that a staged file the binary that serves refuses fails `prepare` with config_refused,
/// blamed on the release hostkeeper rolls out (`class` release), with the binary's line, before
/// anything is recorded or signalled; the job's process stays on the file before, and the
/// `rollback` hostkeeper runs next has nothing to undo. Catches a bad file that reaches the next
/// image (which would exit on it, and launchd would start the job again, unmounted), and a
/// failure blamed on the node.
#[test]
fn a_staged_file_the_binary_refuses_leaves_the_old_process_serving() {
    let node = farm_mac(&bigger_cache());
    node.files
        .refuse(&staged(mac::CONFIG), "server.bucket: unknown");
    let p = mac_update();
    let before = node.fake.read_sha();
    let done = node.step(Prepare, &p);
    lin::assert_failed(&done, Reason::ConfigRefused);
    assert_eq!(done.report.class, Class::Release);
    assert!(lin::detail(&done).contains("server.bucket: unknown"));
    assert_eq!(node.fake.record(), Record::idle(None));
    lin::assert_ok(&node.step(Rollback, &p));
    assert!(acts(&node).is_empty());
    assert_eq!(node.fake.read_sha(), before);
}

/// Asserts that a new image that does not answer on the new file fails `cutover` (not_ready),
/// and that the `rollback`, with the file before put back, boots the job out and in on it, with
/// no second `SIGUSR2`: the job serves the file before with nothing in flight. Catches a rollback
/// of a config hand-over that signals a process that hangs in its hand-over.
#[test]
fn a_hand_over_that_hangs_is_restarted_on_the_file_before() {
    let node = farm_mac(&bigger_cache());
    let p = mac_update();
    let before = node.fake.read_sha();
    node.go(&p, &[Prepare]);
    node.fake.hang_at_hand_over(true);
    lin::assert_failed(&node.step(Cutover, &p), Reason::NotReady);
    lin::assert_ok(&node.step(Rollback, &p));
    assert_eq!(
        acts(&node),
        [
            kill(),
            format!("launchd.bootout {}", mac::LABEL),
            format!(
                "launchd.bootstrap {}",
                crate::server::update_hook::LAUNCHD_PLIST
            )
        ]
    );
    assert_eq!(node.fake.read_sha(), before);
    assert_eq!(node.fake.record(), Record::idle(None));
    assert!(node.files.mounts.borrow().contains(Path::new(MAC_MOUNT)));
}

/// Asserts that `verify` of the hand-over requires the volume served, as an update of the release
/// does: with the mount no longer listed it fails not_ready naming the mount point, and records
/// nothing as verified. Catches a config update that commits a Mac whose mount went.
#[test]
fn verify_of_a_config_hand_over_requires_the_volume_served() {
    let node = farm_mac(&bigger_cache());
    let p = mac_update();
    node.go(&p, &[Prepare, Cutover]);
    node.files.mounts.borrow_mut().clear();
    let done = node.step(Verify, &p);
    lin::assert_failed(&done, Reason::NotReady);
    assert!(
        lin::detail(&done).contains(MAC_MOUNT),
        "{}",
        lin::detail(&done)
    );
    assert!(!node.fake.record().has(Marker::Verified));
}

/// Asserts that each change the next image could not take over, on the farm's Mac, is refused by
/// `prepare` with mode_unsupported naming it, with nothing recorded or signalled: another S3
/// address (the sockets it is handed), another cache path (the lock), another NFS address (the
/// NFS socket the clients' mount waits on); and that `mode = "restart"` lets the first through as
/// a restart (boot-out and bootstrap, no signal), recording no mode. Catches a hand-over whose new
/// image refuses its offer and exits, which launchd answers with a start that unmounts.
#[test]
fn a_change_the_next_image_could_not_take_over_is_refused_unless_a_restart_is_declared() {
    let cases = [
        (
            swap(MAC, "127.0.0.1:9300", "127.0.0.1:9301", 1),
            "the listening addresses",
        ),
        (
            swap(MAC, "cache/build-cas\"", "cache/other\"", 1),
            "local_cache.path",
        ),
        (
            swap(
                MAC,
                "listen = \"127.0.0.1:12049\"",
                "listen = \"127.0.0.1:12050\"",
                1,
            ),
            "nfs.listen",
        ),
    ];
    for (staged_file, named) in &cases {
        let node = farm_mac(staged_file);
        let done = node.step(Prepare, &mac_update());
        lin::assert_failed(&done, Reason::ModeUnsupported);
        let said = lin::detail(&done);
        assert!(said.contains(named), "{said}");
        assert!(said.contains("mode = \"restart\""), "{said}");
        assert_eq!(node.fake.record(), Record::idle(None));
        assert!(acts(&node).is_empty());
    }
    let node = farm_mac(&cases[0].0);
    let declared = mac::params_with(
        PKG_NEW,
        "1.1.0",
        Some((super::PKG_OLD, "1.0.0")),
        "mode = \"restart\"\n",
    );
    node.go(&declared, &[Prepare]);
    assert_eq!(node.fake.record().mode, None);
    node.go(&declared, &[Cutover]);
    assert_eq!(
        acts(&node),
        [
            format!("launchd.bootout {}", mac::LABEL),
            format!("launchd.bootstrap {}", super::super::super::LAUNCHD_PLIST),
        ]
    );
}

/// Asserts that a Mac whose binary does not list `handoff-exec-v1` refuses the config update of
/// the farm's file with mode_unsupported naming the word and the binary that serves, with nothing
/// recorded. Catches a config update that falls back to a restart under the mount.
#[test]
fn a_binary_without_the_hand_over_refuses_the_config_update_of_a_mac_that_serves() {
    let node = Mac::listing(&[]);
    node.files.put(Path::new(mac::CONFIG), MAC);
    node.files.put(&staged(mac::CONFIG), &bigger_cache());
    let done = node.step(Prepare, &mac_update());
    lin::assert_failed(&done, Reason::ModeUnsupported);
    let said = lin::detail(&done);
    assert!(
        said.contains("the binary that serves lacks handoff-exec-v1"),
        "{said}"
    );
    assert_eq!(node.fake.record(), Record::idle(None));
}

/// Asserts that a Mac whose files are a build node's with no `fs` interface (no mount to keep)
/// takes a change the next image takes over by the hand-over too, and one it could not (another
/// cache path) by a restart, not a refusal. Catches a refusal on a node that holds no mount.
#[test]
fn a_build_node_without_a_mount_hands_over_or_restarts() {
    let plain = "[[interface]]\ntype = \"s3\"\nparams = { addresses = [\"127.0.0.1:9300\"] }\n\n\
                 [server]\nbucket = \"b\"\n\n[local_cache]\npath = \"/c\"\nbudget = \"1GiB\"\n\n\
                 [cold_store]\nkind = \"memory\"\n";
    for (staged_file, way) in [
        (plain.replace("1GiB", "2GiB"), Some(Mode::Handover)),
        (plain.replace("\"/c\"", "\"/d\""), None),
    ] {
        let node = Mac::new();
        node.files.put(Path::new(mac::CONFIG), plain);
        node.files.put(&staged(mac::CONFIG), &staged_file);
        node.fake.set_job(Some(mac::OLD));
        let p = mac_update();
        node.go(&p, &[Prepare]);
        assert_eq!(node.fake.record().mode, way);
        node.go(&p, &[Cutover, Verify, Cleanup]);
        let signalled = acts(&node) == [kill()];
        assert_eq!(signalled, way.is_some(), "{:?}", acts(&node));
        assert_eq!(node.fake.read_sha(), Some(node.installed_sha()));
    }
}

/// Asserts that a record of a release update that names a mode is refused by the arm
/// (state_invalid), and so is a config package's record whose mode is a restart: the one mode a
/// Mac records is a config package's hand-over. Catches a record of another arm taken for one of
/// this one's.
#[test]
fn only_a_config_packages_hand_over_is_a_mode_a_mac_records() {
    let fake = mac::Fake::new();
    let mut record = mac::in_flight(false);
    record.mode = Some(Mode::Handover);
    fake.set_record(&record);
    mac::assert_failed(&fake.run(Cutover), Reason::StateInvalid);
    record.mode = Some(Mode::Restart);
    fake.set_record(&record);
    mac::assert_failed(&fake.run_for_config(Cutover), Reason::StateInvalid);
}
