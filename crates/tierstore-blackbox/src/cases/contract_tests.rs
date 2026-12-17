//! The cases of the mount provider's contract against the model of a node (`model.rs`): each
//! passes against a healthy node, saying what it saw, and fails, saying what failed, against a
//! node that does what a release of the farm's incidents did.

use std::path::Path;

use super::model::{Dead, MOUNTPOINT, Model, unavailable};
use super::node_file::{CHECK_AGENT, CHECK_RUN};
use super::*;
use crate::rig::Switch;
use crate::tree::UpdateCheck;

async fn against(case: Case, model: &mut Model) -> Outcome {
    run(case, model, &Params::defaults()).await
}

fn refusal(code: Code, message: &str) -> Refusal {
    Refusal {
        code,
        message: message.to_owned(),
    }
}

/// The directory the model's Mount of the source `n` of `case` answers, as documented.
fn dir(case: &str, n: usize) -> String {
    documented(Path::new(MOUNTPOINT), &source_of(case, n))
        .display()
        .to_string()
}

/// Asserts the documented path of a source: its agent and run in lowercase hex of their bytes,
/// its index in decimal, and `a<attempt>` between them for a source that names its attempt.
#[test]
fn the_documented_path_of_a_source() {
    let at = Path::new("/m");
    assert_eq!(
        documented(at, &source("ab", "js.x", 3)),
        Path::new("/m/mount-provider/6162/6a732e78/3")
    );
    let attempt = Source {
        attempt: 12,
        ..source("ab", "js.x", 0)
    };
    assert_eq!(
        documented(at, &attempt),
        Path::new("/m/mount-provider/6162/6a732e78/a12/0")
    );
}

/// Asserts what each contract case saw of a healthy node: the update check's trees and the
/// three trees of jobs read; both sources at their documented paths with a job that saw them as
/// its own; the whole burst served after the Releases of the held mounts; the held mounts read
/// and the sources served again after a restart and a crash.
#[tokio::test]
async fn the_contract_cases_pass_against_a_healthy_node() {
    let out = against(Case::NodeFile, &mut Model::healthy()).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert_eq!(
        out.notes[..4],
        [
            "the update check's trees read as theirs, and the cold store had no request for their 5 keys",
            "the tree with its sidecar read byte-exact",
            "the tree with its list alone read byte-exact",
            "the tree large read byte-exact",
        ]
    );

    let out = against(Case::Presentation, &mut Model::healthy()).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert_eq!(
        out.notes[..2],
        [
            "attempt 0: the documented path, and a job of 1000:1000 saw its tree and put directory as its own and committed cas/b/blackbox/n0/out",
            "attempt 2: the documented path, and a job of 1000:1000 saw its tree and put directory as its own and committed cas/b/blackbox/n1/out",
        ]
    );

    let out = against(Case::ReleaseBurst, &mut Model::healthy()).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert_eq!(
        out.notes[..2],
        [
            "1024 mounts held open by a file each",
            "64 of 64 sources of the burst got their trees after the Releases of 1024 held mounts",
        ]
    );

    let mut model = Model::healthy();
    let out = against(Case::RestartHeld, &mut model).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert_eq!(
        out.notes[..2],
        [
            "restart: the model ran restart",
            "crash: the model ran crash"
        ]
    );
    assert!(model.calls.contains(&"switch crash".to_owned()));
}

/// Catches a node that refuses a tree written with its list alone, no L2 sidecar beside it:
/// the job's tree fails the case with the refusal, the others still read.
#[tokio::test]
async fn node_file_fails_a_node_that_refuses_a_tree_without_its_sidecar() {
    let mut model = Model::healthy();
    model.list_only_answer = Some(refusal(
        Code::FailedPrecondition,
        "no L2 sidecar at cas/l2/x",
    ));
    let out = against(Case::NodeFile, &mut model).await;
    assert_eq!(
        out.failures,
        ["the tree with its list alone: Mount: FailedPrecondition: no L2 sidecar at cas/l2/x"]
    );
}

/// Catches a node that reads the update check's trees from its cold store: each key the
/// node asked of the cold store fails the case, by name, and the trees themselves still read.
#[tokio::test]
async fn node_file_fails_a_node_that_asks_the_cold_store_for_the_update_check() {
    let mut model = Model::healthy();
    model.check_reads_upstream = true;
    let out = against(Case::NodeFile, &mut model).await;
    let mut want: Vec<String> = [UpdateCheck::WithSidecar, UpdateCheck::WithoutSidecar]
        .into_iter()
        .map(|which| {
            let tree = Tree::update_check(which).unwrap();
            format!(
                "the cold store had 1 request(s) for {}, a key of the update check that the node serves itself",
                tree.key()
            )
        })
        .collect();
    want.sort();
    let mut failed = out.failures.clone();
    failed.sort();
    assert_eq!(failed, want);
}

/// Catches an update check the node does not serve: a Mount of its tree refused, and a Release
/// refused, each naming the check's tree.
#[tokio::test]
async fn node_file_fails_an_update_check_that_is_not_served() {
    let mut model = Model::healthy();
    model
        .next
        .push_back(("mount", CHECK_RUN, refusal(Code::InvalidArgument, "no")));
    model
        .next
        .push_back(("release", CHECK_RUN, unavailable("later")));
    let out = against(Case::NodeFile, &mut model).await;
    assert_eq!(
        out.failures,
        [
            "the update check's tree with its sidecar: Mount: InvalidArgument: no",
            "the Release of the update check's tree with its sidecar: Unavailable: later",
            "1 placements left 60s after the last Release",
        ]
    );
    assert_eq!(model.calls[0], format!("Prepare {CHECK_RUN}"));
    assert_eq!(CHECK_AGENT, "tierstore-verify");
}

/// Catches a release that answers another path than the documented one: each source fails
/// naming the path it got and the one documented, and no job runs in it.
#[tokio::test]
async fn presentation_fails_a_mount_at_another_path() {
    let mut model = Model::healthy();
    model.shape_wrong = true;
    let out = against(Case::Presentation, &mut model).await;
    assert_eq!(
        out.failures,
        [
            format!(
                "the Mount of js.presentation-0 (attempt 0) answered /n/fs/js.presentation-0, not the documented {}",
                dir("presentation", 0)
            ),
            format!(
                "the Mount of js.presentation-1 (attempt 2) answered /n/fs/js.presentation-1, not the documented {}",
                documented(
                    Path::new(MOUNTPOINT),
                    &Source {
                        attempt: 2,
                        ..source_of("presentation", 1)
                    }
                )
                .display()
            ),
        ]
    );
}

/// Catches a release that presents the tree and the put directory as another owner's: the
/// job sees both as root's, and the case names each with what it should be.
#[tokio::test]
async fn presentation_fails_a_tree_and_put_directory_of_another_owner() {
    let mut model = Model::healthy();
    model.owner = (0, 0);
    let out = against(Case::Presentation, &mut model).await;
    assert_eq!(
        out.failures[..2],
        [
            "js.presentation-0 (attempt 0): the job saw its tree's directory as a directory of 0:0 mode 0755, not a directory of 1000:1000 mode 0755",
            "js.presentation-0 (attempt 0): the job saw its put directory as a directory of 0:0 mode 0700, not a directory of 1000:1000 mode 0700",
        ]
    );
    assert_eq!(out.failures.len(), 4, "{:?}", out.failures);
}

/// Catches a put directory another user may enter, a tree's directory of another mode, and a
/// commit that fails.
#[tokio::test]
async fn presentation_fails_each_way_the_job_cannot_use_the_mount() {
    let mut model = Model::healthy();
    model.put_mode = 0o755;
    model.tree_mode = 0o700;
    model.commit_fails = Some("the rename: EPERM".to_owned());
    let out = against(Case::Presentation, &mut model).await;
    assert_eq!(
        out.failures[..3],
        [
            "js.presentation-0 (attempt 0): the job saw its tree's directory as a directory of 1000:1000 mode 0700, not a directory of 1000:1000 mode 0755",
            "js.presentation-0 (attempt 0): the job saw its put directory as a directory of 1000:1000 mode 0755, not a directory of 1000:1000 mode 0700",
            "js.presentation-0 (attempt 0): the job's commit: the rename: EPERM",
        ]
    );
}

/// Asserts how what a job saw is judged: a job that ran as other ids than a farm job's, a
/// directory it could not look at, a read that failed, and a commit that reached no cold store.
#[test]
fn what_a_job_saw_is_judged_line_by_line() {
    use crate::job::{Seen, Stat};
    let seen = Seen {
        ids: (5, 6),
        tree: Err("gone".to_owned()),
        read: Err("EIO".to_owned()),
        put: Ok(Stat {
            uid: 5,
            gid: 6,
            mode: 0o700,
            dir: true,
        }),
        commit: Ok(()),
    };
    assert_eq!(
        presentation::judge(&seen),
        [
            "the stand-in job ran as 5:6, not as 1000:1000 of a farm job's container",
            "the job could not look at its tree's directory: gone",
            "the job's read of its tree: EIO",
        ]
    );
}

/// Catches a commit that never reaches the cold store, and a job the rig cannot run.
#[tokio::test]
async fn presentation_fails_a_commit_that_reaches_no_cold_store() {
    let mut model = Model::healthy();
    model.commit_unsent = true;
    let out = against(Case::Presentation, &mut model).await;
    assert_eq!(
        out.failures,
        [
            format!(
                "js.presentation-0 (attempt 0): the job's commit of {MOUNTPOINT}/put/cas/b/blackbox/n0/out never reached the cold store as cas/b/blackbox/n0/out"
            ),
            format!(
                "js.presentation-1 (attempt 2): the job's commit of {MOUNTPOINT}/put/cas/b/blackbox/n1/out never reached the cold store as cas/b/blackbox/n1/out"
            ),
        ]
    );

    let mut model = Model::healthy();
    model.rig_fails = Some("job");
    let out = against(Case::Presentation, &mut model).await;
    assert_eq!(out.failures, ["the rig: job failed"]);

    let mut model = Model::healthy();
    model.rig_fails = Some("requests_of");
    let out = against(Case::Presentation, &mut model).await;
    assert_eq!(out.failures, ["the rig: requests_of failed"]);

    let mut model = Model::healthy();
    model.next.push_back((
        "mount",
        "js.presentation-0",
        refusal(Code::InvalidArgument, "no"),
    ));
    let out = against(Case::Presentation, &mut model).await;
    assert_eq!(
        out.failures,
        ["js.presentation-0 (attempt 0): Mount: InvalidArgument: no"]
    );
}

/// Catches a node whose held trees keep their places after their Releases: no source of
/// the burst gets its tree, the first is named, and the count says how many did.
#[tokio::test]
async fn release_burst_fails_a_node_that_keeps_the_places_of_held_mounts() {
    let mut model = Model::healthy();
    model.release_keeps_held = true;
    let out = against(Case::ReleaseBurst, &mut model).await;
    assert_eq!(
        out.failures,
        [
            "the first that did not, js.burst-0: Mount: Unavailable: no tree by the agent's deadline; the last answer: the tree was not made: too many placements: placements: budget 1024, held 1024 (1024 in use), needed 1: every item that holds it is in use",
            "0 of 64 sources of the burst got their trees after the Releases of 1024 held mounts",
        ]
    );

    // Only a held tree keeps its place: cycles that hold nothing pass on the same node.
    let mut model = Model::healthy();
    model.release_keeps_held = true;
    let out = against(Case::Cycles, &mut model).await;
    assert!(out.passed(), "{:?}", out.failures);
}

/// Asserts that the model's held files fail to read while its mount is dead, as files held
/// through a mount that a force left dead do, and read again once it is back.
#[tokio::test]
async fn a_held_file_does_not_read_while_the_mount_is_dead() {
    let mut model = Model::healthy();
    model.force_dead = Some(Dead {
        ready: 503,
        lasts: Some(Duration::from_secs(5)),
    });
    let tree = Tree::new("dead", 1, 8).unwrap();
    let at = Path::new(MOUNTPOINT).join("held");
    model.hold(&at, &tree).unwrap();
    model.switch(Switch::Force).await.unwrap();
    assert_eq!(
        model.read_held().await,
        [format!(
            "the held {}/f0: Transport endpoint is not connected (os error 107)",
            at.display()
        )]
    );
    model.pause(Duration::from_secs(5)).await;
    assert!(model.read_held().await.is_empty());
}

/// Catches a mount that cannot be held, and a Release of a held mount that is refused.
#[tokio::test]
async fn release_burst_fails_a_mount_it_cannot_hold_or_release() {
    let mut model = Model::healthy();
    model
        .next
        .push_back(("mount", "js.held-3", refusal(Code::InvalidArgument, "no")));
    let out = against(Case::ReleaseBurst, &mut model).await;
    assert_eq!(
        out.failures,
        ["held source 4 of 1024: Mount: InvalidArgument: no"]
    );
    assert!(
        out.notes[0].starts_with("no placement left"),
        "{:?}",
        out.notes
    );

    let mut model = Model::healthy();
    model.rig_fails = Some("hold");
    let out = against(Case::ReleaseBurst, &mut model).await;
    assert_eq!(out.failures, ["held source 1 of 1024: hold failed"]);

    let mut model = Model::healthy();
    model
        .next
        .push_back(("release", "js.held-0", unavailable("later")));
    let out = against(Case::ReleaseBurst, &mut model).await;
    assert_eq!(
        out.failures[0],
        "the Release of held js.held-0: Unavailable: later"
    );
}

/// Catches a restart that cuts the mounts held across it, and a Prepare of a held source refused
/// after the restart: each held file and each source asked again fails, naming the switch.
#[tokio::test]
async fn restart_held_fails_a_restart_that_loses_the_held_mounts() {
    let mut model = Model::healthy();
    model.switch_cuts_held = true;
    let out = against(Case::RestartHeld, &mut model).await;
    assert_eq!(
        out.failures[0],
        format!(
            "after the restart: the held {}/f0: Transport endpoint is not connected (os error 107)",
            dir("restart-held", 0)
        )
    );
    assert_eq!(out.failures.len(), 8, "{:?}", out.failures);

    let mut model = Model::healthy();
    model.reprepare_answer = Some(refusal(Code::FailedPrecondition, "the source exists"));
    let out = against(Case::RestartHeld, &mut model).await;
    assert_eq!(
        out.failures[0],
        "js.restart-held-0 asked again after the restart: Prepare: FailedPrecondition: the source exists"
    );
    assert_eq!(out.failures.len(), 8, "{:?}", out.failures);
}

/// Catches a source that cannot be had before the restart, and a switch the rig cannot make.
#[tokio::test]
async fn restart_held_fails_a_source_it_cannot_hold() {
    let mut model = Model::healthy();
    model.next.push_back((
        "mount",
        "js.restart-held-1",
        refusal(Code::InvalidArgument, "no"),
    ));
    let out = against(Case::RestartHeld, &mut model).await;
    assert_eq!(
        out.failures,
        ["js.restart-held-1 before the restart: Mount: InvalidArgument: no"]
    );

    let mut model = Model::healthy();
    model.rig_fails = Some("switch");
    let out = against(Case::RestartHeld, &mut model).await;
    assert_eq!(out.failures, ["the rig: switch failed"]);
}

/// The failure of `restart_held` or `release_burst` when the node's holds name the runs `missing`
/// of no placed source of `kept`, or those of `left` of the ended ones, after the step `at`.
fn holds_failure(at: &str, kept: usize, missing: &[&str], left: &[&str]) -> String {
    format!(
        "{at}: within 60s the node held the trees of {} of {kept} sources it places, not \
         {missing:?}, and still held those of {left:?}, which had ended (0 holders omitted from \
         the list)",
        kept - missing.len()
    )
}

/// Catches a node that rebuilds no hold from its placements at a restart (the holds of a placed
/// tree come back only with its next Mount): after the restart and after the crash, before any
/// read or Mount, the case names every held source whose tree is not held, and nothing else
/// fails.
#[tokio::test]
async fn restart_held_fails_a_restart_that_forgets_the_holds_of_the_placed_trees() {
    let mut model = Model::healthy();
    model.restart_forgets_holds = true;
    let out = against(Case::RestartHeld, &mut model).await;
    let runs = [0, 1, 2, 3].map(|n| source_of("restart-held", n).run);
    let runs: Vec<&str> = runs.iter().map(String::as_str).collect();
    assert_eq!(
        out.failures,
        [
            holds_failure("after the restart, before any read or Mount", 4, &runs, &[]),
            holds_failure("after the crash, before any read or Mount", 4, &runs, &[]),
        ]
    );
}

/// Catches a node whose Release or Sweep leaves the holds of its sources: the source released
/// before the restart is still held after its Release and after the restart and the crash, and
/// the run a Sweep omits is still held after it; nothing else fails.
#[tokio::test]
async fn restart_held_fails_a_release_or_a_sweep_that_leaves_the_holds() {
    let mut model = Model::healthy();
    model.release_keeps_holds = true;
    let out = against(Case::RestartHeld, &mut model).await;
    let released = source_of("restart-held", 4).run;
    let first = source_of("restart-held", 0).run;
    assert_eq!(
        out.failures,
        [
            holds_failure(
                &format!("after the Release of {released}"),
                4,
                &[],
                &[&released]
            ),
            holds_failure(
                "after the restart, before any read or Mount",
                4,
                &[],
                &[&released]
            ),
            holds_failure(
                "after the crash, before any read or Mount",
                4,
                &[],
                &[&released]
            ),
            holds_failure(
                &format!("after a Sweep that omits {first}"),
                3,
                &[],
                &[&first]
            ),
        ]
    );
    assert!(model.calls.contains(&format!(
        "Sweep {AGENT} keep js.restart-held-1,js.restart-held-2,js.restart-held-3"
    )));
}

/// Catches a Sweep refused, which leaves the omitted run held, and a node whose holds cannot be
/// read: each fails the case, by name.
#[tokio::test]
async fn restart_held_fails_a_sweep_refused_and_holds_it_cannot_read() {
    let mut model = Model::healthy();
    model.next.push_back(("sweep", "", unavailable("later")));
    let out = against(Case::RestartHeld, &mut model).await;
    assert_eq!(
        out.failures,
        [
            "a Sweep that omits js.restart-held-0: Unavailable: later".to_owned(),
            holds_failure(
                "after a Sweep that omits js.restart-held-0",
                3,
                &[],
                &["js.restart-held-0"]
            ),
            "1 placements left 60s after the last Release".to_owned(),
        ]
    );

    let mut model = Model::healthy();
    model.rig_fails = Some("holders");
    let out = against(Case::RestartHeld, &mut model).await;
    assert_eq!(out.failures, ["the rig: holders failed"]);
}

/// Catches a source the case releases that cannot be had, and a Release of it refused, which the
/// Sweep then releases with the run it omits: each fails the case, by name. With no held source
/// the case sweeps nothing and passes.
#[tokio::test]
async fn restart_held_fails_a_released_source_it_cannot_have_or_release() {
    let released = source_of("restart-held", 4).run;
    let mut model = Model::healthy();
    model.next.push_back((
        "prepare",
        "js.restart-held-4",
        refusal(Code::InvalidArgument, "no"),
    ));
    let out = against(Case::RestartHeld, &mut model).await;
    assert_eq!(
        out.failures,
        [
            format!("{released} before the restart: Prepare: InvalidArgument: no"),
            holds_failure("before the restart", 5, &[&released], &[]),
        ]
    );

    let mut model = Model::healthy();
    model
        .next
        .push_back(("release", "js.restart-held-4", unavailable("later")));
    let out = against(Case::RestartHeld, &mut model).await;
    let after = |at: &str| holds_failure(at, 4, &[], &[&released]);
    assert_eq!(
        out.failures,
        [
            format!("the Release of {released}: Unavailable: later"),
            after(&format!("after the Release of {released}")),
            after("after the restart, before any read or Mount"),
            after("after the crash, before any read or Mount"),
            "a Sweep that omits js.restart-held-0 released 2 sources, not 1".to_owned(),
        ]
    );

    let mut model = Model::healthy();
    let none = Params {
        held_sources: 0,
        ..Params::defaults()
    };
    let out = run(Case::RestartHeld, &mut model, &none).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert!(!model.calls.iter().any(|call| call.starts_with("Sweep")));
}

/// Catches a node whose Releases leave the holds of the trees of held mounts: the burst is still
/// served (the places are freed), and the case names the sources still held.
#[tokio::test]
async fn release_burst_fails_a_node_whose_releases_leave_the_holds() {
    let mut model = Model::healthy();
    model.release_keeps_holds = true;
    let out = against(Case::ReleaseBurst, &mut model).await;
    let left: Vec<String> = (0..1024).map(|n| source_of("held", n).run).collect();
    let left: Vec<&str> = left.iter().map(String::as_str).collect();
    assert_eq!(
        out.failures,
        [holds_failure(
            "after the Releases of 1024 held mounts, their files still open",
            0,
            &[],
            &left
        )]
    );
}

/// Catches a release that does not show the bounded gauges or their limits: T3 cannot hold it to
/// them, and says which it does not show, once each, by name.
#[tokio::test]
async fn t3_fails_a_node_that_does_not_show_its_bounds() {
    let mut model = Model::healthy();
    model.gauges_unshown = true;
    let out = against(Case::Stall, &mut model).await;
    assert_eq!(
        out.failures,
        [
            "under the stall: tierstore_blocking_threads not shown",
            "under the stall: tierstore_resource_held{resource=\"sources\"} not shown",
            "tierstore_resource_held{resource=\"sources\"} not shown",
            "after the Releases: tierstore_resource_held{resource=\"sources\"} not shown",
            "after the Releases: tierstore_blocking_threads not shown",
        ]
    );
}

/// Catches a node that holds its sources after their Releases: the sources gauge is not 0.
#[tokio::test]
async fn t3_fails_a_node_that_keeps_its_sources_after_the_releases() {
    let mut model = Model::healthy();
    model.release_keeps_place = true;
    let out = against(Case::Stall, &mut model).await;
    let failure =
        "tierstore_resource_held{resource=\"sources\"} 1024 once every source was released";
    assert!(
        out.failures.contains(&failure.to_owned()),
        "{:?}",
        out.failures
    );
}
