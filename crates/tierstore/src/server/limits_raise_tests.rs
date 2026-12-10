//! The raise of the soft limit of descriptors a start makes before it reads the budgets
//! (`limits.rs`, `raise`), over the fake operating system of the tests of the budgets.

use super::super::{Fixed, Raise, Read, Source, Stop, raise, read};
use super::{Fake, every_user, logged};

/// A Mac started as a hosted runner starts a program: a soft limit of 10,240 under an infinite
/// hard limit, and `kern.maxfilesperproc` of `per_proc`.
fn runner_mac(per_proc: u64) -> Fake {
    Fake {
        hard: Ok(u64::MAX),
        per_proc: Some(per_proc),
        ..Fake::linux(10_240)
    }
}

/// The fixed users of a cache node as the tests of its `oci` interface start one, with no
/// hand-off and no put directory: 64 S3 slots, the front's 8,192 connections and the OCI front's
/// 64, 8,384 carved in all.
fn cache_node() -> Fixed {
    Fixed {
        handoff: false,
        staged: false,
        ..every_user()
    }
}

/// Asserts that a Mac started with a soft limit of 10,240, an infinite hard limit and
/// `kern.maxfilesperproc` of 245,760 raises its soft limit to 245,760, asked once, takes that as
/// the total with the source `rlimit`, logs the raise on the line of the descriptors, and gives no
/// warning for a cache node's 8,384 carved descriptors. Catches the budgets read from the soft
/// limit the process was started with (the warning `carved=8384 total=10240` of such a start), and
/// a raise asked for at the infinite hard limit, which macOS refuses.
#[test]
fn a_soft_limit_is_raised_to_maxfilesperproc_under_an_infinite_hard_limit() {
    let os = runner_mac(245_760);
    let machine = read(&os, &cache_node());
    assert_eq!(*os.asked.borrow(), [245_760]);
    assert_eq!(
        machine.raise,
        Some(Raise {
            was: 10_240,
            now: 245_760,
            stop: Stop::MaxFilesPerProc,
        })
    );
    assert_eq!(
        (
            machine.descriptors.total,
            machine.descriptors.source.clone()
        ),
        (245_760, Source::Rlimit)
    );
    let text = logged(|| machine.log());
    assert!(
        text.starts_with(
            "tierstore: the budget of a resource resource=\"descriptors\" budget=234919 \
             unit=\"descriptors\" source=rlimit total=245760 headroom=2457 soft_was=10240 \
             soft=245760 soft_stop=maxfilesperproc\n"
        ),
        "{text}"
    );
    assert!(!text.contains("more than half"), "{text}");
}

/// Asserts that the raise stops at the hard limit when it is the lowest bound (4,096 under a
/// `kern.maxfilesperproc` of 245,760), at the hard limit too on a Linux machine whose
/// `fs.nr_open` equals it (1,048,576), and at the system's cap when that is below the hard limit,
/// each named as what stopped it. Catches a raise past the hard limit, which `setrlimit` refuses,
/// and a ceiling that leaves out one of its three bounds.
#[test]
fn the_raise_stops_at_the_lowest_of_hard_maxfilesperproc_and_the_system_cap() {
    let low_hard = Fake {
        hard: Ok(4096),
        per_proc: Some(245_760),
        ..Fake::linux(1024)
    };
    let raised = read(&low_hard, &Fixed::default());
    assert_eq!(*low_hard.asked.borrow(), [4096]);
    assert_eq!(
        raised.raise,
        Some(Raise {
            was: 1024,
            now: 4096,
            stop: Stop::Hard,
        })
    );
    assert_eq!(raised.descriptors.total, 4096);
    let linux = |cap| Fake {
        hard: Ok(1_048_576),
        cap: Some(cap),
        ..Fake::linux(1024)
    };
    let at_nr_open = linux(1_048_576);
    let raised = read(&at_nr_open, &Fixed::default());
    assert_eq!(*at_nr_open.asked.borrow(), [1_048_576]);
    assert_eq!(
        (
            raised.raise.map(|r| (r.now, r.stop)),
            raised.descriptors.total
        ),
        (Some((1_048_576, Stop::Hard)), 1_048_576)
    );
    assert_eq!(raised.descriptors.source, Source::Rlimit);
    let below_hard = linux(524_288);
    let raised = read(&below_hard, &Fixed::default());
    assert_eq!(*below_hard.asked.borrow(), [524_288]);
    assert_eq!(
        (
            raised.raise.map(|r| (r.now, r.stop)),
            raised.descriptors.total
        ),
        (Some((524_288, Stop::FileMax)), 524_288)
    );
    let unbounded = Fake {
        hard: Ok(u64::MAX),
        ..Fake::linux(1024)
    };
    assert_eq!(
        read(&unbounded, &Fixed::default()).descriptors.total,
        u64::MAX
    );
    assert_eq!(*unbounded.asked.borrow(), [u64::MAX]);
}

/// Asserts that a soft limit already at the ceiling, or above it (a launchd job's 1,048,576 over a
/// `kern.maxfilesperproc` of 245,760), is kept as it is: no set is asked for, nothing is lowered,
/// and the total is still lowered to `kern.maxfilesperproc` with that source. Catches a raise that
/// lowers the soft limit, and a set asked for at every start.
#[test]
fn a_soft_limit_at_or_above_the_ceiling_is_kept() {
    let at = Fake {
        hard: Ok(65_536),
        ..Fake::linux(65_536)
    };
    let kept = read(&at, &Fixed::default());
    assert!(at.asked.borrow().is_empty());
    assert_eq!(
        kept.raise,
        Some(Raise {
            was: 65_536,
            now: 65_536,
            stop: Stop::Hard,
        })
    );
    let above = Fake {
        hard: Ok(1_048_576),
        per_proc: Some(245_760),
        ..Fake::linux(1_048_576)
    };
    let kept = read(&above, &Fixed::default());
    assert!(above.asked.borrow().is_empty());
    assert_eq!(
        kept.raise,
        Some(Raise {
            was: 1_048_576,
            now: 1_048_576,
            stop: Stop::MaxFilesPerProc,
        })
    );
    assert_eq!(
        (kept.descriptors.total, kept.descriptors.source),
        (245_760, Source::MaxFilesPerProc)
    );
}

/// Asserts that a raise `setrlimit` refuses keeps the soft limit the process was started with as
/// the total, and that the source and the log line say it was not raised and why, word for word;
/// and that a hard limit that cannot be read asks for no set and says so the same way. Catches a
/// total taken from the ceiling asked for rather than the limit the process has, and a refusal
/// that is silent.
#[test]
fn a_refused_raise_keeps_the_old_soft_limit_and_says_why() {
    let refusing = Fake {
        refuse_set: Some("Operation not permitted"),
        ..runner_mac(245_760)
    };
    let machine = read(&refusing, &Fixed::default());
    assert_eq!(*refusing.asked.borrow(), [245_760]);
    let why = "setrlimit to 245760: Operation not permitted";
    assert_eq!(
        machine.raise,
        Some(Raise {
            was: 10_240,
            now: 10_240,
            stop: Stop::Failed(why.to_owned()),
        })
    );
    assert_eq!(
        machine.descriptors,
        Read {
            total: 10_240,
            budget: 10_240 - 256,
            source: Source::Unraised(why.to_owned()),
        }
    );
    let text = logged(|| machine.log());
    assert!(
        text.starts_with(
            "tierstore: the budget of a resource resource=\"descriptors\" budget=9984 \
             unit=\"descriptors\" source=rlimit (not raised: setrlimit to 245760: Operation not \
             permitted) total=10240 headroom=256 soft_was=10240 soft=10240 soft_stop=not raised \
             (setrlimit to 245760: Operation not permitted)\n"
        ),
        "{text}"
    );
    let unread = Fake {
        hard: Err("denied"),
        ..Fake::linux(10_240)
    };
    let machine = read(&unread, &Fixed::default());
    assert!(unread.asked.borrow().is_empty());
    let why = "getrlimit of the hard limit: denied";
    assert_eq!(
        (machine.descriptors.total, machine.descriptors.source),
        (10_240, Source::Unraised(why.to_owned()))
    );
    assert_eq!(raise(&unread).unwrap().stop, Stop::Failed(why.to_owned()));
}

/// Asserts the text of each stop of the raise as the log line names it. Catches a stop logged
/// without its name or without the cause of a failure.
#[test]
fn each_stop_has_its_logged_name() {
    let names: Vec<String> = [
        Stop::Hard,
        Stop::MaxFilesPerProc,
        Stop::FileMax,
        Stop::Failed("why".to_owned()),
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    assert_eq!(
        names,
        ["hard", "maxfilesperproc", "file-max", "not raised (why)"]
    );
}
