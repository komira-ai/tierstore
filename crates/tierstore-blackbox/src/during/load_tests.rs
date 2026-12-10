//! The load's lanes against a target of the test's (what each lane calls, a held load, a call not
//! answered by the stop), and [`Files`] against a tree laid out in a directory.

use std::sync::Condvar;

use super::*;
use crate::during::judge::ENOENT;

/// A target that records each step, answers it at once, and holds a call of `block` until the
/// test opens its gate.
#[derive(Default)]
struct Fake {
    block: Option<Step>,
    /// A write fails with EIO.
    refuse_writes: bool,
    state: Mutex<(Vec<Step>, bool)>,
    changed: Condvar,
}

impl Fake {
    fn blocking(step: Step) -> Self {
        Self {
            block: Some(step),
            ..Self::default()
        }
    }

    /// Waits until `n` steps were run.
    fn wait_for(&self, n: usize) -> Vec<Step> {
        let mut state = locked(&self.state);
        while state.0.len() < n {
            state = self.changed.wait(state).unwrap();
        }
        state.0.clone()
    }

    fn open(&self) {
        locked(&self.state).1 = true;
        self.changed.notify_all();
    }
}

impl Target for Fake {
    fn run(&self, step: &Step) -> Answer {
        let mut state = locked(&self.state);
        state.0.push(step.clone());
        self.changed.notify_all();
        while self.block.as_ref() == Some(step) && !state.1 {
            state = self.changed.wait(state).unwrap();
        }
        if self.refuse_writes && matches!(step, Step::Write(..)) {
            return Answer::Errno(5);
        }
        Answer::Done
    }
}

fn tree() -> Tree {
    Tree::new("load", 300, 16).unwrap()
}

/// A plan of one held tree at `dir`, with no other input.
fn plan(dir: &Path, lanes: usize) -> Plan {
    Plan {
        lanes,
        root: dir.to_path_buf(),
        held: vec![(dir.join("held"), tree())],
        cold: None,
        put: None,
        placer: None,
        handles: 2,
    }
}

/// Asserts the kinds a plan gives its lanes: a stat of the root always, and each other kind only
/// when the plan has what it calls on.
#[test]
fn a_plan_has_the_kinds_of_lane_it_has_inputs_for() {
    let dir = Path::new("/m");
    let bare = Plan {
        held: Vec::new(),
        ..plan(dir, 1)
    };
    assert_eq!(kinds(&bare), vec![Kind::Root]);
    let unheld = Plan {
        handles: 0,
        ..plan(dir, 1)
    };
    assert_eq!(
        kinds(&unheld),
        vec![
            Kind::Root,
            Kind::Lookup,
            Kind::Read,
            Kind::Listing,
            Kind::Missing
        ]
    );
    let full = Plan {
        cold: Some((dir.join("cold"), tree())),
        put: Some(dir.join("put")),
        placer: Some(tree()),
        ..plan(dir, 1)
    };
    assert_eq!(
        kinds(&full),
        vec![
            Kind::Root,
            Kind::Placed,
            Kind::Lookup,
            Kind::Read,
            Kind::Listing,
            Kind::Missing,
            Kind::Put,
            Kind::Held,
            Kind::Cold,
        ]
    );
    assert_eq!(handles(&bare), Vec::new());
    let held = handles(&unheld);
    assert!(held.is_empty());
    let two = handles(&full);
    let tree = tree();
    assert_eq!(
        two,
        vec![
            (
                dir.join("held").join(tree.nth_path(0)),
                tree.nth_bytes(0).to_vec()
            ),
            (
                dir.join("held").join(tree.nth_path(131)),
                tree.nth_bytes(131).to_vec()
            ),
        ]
    );
}

/// Asserts the step of each kind and what a report names it by: the root, the newest placed
/// paths in turn (none before the first), a file of the held trees by lane and call, the parent
/// directory of one for a listing, a path the tree does not have, a put's write then its commit,
/// a held handle, and a file of the stalled tree; a put or a stalled read without its input has
/// no step.
#[test]
fn each_kind_of_lane_makes_its_step() {
    let dir = Path::new("/m");
    let tree = tree();
    let full = Plan {
        cold: Some((dir.join("cold"), tree.clone())),
        put: Some(dir.join("put")),
        ..plan(dir, 1)
    };
    let steps = Steps {
        root: full.root.clone(),
        held: full.held.clone(),
        cold: full.cold.clone(),
        put: full.put.clone(),
        handles: handles(&full).into_iter().map(|(_, want)| want).collect(),
    };
    let held = dir.join("held");
    let at = |kind, k, placed: &[PathBuf]| steps.step(kind, 1, k, placed);
    let n = 7919 + 31 * 2;
    assert_eq!(
        at(Kind::Root, 0, &[]),
        Some((Op::Root, Step::Stat(dir.into())))
    );
    assert_eq!(at(Kind::Placed, 0, &[]), None);
    let placed: Vec<PathBuf> = (0..6).map(|i| dir.join(format!("p{i}"))).collect();
    let looked: Vec<Option<(Op, Step)>> = (0..5).map(|k| at(Kind::Placed, k, &placed)).collect();
    let stat = |i: usize| Some((Op::Placed, Step::Stat(placed[i].clone())));
    assert_eq!(looked, vec![stat(5), stat(4), stat(3), stat(2), stat(5)]);
    assert_eq!(at(Kind::Placed, 1, &placed[..1]), stat(0));
    let file = held.join(tree.nth_path(n));
    assert_eq!(
        at(Kind::Lookup, 2, &[]),
        Some((Op::Lookup, Step::Stat(file.clone())))
    );
    let bytes = tree.nth_bytes(n).to_vec();
    assert_eq!(
        at(Kind::Read, 2, &[]),
        Some((Op::Read, Step::Read(file.clone(), bytes)))
    );
    let parent = file.parent().unwrap().to_path_buf();
    assert_eq!(
        at(Kind::Listing, 2, &[]),
        Some((Op::Listing, Step::List(parent)))
    );
    let missing = Step::Stat(held.join("no-such-1-2"));
    assert_eq!(at(Kind::Missing, 2, &[]), Some((Op::Missing, missing)));
    let part = dir.join("put/l1-1.part");
    let write = Step::Write(part.clone(), b"lane 1 put 1\n".to_vec());
    assert_eq!(at(Kind::Put, 2, &[]), Some((Op::PutWrite, write.clone())));
    let commit = Step::Rename(part, dir.join("put/l1-1"));
    assert_eq!(at(Kind::Put, 3, &[]), Some((Op::PutCommit, commit.clone())));
    let handle = Step::Held(1, tree.nth_bytes(131).to_vec());
    assert_eq!(at(Kind::Held, 2, &[]), Some((Op::Held, handle.clone())));
    let cold = Step::Read(
        dir.join("cold").join(tree.nth_path(n)),
        tree.nth_bytes(n).to_vec(),
    );
    assert_eq!(at(Kind::Cold, 2, &[]), Some((Op::Cold, cold.clone())));

    assert_eq!(steps.what(&write), "put/l1-1.part");
    assert_eq!(steps.what(&commit), "put/l1-1");
    assert_eq!(steps.what(&handle), "handle 1");
    assert_eq!(steps.what(&cold), format!("cold/{}", tree.nth_path(n)));
    assert_eq!(steps.what(&Step::List("/elsewhere".into())), "/elsewhere");

    let bare = Steps {
        put: None,
        cold: None,
        ..steps
    };
    assert_eq!(bare.step(Kind::Put, 1, 0, &[]), None);
    assert_eq!(bare.step(Kind::Cold, 1, 0, &[]), None);
}

/// Asserts what [`Files`] answers on a tree laid out in a directory: success for what is there,
/// the `errno` of what is not, a wrong answer for other bytes, an empty listing and a handle
/// that is not there, and the error of a handle that cannot be opened or read.
#[test]
fn the_mounts_files_answer_as_the_system_does() {
    let scratch =
        tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "blackbox-load-files");
    let dir = scratch.path().to_path_buf();
    let tree = tree();
    tree.lay_out(&dir);
    let empty = dir.join("empty-dir");
    std::fs::create_dir(&empty).unwrap();
    let missing = dir.join("no-such");
    assert_eq!(
        Files::open(std::slice::from_ref(&missing)).unwrap_err(),
        format!(
            "the handle of {}: No such file or directory (os error 2)",
            missing.display()
        )
    );
    let first = dir.join(tree.nth_path(0));
    let files = Files::open(&[first.clone(), empty.clone()]).unwrap();
    let want = tree.nth_bytes(0).to_vec();
    let run = |step: Step| files.run(&step);

    assert_eq!(run(Step::Stat(first.clone())), Answer::Done);
    assert_eq!(run(Step::Stat(missing.clone())), Answer::Errno(ENOENT));
    assert_eq!(run(Step::Read(first.clone(), want.clone())), Answer::Done);
    assert_eq!(
        run(Step::Read(first.clone(), b"other".to_vec())),
        Answer::Wrong("16 bytes that are not the tree's 5".to_owned())
    );
    assert_eq!(
        run(Step::Read(missing.clone(), want.clone())),
        Answer::Errno(ENOENT)
    );
    assert_eq!(run(Step::List(dir.clone())), Answer::Done);
    assert_eq!(
        run(Step::List(empty.clone())),
        Answer::Wrong("an empty listing".to_owned())
    );
    assert_eq!(run(Step::List(missing.clone())), Answer::Errno(ENOENT));
    let part = dir.join("x.part");
    assert_eq!(run(Step::Write(part.clone(), b"x".to_vec())), Answer::Done);
    assert_eq!(
        run(Step::Write(part.clone(), b"x".to_vec())),
        Answer::Errno(17)
    );
    assert_eq!(run(Step::Rename(part.clone(), dir.join("x"))), Answer::Done);
    assert_eq!(
        run(Step::Rename(part, dir.join("x"))),
        Answer::Errno(ENOENT)
    );
    assert_eq!(std::fs::read(dir.join("x")).unwrap(), b"x");
    assert_eq!(run(Step::Held(0, want.clone())), Answer::Done);
    assert_eq!(run(Step::Held(1, want.clone())), Answer::Errno(21));
    assert_eq!(
        run(Step::Held(2, want)),
        Answer::Wrong("no handle 2".to_owned())
    );
    assert_eq!(
        failed(&std::io::Error::other("no errno")),
        Answer::Wrong("no errno".to_owned())
    );
    assert_eq!(shown(&first, &dir), tree.nth_path(0));
}

/// Asserts that the lanes call through the target until the load stops, each lane its own kind,
/// a lane of placed paths only once one is placed, with the calls recorded beside them.
#[test]
fn the_lanes_call_until_the_load_stops() {
    let dir = Path::new("/m");
    let tree = tree();
    let plan = Plan {
        placer: Some(tree.clone()),
        ..plan(dir, 3)
    };
    let fake = Arc::new(Fake::default());
    let target: Arc<dyn Target> = fake.clone();
    let load = Load::start(&plan, target, Stopwatch::start());
    let lookup =
        |step: &Step| matches!(step, Step::Stat(path) if path.starts_with(dir.join("held")));
    let root = Step::Stat(dir.into());
    let mut seen = fake.wait_for(1);
    while !(seen.contains(&root) && seen.iter().any(lookup)) {
        seen = fake.wait_for(seen.len() + 1);
    }
    load.place(dir.join("placed-0"));
    let placed = Step::Stat(dir.join("placed-0"));
    while !seen.contains(&placed) {
        seen = fake.wait_for(seen.len() + 1);
    }
    let provider = Call {
        lane: 3,
        op: Op::Prepare,
        what: "js.run".to_owned(),
        start: Duration::ZERO,
        done: Some((Duration::ZERO, Answer::Done)),
    };
    load.record(provider.clone());
    assert!(!load.stopped());
    let calls = load.stop(Duration::from_secs(60));
    assert!(load.stopped());
    assert!(calls.contains(&provider));
    let lanes: std::collections::BTreeSet<(usize, Op)> = calls
        .iter()
        .filter(|call| call.lane < 3)
        .map(|call| (call.lane, call.op))
        .collect();
    assert_eq!(
        lanes,
        [(0, Op::Root), (1, Op::Placed), (2, Op::Lookup)]
            .into_iter()
            .collect()
    );
    assert!(calls.iter().all(|call| call.done.is_some()), "{calls:?}");
    assert!(calls.is_sorted_by_key(|call| (call.start, call.lane)));
    assert!(calls.iter().any(|call| call.what == "placed-0"));
}

/// Asserts that a held load makes no call after the one in flight when it was held, and that a
/// call the target holds past the stop's grace is returned with no answer.
#[test]
fn a_held_load_calls_no_more_and_a_late_call_is_returned_unanswered() {
    let dir = Path::new("/m");
    let plan = Plan {
        held: Vec::new(),
        ..plan(dir, 1)
    };
    let fake = Arc::new(Fake::blocking(Step::Stat(dir.into())));
    let target: Arc<dyn Target> = fake.clone();
    let load = Load::start(&plan, target, Stopwatch::start());
    fake.wait_for(1);
    assert!(!load.paused());
    load.pause(true);
    assert!(load.paused());
    fake.open();
    while locked(&load.shared.calls).is_empty() {
        std::thread::yield_now();
    }
    // The lane looks at the hold a few times before the stop; what is asserted holds however
    // often it does.
    std::thread::sleep(PACE * 5);
    let calls = load.stop(Duration::from_secs(60));
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(fake.wait_for(1).len(), 1);

    let fake = Arc::new(Fake::blocking(Step::Stat(dir.into())));
    let target: Arc<dyn Target> = fake.clone();
    let load = Load::start(&plan, target, Stopwatch::start());
    fake.wait_for(1);
    let calls = load.stop(Duration::ZERO);
    assert_eq!(
        calls
            .iter()
            .map(|call| (call.op, call.done.clone()))
            .collect::<Vec<_>>(),
        vec![(Op::Root, None)]
    );
    assert_eq!(calls[0].what, "");
    fake.open();
    assert_eq!(load.stop(Duration::from_secs(60)), Vec::new());
}

/// Asserts that a lane of puts whose write failed writes again, and never commits a file it did
/// not write.
#[test]
fn a_failed_put_write_is_not_committed() {
    let dir = Path::new("/m");
    let plan = Plan {
        held: Vec::new(),
        put: Some(dir.join("put")),
        ..plan(dir, 2)
    };
    let fake = Arc::new(Fake {
        refuse_writes: true,
        ..Fake::default()
    });
    let target: Arc<dyn Target> = fake.clone();
    let load = Load::start(&plan, target, Stopwatch::start());
    let mut seen = fake.wait_for(1);
    while seen
        .iter()
        .filter(|step| matches!(step, Step::Write(..)))
        .count()
        < 3
    {
        seen = fake.wait_for(seen.len() + 1);
    }
    let calls = load.stop(Duration::from_secs(60));
    assert!(
        !seen.iter().any(|step| matches!(step, Step::Rename(..))),
        "{seen:?}"
    );
    let writes: Vec<&Call> = calls.iter().filter(|call| call.lane == 1).collect();
    assert!(writes.len() >= 3, "{writes:?}");
    for call in writes {
        assert_eq!(call.op, Op::PutWrite);
        assert_eq!(
            call.done.as_ref().map(|done| &done.1),
            Some(&Answer::Errno(5))
        );
    }
}
