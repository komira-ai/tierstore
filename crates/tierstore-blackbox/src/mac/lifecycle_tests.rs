//! The steps of the mount's life (`lifecycle.rs`) against the model of a Mac and its node: the
//! releases that broke each contract fail the step that holds it (0.3.226 the start whose mount
//! cannot be made, a hand-over that leaves the mount unanswered under load the config update under
//! load; 0.3.215 the mount taken away is in `check_tests.rs`), and each other way a node can break
//! them fails the step with a line that says what.

use super::super::tests::{checked, failed, steps};
use super::super::{TREE_FILE_BYTES, TREE_FILES};
use super::*;
use crate::mac::model::{Model, PID, POINT, ROOT, START_LINE};
use crate::mac::{Exit, Reads, Signal};

/// The steps before the config update under load, all passed.
const BEFORE_LOAD: [&str; 5] = [
    "PASS upstream",
    "PASS start",
    "PASS serves after the start",
    "PASS config update",
    "PASS serves after the config update",
];

/// Asserts that 0.3.226's behaviour (a start whose mount cannot be made ends with status 1 before
/// its start line) passes every step of the first node and fails the start whose mount cannot be
/// made, naming the end; that the second node's log is printed; and that it is sent no signal.
#[test]
fn release_0_3_226_fails_the_start_whose_mount_cannot_be_made() {
    let mut mac = Model::release_0_3_226();
    let (passed, lines) = checked(&mut mac);
    assert!(!passed);
    let all = super::super::tests::ALL;
    let mut expected: Vec<String> = all[..all.len() - 1]
        .iter()
        .map(|step| (*step).to_owned())
        .collect();
    expected.push("FAIL a start whose mount cannot be made".to_owned());
    expected.push("LOG tierstore".to_owned());
    assert_eq!(steps(&lines), expected);
    assert_eq!(
        lines[all.len() - 1],
        format!(
            "FAIL a start whose mount cannot be made: {ROOT}/tierstore exited 1 before its start line: tierstore: fs.mountpoint /private/var/empty is owned by uid 0"
        )
    );
    assert_eq!(mac.signals, [Signal::Usr2, Signal::Usr2, Signal::Term]);
}

/// Asserts that a hand-over that leaves the mount unanswered under load past its dead timeout
/// (komira-ai/tierstore#658: the kernel fails the reads, then unmounts the dead mount) fails the
/// config update under load at the first look that finds the mount gone, naming the 200 `/readyz`
/// gave meanwhile; and that the readers are stopped after it.
#[test]
fn a_hand_over_that_loses_the_mount_under_load_fails_while_readyz_says_200() {
    let mut mac = Model::healthy();
    mac.handover_goes_dead = true;
    let (passed, lines) = checked(&mut mac);
    assert!(!passed);
    let mut expected: Vec<String> = BEFORE_LOAD.iter().map(|step| (*step).to_owned()).collect();
    expected.push("FAIL config update under load".to_owned());
    expected.push("LOG tierstore".to_owned());
    assert_eq!(steps(&lines), expected);
    assert_eq!(
        lines[5],
        format!(
            "FAIL config update under load: {POINT} lost tierstore's mount under load: nothing is mounted there, /readyz 200 ready read-only"
        )
    );
    assert_eq!(mac.reads(), Reads::default());
    assert_eq!(mac.signals, [Signal::Usr2, Signal::Usr2, Signal::Term]);
}

/// Asserts that a read through the mount that fails during the hand-over under load fails the
/// step, naming the count and the first failure, though the mount stays listed.
#[test]
fn a_read_that_fails_under_load_fails_though_the_mount_stays() {
    let mut mac = Model::healthy();
    mac.handover_goes_dead = true;
    mac.dead_listed = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL config update under load: a read through the mount failed under load (8 of 8 passes failed): the tree at {POINT}/trees: d0000/f0000000: Device not configured"
        )
    );
}

/// Asserts that readers that end no pass after the hand-over (each held in a read) fail the step
/// at the bound, naming every reader's passes then and at the hand-over.
#[test]
fn readers_held_through_the_hand_over_fail_at_the_bound() {
    let mut mac = Model::healthy();
    mac.readers_stall_from = Some(0);
    assert_eq!(
        failed(&mut mac),
        "FAIL config update under load: the readers did not each read every tree again within 300s of the hand-over: [0, 0, 0, 0, 0, 0, 0, 0] passes, [0, 0, 0, 0, 0, 0, 0, 0] before it"
    );
}

/// Asserts that a hand-over that closes the check's connection to the provider's socket (each
/// image serves the socket itself, so the next image answers on a new connection) passes: the
/// first call after each `SIGUSR2` gets no answer and is asked again on a new connection, the
/// Prepare of the serve after the config update and the first Release of the twenty trees after
/// the one under load, and every tree is released once after its answer.
#[test]
fn a_hand_over_that_closes_the_providers_connection_passes() {
    let mut mac = Model::healthy();
    mac.handover_cuts_provider = true;
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert_eq!(steps(&lines), super::super::tests::ALL);
    let calls = |run: &str| -> Vec<&str> {
        mac.provider_calls
            .iter()
            .filter(|(_, of)| of == run)
            .map(|(method, _)| method.as_str())
            .collect()
    };
    assert_eq!(
        calls("js.tierstore-mac-check-2"),
        ["Prepare", "Prepare", "Mount", "Release"]
    );
    assert_eq!(
        calls("js.tierstore-mac-check-3"),
        ["Prepare", "Mount", "Release", "Release"]
    );
    for n in 4..3 + LOAD_TREES {
        assert_eq!(
            calls(&format!("js.tierstore-mac-check-{n}")),
            ["Prepare", "Mount", "Release"]
        );
    }
}

/// Asserts that the config update under load fails a node not ready after the hand-over (the
/// upstream made slow for the step and set back before that look), and a Release not answered
/// within the minute the agent asks it again.
#[test]
fn the_config_update_under_load_fails_a_node_that_is_not_ready_after_it() {
    let mut mac = Model::healthy();
    // The GETs of `/readyz` before the step's own: the start's and the two serves'.
    mac.readyz = Some((503, "draining\n".to_owned()));
    mac.readyz_good = 3;
    assert_eq!(
        failed(&mut mac),
        "FAIL config update under load: /readyz answered 503 draining after the hand-over under load, with the mount in place"
    );
    assert_eq!(
        mac.upstream_delays,
        [Duration::from_millis(250), Duration::ZERO]
    );

    let mut mac = Model::healthy();
    // The Releases of the two serves'.
    mac.releases_good = 2;
    mac.release_fails = true;
    assert_eq!(
        failed(&mut mac),
        "FAIL config update under load: the Release of js.tierstore-mac-check-3 did not succeed within 60s: not now (no answer within 5s)"
    );
}

/// Asserts that the mount taken away is taken away again when tierstore mounted again before
/// its directory was set aside, and that after three tries the check gives up, naming `mv`'s
/// refusal, with nothing to put back.
#[test]
fn a_mount_point_that_tierstore_mounts_again_is_tried_again() {
    let mut mac = Model::healthy();
    mac.eager_remounts = 2;
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    // Three of the mount taken away, one of the other file system, one of the mount taken away
    // with the descriptors held.
    assert_eq!(mac.ran_of("/sbin/umount").len(), 5);
    assert_eq!(mac.ran_of("/bin/mv").len(), 4);

    let mut mac = Model::healthy();
    mac.eager_remounts = 10;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL mount taken away: {POINT} could not be set aside in 3 tries: /bin/mv {POINT} {POINT}.away exited Some(1): mv: rename {POINT} to {POINT}.away: Resource busy"
        )
    );
    assert_eq!(mac.ran_of("/bin/mv").len(), 3);
    assert_eq!(mac.ran_of("/bin/rm"), Vec::<String>::new());
}

/// Asserts that a mount point whose place cannot be held by a file fails the step, and that the
/// directory set aside is put back after the failure.
#[test]
fn a_mount_point_that_cannot_be_held_is_put_back() {
    let mut mac = Model::healthy();
    mac.unwritable = Some(PathBuf::from(POINT));
    assert_eq!(
        failed(&mut mac),
        format!("FAIL mount taken away: {POINT}: Permission denied")
    );
    assert_eq!(
        mac.ran_of("/bin/mv"),
        [
            format!("/bin/mv {POINT} {POINT}.away"),
            format!("/bin/mv {POINT}.away {POINT}")
        ]
    );
}

/// Asserts that a node that answers `/readyz` 200 again while its mount point is still held fails
/// the step at that look, naming what it had answered before.
#[test]
fn a_node_ready_again_while_its_mount_point_is_held_fails() {
    let mut mac = Model::healthy();
    mac.ready_after_failed_mount = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL mount taken away: /readyz answered 200 ready read-only at look 5 of 12 with {POINT} held, after it had answered 503 {}",
            Model::held_reason()
        )
    );
}

/// Asserts that a mount point that cannot be put back fails the step naming the command, that
/// readers that read nothing after the mount came back fail at the bound, that the Release of
/// the readers' source is checked, and that a mount that does not come back fails at the bound,
/// naming a `/readyz` 200 without it.
#[test]
fn the_mount_taken_away_fails_what_does_not_come_back() {
    let mut mac = Model::healthy();
    mac.fail("/bin/rm", "rm: busy");
    assert_eq!(
        failed(&mut mac),
        format!("FAIL mount taken away: /bin/rm {POINT} exited Some(1): rm: busy")
    );

    let mut mac = Model::healthy();
    mac.readers_stall_from = Some(1);
    assert_eq!(
        failed(&mut mac),
        "FAIL mount taken away: the readers did not read the tree whole again within 120s of the mount's return: [0, 0] passes, [0, 0] whole since the last that failed; first failure: none"
    );

    let mut mac = Model::healthy();
    // The Releases of the three serves' and of the twenty trees under load.
    mac.releases_good = 23;
    mac.release_fails = true;
    assert_eq!(
        failed(&mut mac),
        "FAIL mount taken away: the Release of js.tierstore-mac-check-24 did not succeed within 60s: not now (no answer within 5s)"
    );

    let mut mac = Model::healthy();
    mac.away_for_good = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL mount taken away: tierstore's mount was not at {POINT} with /readyz 200 within 180s: nothing is mounted there, /readyz 200 ready read-only; /readyz answered 200 while it was not"
        )
    );
}

/// The first line of the check that fails `step` with `/readyz` answering `answer` from some GET
/// on, and that line's text after the step's name is `then`.
fn readyz_from_a_get_fails(step: &str, answer: &str, then: &str) -> String {
    let line = format!("FAIL {step}: {then}");
    (0..10_000)
        .map(|good| {
            let mut mac = Model::healthy();
            mac.readyz = Some((503, format!("{answer}\n")));
            mac.readyz_good = good;
            failed(&mut mac)
        })
        .find(|failed| *failed == line)
        .unwrap_or_else(|| panic!("no GET from which /readyz answers {answer} fails with {line}"))
}

/// Asserts that a 503 whose reason is not that the mount is gone, from the umount on, fails the
/// mount taken away at its bound; and that a 503 that is neither reason the start whose mount
/// cannot be made may give, from its second look on, fails that step at that look.
#[test]
fn a_503_with_another_reason_fails_the_step() {
    let then = format!(
        "/readyz answered 503 not ready: starting for 60s while nothing was mounted at {POINT}"
    );
    readyz_from_a_get_fails("mount taken away", "not ready: starting", &then);
    let cut = "not mounted: /private/var/empty (cut";
    let then = format!(
        "/readyz answered 503 {cut} at look 2 of 180, not 503 not mounted: /private/var/empty (<why>)"
    );
    readyz_from_a_get_fails("a start whose mount cannot be made", cut, &then);
}

/// Asserts that the start whose mount cannot be made fails, each with its exact line, for a node
/// that ends while it runs (the restart of 0.3.226 under launchd), one that answers `/readyz` 200,
/// one whose first 503 gives no why or a why cut short, and one that mounted at root's directory (which is then
/// unmounted).
#[test]
fn the_start_whose_mount_cannot_be_made_fails_naming_what() {
    let mut mac = Model::healthy();
    mac.unmountable_dies_after = Some(30);
    assert_eq!(
        failed(&mut mac),
        "FAIL a start whose mount cannot be made: the node exited 1 at look 31 of 180, its mount not made"
    );
    assert_eq!(mac.signals, [Signal::Usr2, Signal::Usr2, Signal::Term]);

    let gone = "not 503 not mounted: /private/var/empty (<why>)";
    let mut mac = Model::healthy();
    mac.unmountable_ready = true;
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL a start whose mount cannot be made: /readyz answered 200 ready read-only at look 1 of 180, {gone}"
        )
    );
    assert_eq!(
        mac.signals,
        [Signal::Usr2, Signal::Usr2, Signal::Term, Signal::Term]
    );

    let mut mac = Model::healthy();
    mac.unmountable_said = Some("not mounted: /private/var/empty".to_owned());
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL a start whose mount cannot be made: /readyz answered 503 not mounted: /private/var/empty at look 1 of 180, {gone}"
        )
    );

    let mut mac = Model::healthy();
    mac.unmountable_said = Some("not mounted: /private/var/empty (it was cut".to_owned());
    assert_eq!(
        failed(&mut mac),
        format!(
            "FAIL a start whose mount cannot be made: /readyz answered 503 not mounted: /private/var/empty (it was cut at look 1 of 180, {gone}"
        )
    );

    let mut mac = Model::healthy();
    mac.empty_mounted = true;
    assert_eq!(
        failed(&mut mac),
        "FAIL a start whose mount cannot be made: tierstore mounted at /private/var/empty, which the job's account may not: tierstore's mount"
    );
    assert_eq!(
        mac.ran_of("/sbin/umount").last(),
        Some(&"/sbin/umount -f /private/var/empty".to_owned())
    );
}

/// Asserts that a node that ends by itself during the steps of the mount's life fails the step,
/// naming how it ended: in the hand-over under load and while the mount point is held.
#[test]
fn a_node_that_ends_in_the_mounts_life_fails_the_step() {
    let ends_in = |step: &str| {
        (0..10_000)
            .map(|after| {
                let mut mac = Model::healthy();
                mac.dies = Some(Exit::Code(3));
                mac.dies_after = after;
                failed(&mut mac)
            })
            .find(|line| line.starts_with(&format!("FAIL {step}:")))
            .unwrap()
    };
    assert_eq!(
        ends_in("config update under load"),
        "FAIL config update under load: the node exited 3 after SIGUSR2, the hand-over to the new file"
    );
    assert_eq!(
        ends_in("mount taken away"),
        "FAIL mount taken away: the node exited 3"
    );
}

/// Asserts that readers read again since a count only when each ended the passes asked since it
/// and its last pass was whole, and that no readers never read again.
#[test]
fn readers_read_again_only_when_each_did() {
    let reads = |passes: &[u64], clean: &[u64]| Reads {
        passes: passes.to_vec(),
        clean: clean.to_vec(),
        ..Reads::default()
    };
    let before = reads(&[3, 5], &[3, 5]);
    assert!(reads(&[5, 7], &[1, 7]).again_since(&before, 2));
    assert!(!reads(&[5, 6], &[2, 6]).again_since(&before, 2));
    assert!(!reads(&[5, 7], &[0, 7]).again_since(&before, 2));
    assert!(!reads(&[5, 7], &[1]).again_since(&before, 2));
    // A count taken before the readers started is no count.
    assert!(reads(&[2, 2], &[2, 2]).again_since(&Reads::default(), 2));
    assert!(!Reads::default().again_since(&Reads::default(), 2));
    assert_eq!(reads(&[2, 7], &[2, 0]).total(), 9);
}

/// Asserts that the start whose mount cannot be made passes when the watch's looks give the reason
/// without its why at every other look, as a look does for as long as its try of the mount takes,
/// and that the line names the reason with its why.
#[test]
fn the_reason_without_its_why_while_the_watch_tries_the_mount_passes() {
    let mut mac = Model::healthy();
    mac.unmountable_watch_bare = true;
    let (passed, lines) = checked(&mut mac);
    assert!(passed, "{lines:#?}");
    assert_eq!(
        lines.last().unwrap(),
        &format!(
            "PASS a start whose mount cannot be made: {}; pid {} ran through 180 looks, at each /readyz 503 {}, or without the why while a look of the watch tried the mount; the node exited 0 after 0s; nothing is mounted at /private/var/empty",
            START_LINE,
            PID,
            Model::unmountable_reason()
        )
    );
}

/// Asserts that a PUT of the trees of the config update under load that the upstream refuses
/// fails the step, naming the object.
#[test]
fn a_load_tree_the_upstream_refuses_fails_the_step() {
    let mut mac = Model::healthy();
    mac.put_fails = true;
    mac.puts_good = Tree::new("mac-check", TREE_FILES, TREE_FILE_BYTES)
        .unwrap()
        .objects()
        .len();
    let (key, _) = load_tree(0).unwrap().objects()[0].clone();
    assert_eq!(
        failed(&mut mac),
        format!("FAIL config update under load: PUT /build-cas/{key} to the upstream answered 500")
    );
}
