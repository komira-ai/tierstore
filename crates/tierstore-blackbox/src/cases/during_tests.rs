//! The four cases of the mount during an update against the model of a node and of its load
//! (`during_model.rs`): each passes against a node that answers every call within the bound
//! through every switch, and fails, saying what failed, against a node with the defect it is the
//! test of: calls held from `ack` to `bye` (the quiesce with nobody reading the mount), an error
//! in that span, a read lost with the killed old instance, requests left waiting, a dead mount
//! after a force, other bytes from a handle opened before, and logs without the marks.

use std::time::Duration;

use objstore_s3::s3::fake::Serving;

use super::during_model::ENOTCONN;
use super::model::{Model, unavailable};
use super::*;
use crate::during::Plan;
use crate::during::judge::EIO;

/// The numbers of the tests: few and small trees, and one lane of each kind.
fn small() -> Params {
    Params {
        load_trees: 2,
        load_files: 64,
        handover_trees: 4,
        load_lanes: 9,
        cold_files: 8,
        ..Params::defaults()
    }
}

async fn run_small(case: Case, model: &mut Model) -> Outcome {
    run(case, model, &small()).await
}

fn has(out: &Outcome, failure: &str) -> bool {
    out.failures.iter().any(|f| f == failure)
}

fn starts(out: &Outcome, prefix: &str) -> bool {
    out.failures.iter().any(|f| f.starts_with(prefix))
}

/// Asserts that each of the four cases passes against a healthy node, with what it saw noted:
/// the trees, each window from ack to bye and the calls made in it, no request left waiting after
/// each switch, and the load in a line.
#[tokio::test]
async fn every_fuse_case_passes_against_a_healthy_node() {
    for case in [
        Case::FuseHandOver,
        Case::FuseStalled,
        Case::FuseLostReply,
        Case::FuseWays,
    ] {
        let mut model = Model::healthy();
        let out = run_small(case, &mut model).await;
        assert!(out.passed(), "{}: {:?}", case.name(), out.failures);
        assert_eq!(
            out.notes[0],
            "2 trees of 64 files held, 4 trees of one file read before the load, 9 lanes",
            "{}",
            case.name()
        );
        let summary = out.notes.iter().find(|n| n.contains("call(s) of the load"));
        assert!(summary.is_some(), "{}: {:?}", case.name(), out.notes);
    }
    let out = run_small(Case::FuseHandOver, &mut Model::healthy()).await;
    for n in 1..=3 {
        let waited = format!("hand-over {n}: no request of the mount waited 50ms after it");
        assert!(out.notes.contains(&waited), "{waited}: {:?}", out.notes);
    }
    let window = "hand-over 1: ack to bye 1.5s, 63 call(s) made in it, the longest answered in 10ms, 0 not answered";
    assert!(out.notes.contains(&window.to_owned()), "{:?}", out.notes);

    let mut model = Model::healthy();
    let ways = run_small(Case::FuseWays, &mut model).await;
    let switched: Vec<&str> = model
        .calls
        .iter()
        .filter_map(|call| call.strip_prefix("switch "))
        .collect();
    assert_eq!(
        switched,
        ["hand-over", "restart", "crash", "force", "force-one"]
    );
    for how in ["restart", "crash"] {
        let waited = format!("{how}: no request of the mount waited 0ns after it");
        assert!(ways.notes.contains(&waited), "{waited}: {:?}", ways.notes);
    }
    for how in ["force", "force-one"] {
        let overlapped = format!("{how}: 9 call(s) on the mount overlapped it, over 0ns");
        assert!(
            ways.notes.contains(&overlapped),
            "{overlapped}: {:?}",
            ways.notes
        );
    }

    // In fuse-stalled the count is taken once the upstream serves again, not after each hand-over,
    // through which the stalled reads stay parked.
    let stalled = run_small(Case::FuseStalled, &mut Model::healthy()).await;
    let waited = "the upstream's serving: no request of the mount waited 0ns after it";
    assert!(
        stalled.notes.contains(&waited.to_owned()),
        "{:?}",
        stalled.notes
    );
    assert!(
        !stalled
            .notes
            .iter()
            .any(|n| n.starts_with("hand-over 1: no request")),
        "{:?}",
        stalled.notes
    );

    let mut model = Model::healthy();
    let lost = run_small(Case::FuseLostReply, &mut model).await;
    assert!(model.calls.contains(&"kill".to_owned()));
    assert!(
        lost.notes
            .iter()
            .any(|n| n.starts_with("the hand-over whose old instance is killed: ack to the end ")),
        "{:?}",
        lost.notes
    );
}

/// Catches a node on which nobody reads the mount from the new instance's ack to the old one's
/// bye, so that a call made in that span is answered only after bye (main before the bounded
/// quiesce): every op fails the bound, and the first late call is named.
#[tokio::test]
async fn calls_held_from_ack_to_bye_fail_the_bound() {
    let mut model = Model::healthy();
    model.load.stuck = Some(Duration::from_secs(10));
    let out = run_small(Case::FuseHandOver, &mut model).await;
    assert!(
        has(
            &out,
            "36 stat of the root call(s) were answered past the bound of 5s; the first: lane 0, stat of the root-0, made at 5.75s during hand-over 1: success after 11.5s"
        ),
        "{:?}",
        out.failures
    );
    for op in ["lookup", "read", "listing", "read of a held handle"] {
        let prefix = format!("18 {op} call(s) were answered past the bound of 5s; the first:");
        assert!(starts(&out, &prefix), "{prefix}: {:?}", out.failures);
    }
}

/// Catches a node whose mount fails a call from ack to bye (an EIO of a quiesce, as a dead
/// reader gives): the calls fail with it, though they were answered in time.
#[tokio::test]
async fn an_error_from_ack_to_bye_fails() {
    let mut model = Model::healthy();
    model.load.errno = Some(EIO);
    let out = run_small(Case::FuseHandOver, &mut model).await;
    assert!(
        starts(
            &out,
            "36 stat of the root call(s) failed with Input/output error (os error 5); the first: lane 0"
        ),
        "{:?}",
        out.failures
    );
}

/// Catches a read parked in the old instance and lost with it when it is killed after the ack,
/// with no instance that has the kernel send it again: the read of the stalled tree made just
/// before the kill is never answered.
#[tokio::test]
async fn a_read_lost_with_the_killed_instance_fails() {
    let mut model = Model::healthy();
    model.load.lost = true;
    let out = run_small(Case::FuseLostReply, &mut model).await;
    assert!(
        starts(
            &out,
            "1 read of the stalled tree call(s) were not answered; the first: lane 8, read of the stalled tree-8, made at "
        ),
        "{:?}",
        out.failures
    );
    assert_eq!(out.failures.len(), 1, "{:?}", out.failures);
}

/// Catches requests left waiting in the kernel after a switch (a request the old instance read
/// and never answered): the count is still above 0 [`WAITING_WITHIN`] after bye.
#[tokio::test]
async fn requests_left_waiting_fail() {
    let mut model = Model::healthy();
    model.load.waiting = 2;
    let out = run_small(Case::FuseHandOver, &mut model).await;
    for n in 1..=3 {
        let left = format!(
            "hand-over {n}: 2 request(s) of the mount's connection still waited for an answer 5s after it"
        );
        assert!(has(&out, &left), "{left}: {:?}", out.failures);
    }

    // In fuse-stalled the stalled reads stay parked through the hand-overs, until the upstream
    // serves again: the count is taken then, with the same 5 s, and not after a hand-over.
    let mut model = Model::healthy();
    model.load.waiting = 2;
    let out = run_small(Case::FuseStalled, &mut model).await;
    let left = "the upstream's serving: 2 request(s) of the mount's connection still waited for an answer 5s after it";
    assert!(has(&out, left), "{:?}", out.failures);
    assert!(!starts(&out, "hand-over"), "{:?}", out.failures);

    let mut model = Model::healthy();
    model.load.gauge_fails = true;
    let out = run_small(Case::FuseWays, &mut model).await;
    let unread = "hand-over: the count of the waiting requests: /sys/fs/fuse/connections/41/waiting: No such file or directory (os error 2)";
    assert!(has(&out, unread), "{:?}", out.failures);
}

/// Catches logs without the marks of a hand-over: its window cannot be judged, and fails.
#[tokio::test]
async fn a_hand_over_without_its_marks_fails() {
    for case in [Case::FuseHandOver, Case::FuseStalled] {
        let mut model = Model::healthy();
        model.load.unmarked = true;
        let out = run_small(case, &mut model).await;
        for n in 1..=3 {
            for (whose, mark) in [("new", "ack"), ("old", "bye")] {
                let missing = format!(
                    "hand-over {n}: the {whose} instance's log has no {mark} within it, so its window cannot be judged"
                );
                assert!(has(&out, &missing), "{missing}: {:?}", out.failures);
            }
        }
        // `fuse-stalled` counts the waiting requests only once the upstream serves, not at the
        // end of a hand-over whose bye is not seen.
        assert!(
            !out.failures.iter().any(|f| f.contains("still waited")),
            "{}: {:?}",
            case.name(),
            out.failures
        );
    }
}

/// Catches a handle opened before the switches that reads other bytes after one, and a mount
/// dead after a force (ENOTCONN on every call made after it, a read of a held handle aside).
#[tokio::test]
async fn wrong_bytes_and_a_dead_mount_fail() {
    let mut model = Model::healthy();
    model.load.held_wrong = true;
    let out = run_small(Case::FuseHandOver, &mut model).await;
    let wrong = " read of a held handle call(s) were answered with what the tree does not have; the first: lane 7, read of a held handle-7, made at 0ns: bytes that are not the tree's after 10ms";
    assert!(
        out.failures.iter().any(|f| f.ends_with(wrong)),
        "{:?}",
        out.failures
    );

    let mut model = Model::healthy();
    model.load.dead_after_force = true;
    let out = run_small(Case::FuseWays, &mut model).await;
    let errno = std::io::Error::from_raw_os_error(ENOTCONN);
    let prefix = format!(" stat of the root call(s) failed with {errno}; the first: lane 0");
    assert!(
        out.failures.iter().any(|f| f.contains(&prefix)),
        "{:?}",
        out.failures
    );
    assert!(
        !out.failures
            .iter()
            .any(|f| f.contains("read of a held handle")),
        "{:?}",
        out.failures
    );
}

/// Catches a node that answers a read of the stalled tree EIO while its bytes may still come (a
/// hand-over that ends a parked read at `fs.fetch_timeout`, long before the node's parked-read
/// bound): in both cases that stall, the reads of the stalled tree fail with EIO, and nothing
/// else does.
#[tokio::test]
async fn a_stalled_read_answered_eio_before_the_parked_read_bound_fails() {
    for case in [Case::FuseStalled, Case::FuseLostReply] {
        let mut model = Model::healthy();
        model.load.cold_fails = true;
        let out = run_small(case, &mut model).await;
        let eio = " read of the stalled tree call(s) failed with Input/output error (os error 5); the first: lane 8, read of the stalled tree-8, made at ";
        assert!(
            out.failures.iter().any(|f| f.contains(eio)),
            "{}: {:?}",
            case.name(),
            out.failures
        );
        assert_eq!(out.failures.len(), 1, "{}: {:?}", case.name(), out.failures);
    }
}

/// Asserts what the cases say when the rig or the node cannot do a step: the load not started,
/// the kill refused, the stall that holds no read, a hand-over that ends before its ack or has
/// none in time, the upstream's answer refused, and a tree that cannot be made or placed.
#[tokio::test]
async fn a_step_that_cannot_be_done_is_said() {
    let mut model = Model::healthy();
    model.load.start_fails = Some("no handle".to_owned());
    let out = run_small(Case::FuseHandOver, &mut model).await;
    assert!(has(&out, "the rig: no handle"), "{:?}", out.failures);

    let mut model = Model::healthy();
    model.load.kill_fails = Some("no process".to_owned());
    let out = run_small(Case::FuseLostReply, &mut model).await;
    let label = "the hand-over whose old instance is killed";
    assert!(
        has(&out, &format!("{label}: the switch failed: no process")),
        "{:?}",
        out.failures
    );

    let mut model = Model::healthy();
    model.stall_unreached = true;
    let out = run_small(Case::FuseStalled, &mut model).await;
    assert!(
        has(
            &out,
            "the stall of the tree's pack held no read of the node within 120s"
        ),
        "{:?}",
        out.failures
    );

    let mut model = Model::healthy();
    model.load.unmarked = true;
    let out = run_small(Case::FuseLostReply, &mut model).await;
    assert!(
        has(
            &out,
            &format!(
                "{label}: the switch failed: the hand-over ended before the new instance's ack was seen in its log: the model ran hand-over"
            )
        ),
        "{:?}",
        out.failures
    );

    let mut model = Model::healthy();
    model.load.unmarked = true;
    model.handover_takes = Duration::from_secs(200);
    let out = run_small(Case::FuseLostReply, &mut model).await;
    assert!(
        has(
            &out,
            &format!("{label}: the switch failed: no ack in the new instance's log within 120s")
        ),
        "{:?}",
        out.failures
    );

    for case in [Case::FuseLostReply, Case::FuseHandOver, Case::FuseWays] {
        let mut model = Model::healthy();
        model.rig_fails = Some("switch");
        let out = run_small(case, &mut model).await;
        assert!(
            out.failures
                .iter()
                .any(|f| f.ends_with(": the switch failed: switch failed")),
            "{}: {:?}",
            case.name(),
            out.failures
        );
    }

    let mut model = Model::healthy();
    // The stall is armed before the load starts: its failure ends the case there, with no load
    // to stop and no stall to end.
    model.rig_fails = Some("serve_as");
    let out = run_small(Case::FuseStalled, &mut model).await;
    assert_eq!(out.failures, vec!["the rig: serve_as failed".to_owned()]);
    assert!(!model.calls.contains(&"load start".to_owned()));

    // The upstream that fails to serve again is said once where only the case's end serves it,
    // and once more where the killed hand-over's serve failed and the case's end tries again: the
    // stalled reads must not stay held while the load stops.
    for (case, times) in [(Case::FuseStalled, 1), (Case::FuseLostReply, 2)] {
        let mut model = Model::healthy();
        model.rig_fails = Some("serve_as all");
        let out = run_small(case, &mut model).await;
        let said = out.failures.iter().filter(|f| *f == "serve_as all failed");
        assert_eq!(said.count(), times, "{}: {:?}", case.name(), out.failures);
        assert!(
            !out.failures
                .iter()
                .any(|f| f.starts_with("the upstream's serving")),
            "{}: {:?}",
            case.name(),
            out.failures
        );
    }

    let p = Params {
        load_file_bytes: 0,
        ..small()
    };
    let out = run(Case::FuseHandOver, &mut Model::healthy(), &p).await;
    assert_eq!(
        out.failures,
        vec!["the rig: the tree fuse-load-0: a tree of 64 files of 0 bytes: 1 to 1000000 files of at least 8 bytes".to_owned()]
    );

    let refused = Refusal {
        code: Code::FailedPrecondition,
        message: "no".to_owned(),
    };
    for (run_of, said) in [
        (
            "js.fuse-held-0",
            "the rig: the held tree 0: Prepare: FailedPrecondition: no",
        ),
        (
            "js.fuse-many-0",
            "the rig: the tree 0 of one file: Prepare: FailedPrecondition: no",
        ),
        (
            "js.fuse-cold-0",
            "the rig: the stalled tree: Prepare: FailedPrecondition: no",
        ),
    ] {
        let mut model = Model::healthy();
        model.next.push_back(("prepare", run_of, refused.clone()));
        let out = run_small(Case::FuseStalled, &mut model).await;
        assert_eq!(out.failures, vec![said.to_owned()]);
    }
    let mut model = Model::healthy();
    model
        .next
        .push_back(("release", "js.fuse-many-0", refused.clone()));
    let out = run_small(Case::FuseHandOver, &mut model).await;
    assert_eq!(
        out.failures,
        vec!["the rig: the tree 0 of one file: Release: FailedPrecondition: no".to_owned()]
    );
}

/// Asserts that the stalled tree is asked for again while the node answers it as one the agent
/// waits on, until the tree's wait ends, and that a refused Release is noted.
#[tokio::test]
async fn the_stalled_tree_is_asked_for_again_and_a_refused_release_is_noted() {
    let mut model = Model::healthy();
    let busy = unavailable("busy");
    model
        .next
        .push_back(("mount", "js.fuse-cold-0", busy.clone()));
    model
        .next
        .push_back(("release", "js.fuse-held-1", busy.clone()));
    let out = run_small(Case::FuseStalled, &mut model).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert!(
        out.notes
            .contains(&"the Release of js.fuse-held-1: Unavailable: busy".to_owned()),
        "{:?}",
        out.notes
    );

    let mut model = Model::healthy();
    model.next.push_back(("mount", "js.fuse-cold-0", busy));
    let p = Params {
        tree_wait: Duration::ZERO,
        ..small()
    };
    let out = run(Case::FuseStalled, &mut model, &p).await;
    assert_eq!(
        out.failures,
        vec!["the rig: the stalled tree: Mount: Unavailable: busy".to_owned()]
    );
}

/// Asserts that a stall armed after the load began reading the stalled tree holds none of its
/// reads, as a node whose first read filled the tree's one-cell pack answers the rest from its
/// cache: the case arms the stall before it starts the load (it passes above).
#[tokio::test]
async fn a_stall_armed_after_the_load_reads_the_tree_holds_nothing() {
    let mut model = Model::healthy();
    let tree = Tree::new("cold", 8, 64).unwrap();
    let plan = Plan {
        lanes: 9,
        root: PathBuf::from("/m"),
        held: Vec::new(),
        cold: Some((PathBuf::from("/m/cold"), tree.clone())),
        put: None,
        placer: None,
        handles: 0,
    };
    model.load_start(&plan).unwrap();
    let prefix = tree.objects()[0].0.clone();
    model.serve_as(Serving::Stalled { prefix }).await.unwrap();
    assert!(model.stall_unreached);
    assert_eq!(model.stalled().await.unwrap(), 0);
}
