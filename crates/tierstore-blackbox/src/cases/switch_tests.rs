//! The case `switch` against the model of a node (`model.rs`): it passes against a node that ends
//! every switch with a working mount or a `/readyz` that is not 200, and fails, saying what failed,
//! against one that leaves a dead mount behind a 200, one that never serves again, one that loses
//! the mount a job holds, and one that leaves more or fewer instances than one. During the
//! hand-over it fails at the first look that finds the provider's socket missing or a read failed
//! while `/readyz` says 200, and against a refusal that fails a job's start.

use std::time::Duration;

use super::model::{Dead, Model, unavailable};
use super::*;

const DEAD: &str = "f0: Transport endpoint is not connected (os error 107)";

/// The warm-up of the tests of one way or one failure: the default's 20,000 trees are read in
/// [`a_node_that_ends_every_switch_with_a_working_mount_passes`] alone.
const WARM: usize = 20;

/// The case against `model` with the default numbers but a warm-up of [`WARM`] trees.
async fn switched(model: &mut Model) -> Outcome {
    let p = Params {
        handover_trees: WARM,
        ..Params::defaults()
    };
    run(Case::Switch, model, &p).await
}

fn switches(model: &Model) -> Vec<&str> {
    let calls = model.calls.iter();
    calls
        .filter_map(|call| call.strip_prefix("switch "))
        .collect()
}

/// Asserts that against a node that ends every switch with a working mount, the case runs the five
/// ways in order, and passes: a tree is read after each, the source mounted before a hand-over, a
/// restart and a crash still reads, the one mounted before a force is noted as cut, and one
/// instance runs at the end of each.
#[tokio::test]
async fn a_node_that_ends_every_switch_with_a_working_mount_passes() {
    let mut model = Model::healthy();
    let out = run(Case::Switch, &mut model, &Params::defaults()).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert_eq!(
        switches(&model),
        ["hand-over", "restart", "crash", "force", "force-one"]
    );
    for how in ["hand-over", "restart", "crash", "force", "force-one"] {
        let read = format!("{how}: a tree was read through the mount after the switch");
        assert!(out.notes.contains(&read), "{read}: {:?}", out.notes);
        let ran = format!("{how}: the model ran {how}");
        assert!(out.notes.contains(&ran), "{ran}: {:?}", out.notes);
    }
    for how in ["hand-over", "restart", "crash"] {
        let still = format!("{how}: the source mounted before the switch still reads");
        assert!(out.notes.contains(&still), "{still}: {:?}", out.notes);
    }
    for how in ["force", "force-one"] {
        let cut = format!("{how}: the source mounted before the switch was cut ({DEAD})");
        assert!(out.notes.contains(&cut), "{cut}: {:?}", out.notes);
    }
    // The hand-over moved the node to b; every way after it keeps the one live unit.
    assert_eq!(model.running, ['b']);
    let during = [
        "hand-over: 20000 trees read before it, each a pack the live instance holds",
        "hand-over: the model started b",
        // A look every 100 ms over the model's 3 s hand-over.
        "hand-over: 30 look(s) during it: 30 Mount(s) answered and read, 0 answered unavailable",
    ];
    for note in during {
        assert!(
            out.notes.contains(&note.to_owned()),
            "{note}: {:?}",
            out.notes
        );
    }
    let warmed = (model.calls.iter()).filter(|call| call.starts_with("Release js.switch-warm-"));
    assert_eq!(
        warmed.count(),
        20_000,
        "each tree before the hand-over is released"
    );
}

/// The failures of the case against `model`, which hands over as `change` sets it.
async fn handed(change: impl FnOnce(&mut Model)) -> (Outcome, Model) {
    let mut model = Model::healthy();
    change(&mut model);
    let out = switched(&mut model).await;
    (out, model)
}

/// Asserts that a hand-over during which the provider's socket takes no connection while
/// `/readyz` says 200 (released tierstore: the old instance closes it at `ready` and the new one
/// binds it only once it holds the cache's lock) fails the way at its first look, before any call
/// of the look, and only it, and looks no more; the job after it still gets its tree.
#[tokio::test]
async fn a_hand_over_whose_socket_is_missing_fails_at_the_first_look() {
    let (out, model) = handed(|model| model.handover_gap = true).await;
    assert_eq!(
        out.failures,
        [
            "hand-over: the provider's socket took no connection during the hand-over while /readyz said 200"
        ]
    );
    assert!(
        !model
            .calls
            .contains(&"Prepare js.switch-during-0".to_owned()),
        "the first look failed before it asked: {:?}",
        model.calls
    );
    assert!(
        out.notes.contains(
            &"hand-over: 1 look(s) during it: 0 Mount(s) answered and read, 0 answered unavailable"
                .to_owned()
        )
    );
}

/// Asserts that a hand-over during which reads through the mount fail while `/readyz` says 200
/// fails the way at once with the read of the source mounted before it, its error named.
#[tokio::test]
async fn a_read_that_fails_during_the_hand_over_behind_a_200_fails_at_once() {
    let (out, _) = handed(|model| model.handover_read_fault = true).await;
    assert_eq!(
        out.failures,
        [format!(
            "hand-over: a read of the source mounted before it failed during the hand-over ({DEAD}) while /readyz said 200"
        )]
    );
}

/// Asserts that a read of the source the look itself mounted, failing behind a 200 while the
/// source mounted before the switch could not be held, fails the way naming that read.
#[tokio::test]
async fn a_read_of_a_source_mounted_during_the_hand_over_that_fails_fails_at_once() {
    let (out, _) = handed(|model| {
        model.handover_read_fault = true;
        let refusal = Refusal {
            code: Code::FailedPrecondition,
            message: "no".to_owned(),
        };
        model.next.push_back(("mount", "js.switch-0", refusal));
    })
    .await;
    assert_eq!(
        out.failures[0],
        format!(
            "hand-over: a read of a source mounted during the hand-over failed ({DEAD}) while /readyz said 200"
        )
    );
}

/// Asserts that while `/readyz` is not 200 neither a missing socket nor a failing read fails the
/// hand-over: each look is counted as one the agent waits on, and the case passes.
#[tokio::test]
async fn a_node_that_says_it_is_not_ready_during_the_hand_over_is_waited_on() {
    let (out, _) = handed(|model| {
        model.ready = 503;
        model.handover_gap = true;
        model.handover_read_fault = true;
    })
    .await;
    assert!(out.passed(), "{:?}", out.failures);
    assert!(
        out.notes.contains(
            &"hand-over: 30 look(s) during it: 0 Mount(s) answered and read, 30 answered unavailable"
                .to_owned()
        ),
        "{:?}",
        out.notes
    );
}

/// Asserts that a look's Mount answered "unavailable" is waited on, and that one answered with a
/// refusal that fails a job's start fails the way at once, naming it.
#[tokio::test]
async fn a_look_waits_on_unavailable_and_fails_on_a_refusal_that_fails_the_start() {
    let (out, _) = handed(|model| {
        (model.next).push_back(("mount", "js.switch-during-0", unavailable("busy")));
    })
    .await;
    assert!(out.passed(), "{:?}", out.failures);
    assert!(out.notes.contains(
        &"hand-over: 30 look(s) during it: 29 Mount(s) answered and read, 1 answered unavailable"
            .to_owned()
    ));

    let (out, _) = handed(|model| {
        let refusal = Refusal {
            code: Code::FailedPrecondition,
            message: "no".to_owned(),
        };
        model
            .next
            .push_back(("mount", "js.switch-during-0", refusal));
    })
    .await;
    assert_eq!(
        out.failures,
        ["hand-over: during the hand-over: Mount: FailedPrecondition: no"]
    );
}

/// Asserts that a job before the hand-over that fails fails the way, naming its tree, and ends
/// the warm-up there; the hand-over still runs.
#[tokio::test]
async fn a_job_before_the_hand_over_that_fails_fails_the_way() {
    let (out, model) = handed(|model| {
        let refusal = Refusal {
            code: Code::FailedPrecondition,
            message: "no".to_owned(),
        };
        model.next.push_back(("mount", "js.switch-warm-3", refusal));
    })
    .await;
    assert_eq!(
        out.failures,
        ["hand-over: the job of tree 3 before it: Mount: FailedPrecondition: no"]
    );
    assert!(!model.calls.contains(&"Prepare js.switch-warm-4".to_owned()));
    assert!(
        out.notes
            .contains(&"hand-over: the model ran hand-over".to_owned())
    );
}

/// Asserts that a force that leaves the mount dead while `/readyz` answers 200 (the released
/// behaviour) fails the way force, and only it, with the error of the read and the dead mount
/// behind a ready node named; and that the force-one after it, which makes a new mount, passes.
#[tokio::test]
async fn a_dead_mount_behind_a_200_fails_the_force() {
    let mut model = Model::healthy();
    model.force_dead = Some(Dead {
        ready: 200,
        lasts: None,
    });
    let out = switched(&mut model).await;
    assert_eq!(
        out.failures,
        [format!(
            "force: a read through the mount failed ({DEAD}) while /readyz said 200: a dead mount behind a ready node"
        )]
    );
    assert!(
        out.notes.contains(&format!(
            "force-one: no source held before the switch: the read: {DEAD}"
        )),
        "{:?}",
        out.notes
    );
}

/// Asserts that a force that leaves the mount dead while `/readyz` answers 503, and then recovers,
/// passes: the job asks again once a second (10 attempts here) and gets its tree, and the wait is
/// noted with the last error.
#[tokio::test]
async fn a_dead_mount_behind_a_503_that_recovers_passes() {
    let mut model = Model::healthy();
    model.force_dead = Some(Dead {
        ready: 503,
        lasts: Some(Duration::from_secs(10)),
    });
    let out = switched(&mut model).await;
    assert!(out.passed(), "{:?}", out.failures);
    let waited = format!(
        "force: the job waited through 10 attempt(s) while the node said it was not ready (last: the read: {DEAD})"
    );
    assert!(out.notes.contains(&waited), "{:?}", out.notes);
}

/// Asserts that a force after which the node never serves again, with `/readyz` 503, fails the
/// way with no tree within the agent's budget, naming the last answer of `/readyz` and the last
/// error; and that the way after it passes.
#[tokio::test]
async fn a_node_that_never_serves_again_fails_with_no_tree() {
    let mut model = Model::healthy();
    model.force_dead = Some(Dead {
        ready: 503,
        lasts: None,
    });
    let out = switched(&mut model).await;
    assert_eq!(
        out.failures,
        [format!(
            "force: no tree within 120s after the switch; the last /readyz: /readyz 503; the last answer: the read: {DEAD}"
        )]
    );
}

/// Asserts that a node whose `/readyz` does not answer, and whose reads fail, fails each way with
/// no tree, saying that `/readyz` gave no answer; the hand-over's way also fails its first job
/// before the hand-over, and still hands over.
#[tokio::test]
async fn a_node_with_no_readyz_answer_and_no_tree_is_named_as_such() {
    let mut model = Model::healthy();
    model.rig_fails = Some("ready");
    model.read_fault = Some(TreeFault::Unreadable {
        path: "f1".to_owned(),
        why: "boom".to_owned(),
    });
    let out = switched(&mut model).await;
    let no_tree = |how: &str| {
        format!(
            "{how}: no tree within 120s after the switch; the last /readyz: no answer of /readyz: ready failed; the last answer: the read: f1: boom"
        )
    };
    let mut failures =
        vec!["hand-over: the job of tree 0 before it: the read: f1: boom".to_owned()];
    failures.extend(
        ["hand-over", "restart", "crash", "force", "force-one"]
            .iter()
            .map(|how| no_tree(how)),
    );
    assert_eq!(out.failures, failures);
}

/// Asserts that a hand-over, a restart and a crash that cut the source a job holds fail their
/// ways, naming the error of the read and the lost mount; and that a force, which cuts it by
/// design, does not.
#[tokio::test]
async fn a_switch_that_loses_the_mount_a_job_holds_fails_its_way() {
    let mut model = Model::healthy();
    model.switch_cuts_held = true;
    let out = switched(&mut model).await;
    let lost: Vec<String> = ["hand-over", "restart", "crash"]
        .iter()
        .map(|how| format!("{how}: the source mounted before the switch no longer reads ({DEAD}): the switch lost the mount a job holds"))
        .collect();
    assert_eq!(out.failures, lost);
}

/// Asserts that a force that leaves both instances running fails the way naming them, that one
/// that leaves none fails it naming none (and the way after it, which has no instance to switch,
/// fails with the switch).
#[tokio::test]
async fn a_force_that_leaves_other_than_one_instance_fails_naming_them() {
    let mut both = Model::healthy();
    both.force_leaves = Some(vec!['a', 'b']);
    let out = switched(&mut both).await;
    assert_eq!(
        out.failures,
        ["force: 2 instances run at the end, not one (a and b)"]
    );

    let mut none = Model::healthy();
    none.force_leaves = Some(Vec::new());
    let out = switched(&mut none).await;
    assert_eq!(
        out.failures,
        [
            "force: 0 instances run at the end, not one (none)",
            "force-one: the switch failed: no instance runs"
        ]
    );
}

/// Asserts that a switch the rig cannot make fails its way with the rig's words, for each way.
#[tokio::test]
async fn a_switch_the_rig_cannot_make_fails_its_way() {
    let mut model = Model::healthy();
    model.rig_fails = Some("switch");
    let out = switched(&mut model).await;
    let failed: Vec<String> = ["hand-over", "restart", "crash", "force", "force-one"]
        .iter()
        .map(|how| format!("{how}: the switch failed: switch failed"))
        .collect();
    assert_eq!(out.failures, failed);
}

/// Asserts that a Mount answered "unavailable" is asked again, as the agent does, and noted, and
/// that a Mount that fails the start fails the way with the refusal.
#[tokio::test]
async fn the_job_asks_again_after_unavailable_and_fails_on_a_refusal_that_fails_it() {
    let mut model = Model::healthy();
    for _ in 0..3 {
        model
            .next
            .push_back(("mount", "js.switch-1", unavailable("busy")));
    }
    let out = switched(&mut model).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert!(
        out.notes.contains(&"hand-over: the job waited through 3 attempt(s) while the node said it was not ready (last: Mount: Unavailable: busy)".to_owned()),
        "{:?}",
        out.notes
    );

    let mut model = Model::healthy();
    let refusal = Refusal {
        code: Code::FailedPrecondition,
        message: "no".to_owned(),
    };
    model.next.push_back(("mount", "js.switch-1", refusal));
    let out = switched(&mut model).await;
    assert_eq!(out.failures, ["hand-over: Mount: FailedPrecondition: no"]);
}

/// Asserts that a tree that comes past the agent's budget fails each way, as one that does not
/// come, and that a source that cannot be held before the switch is noted, not failed.
#[tokio::test]
async fn a_tree_past_the_agents_budget_fails_each_way() {
    let mut model = Model::healthy();
    model.mount_takes = Duration::from_secs(121);
    let out = switched(&mut model).await;
    assert_eq!(out.failures.len(), 5, "{:?}", out.failures);
    assert_eq!(
        out.failures[0],
        "hand-over: the tree came 1s past the agent's budget of 120s"
    );
    assert!(
        out.notes.contains(
            &"hand-over: no source held before the switch: the tree came 1s past the deadline"
                .to_owned()
        ),
        "{:?}",
        out.notes
    );
}

/// Asserts that a Release of the job's source that fails fails the way, and that one of the source
/// mounted before the switch, which a switch may have made the node forget, is only noted.
#[tokio::test]
async fn a_release_that_fails_fails_the_way_only_for_the_jobs_source() {
    let mut model = Model::healthy();
    let refusal = unavailable("gone");
    model
        .next
        .push_back(("release", "js.switch-1", refusal.clone()));
    model.next.push_back(("release", "js.switch-0", refusal));
    let out = switched(&mut model).await;
    assert_eq!(
        out.failures,
        ["hand-over: the Release of js.switch-1: Unavailable: gone"]
    );
    assert!(
        out.notes
            .contains(&"hand-over: the Release of js.switch-0: Unavailable: gone".to_owned()),
        "{:?}",
        out.notes
    );
}

/// Asserts that a Release of the source asked for during the hand-over that fails is noted, and
/// fails nothing: the way passes, and the note names the source and the refusal.
#[tokio::test]
async fn a_release_of_the_source_asked_during_the_hand_over_that_fails_is_noted() {
    let (out, _) = handed(|model| {
        let refusal = unavailable("gone");
        model
            .next
            .push_back(("release", "js.switch-during-0", refusal));
    })
    .await;
    assert!(out.passed(), "{:?}", out.failures);
    let note = "hand-over: the Release of js.switch-during-0: Unavailable: gone".to_owned();
    assert!(out.notes.contains(&note), "{:?}", out.notes);
}

/// Asserts the model's side of a hand-over and of its provider's socket: a hand-over from `b`
/// starts `a` beside it; the socket takes a connection while the node lives and has its `fs`,
/// outside a hand-over even when a hand-over would leave a gap, and none once it has no `fs` or
/// is dead.
#[tokio::test]
async fn the_model_hands_over_from_either_unit_and_its_socket_listens_while_it_serves() {
    use crate::rig::Rig as _;

    let mut model = Model::healthy();
    assert!(model.socket_listens());
    model.handover_gap = true;
    assert!(
        model.socket_listens(),
        "a gap shows only during a hand-over"
    );
    model.handover_gap = false;
    model.running = vec!['b'];
    assert_eq!(
        model.begin_hand_over().await,
        Ok("the model started a".to_owned())
    );
    assert_eq!(model.running, ['b', 'a']);
    model.no_fs = true;
    assert!(!model.socket_listens(), "no fs, no socket");
    model.no_fs = false;
    model.full_kills = true;
    model.fill_disk().unwrap();
    assert!(model.mount(&source_of("dies", 0)).await.is_err());
    assert!(!model.socket_listens(), "a dead node has no socket");
}
