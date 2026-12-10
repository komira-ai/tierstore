//! The locks of a put and a collection: their names, when one counts, two holders that start
//! together in every order of their writes and listings, renewals and what a key that may not
//! delete leaves, a lapse, and the system's random numbers.

use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::Semaphore;

use crate::Clock as _;

use super::super::tree_testing::{Actor, Call, MINUTE, Rule, Store, Virtual, folder, tree_of};
use super::{
    AHEAD, COUNTS_PAST, Dice as _, Holder, Kind, LAPSE, SystemDice, TOO_FAR, counts, lock_name,
    parse_lock,
};

/// Asserts a lock's name: its kind, its expiry in 20 digits and 16 lower-case hex digits, read
/// back as written; and that a name of another kind, of 19 digits, of upper-case or 15 hex digits,
/// of an expiry past the largest number, or missing a part, is not a lock. It would catch a name
/// that is not a lock taken for one that makes a holder wait.
#[test]
fn a_locks_name_is_its_kind_its_expiry_and_sixteen_hex_digits() {
    let name = lock_name(Kind::Put, 1_800_000, 0xab);
    assert_eq!(name, "put-00000000000001800000-00000000000000ab");
    assert_eq!(parse_lock(&name), Some((Kind::Put, 1_800_000)));
    let name = lock_name(Kind::Gc, u64::MAX, u64::MAX);
    assert_eq!(name, "gc-18446744073709551615-ffffffffffffffff");
    assert_eq!(parse_lock(&name), Some((Kind::Gc, u64::MAX)));
    for name in [
        "mount-00000000000001800000-00000000000000ab",
        "put-0000000000001800000-00000000000000ab",
        "put-00000000000001800000-00000000000000AB",
        "put-00000000000001800000-0000000000000ab",
        "put-0000000000000180000x-00000000000000ab",
        "put-99999999999999999999-00000000000000ab",
        "put-00000000000001800000",
        "put",
    ] {
        assert_eq!(parse_lock(name), None, "{name}");
    }
}

/// Asserts when a lock counts on a reader's clock: from an hour before its expiry to 30 minutes
/// after it, both ends included, and not a millisecond outside; an expiry at the largest time
/// counts only within the hour before it. It would catch a lock a year ahead that stops every
/// collection, or a lock dropped while its holder's clock may still be behind.
#[test]
fn a_lock_counts_from_an_hour_before_its_expiry_until_thirty_minutes_after() {
    let expiry = 10 * TOO_FAR;
    assert!(counts(expiry, expiry - TOO_FAR));
    assert!(!counts(expiry, expiry - TOO_FAR - 1));
    assert!(counts(expiry, expiry + COUNTS_PAST));
    assert!(!counts(expiry, expiry + COUNTS_PAST + 1));
    assert!(counts(u64::MAX, u64::MAX));
    assert!(!counts(u64::MAX, 0));
    assert!(counts(0, 0));
}

/// Asserts that a lock just written counts on a reader's clock 30 minutes ahead of the holder's
/// and on one 30 minutes behind, and that on the clock ahead it still counts 30 minutes later in
/// real time. It would catch two clocks the front accepts letting a put and a collection run
/// together.
#[test]
fn a_lock_just_written_counts_on_clocks_thirty_minutes_apart() {
    let written = 100 * MINUTE;
    let expiry = written + AHEAD;
    for reader in [written - 30 * MINUTE, written, written + 30 * MINUTE] {
        assert!(counts(expiry, reader), "{reader}");
        assert!(counts(expiry, reader + 30 * MINUTE), "{reader}");
    }
}

/// Asserts the waits of each kind and what each says while it waits: a put 30 to 90 s, a
/// collection 2 to 5 minutes. It would catch a collection that waits less than a put, so that the
/// two keep meeting.
#[test]
fn a_collection_waits_longer_than_a_put() {
    assert_eq!(Kind::Put.waits(), (30_000, 90_000));
    assert_eq!(Kind::Gc.waits(), (120_000, 300_000));
    assert_eq!(Kind::Put.waiting(), "waiting for a collection");
    assert_eq!(Kind::Gc.waiting(), "waiting for a put");
    assert_eq!((Kind::Put.word(), Kind::Gc.word()), ("put", "gc"));
}

/// Asserts that the system's random numbers come: two draws, and they differ. It would catch a
/// source that gives every lock the same name.
#[test]
fn the_systems_random_numbers_differ() {
    let (one, two) = (SystemDice.draw().unwrap(), SystemDice.draw().unwrap());
    assert_ne!(one, two);
}

/// One step of a holder that starts: its write of its lock, or its listing of the locks.
#[derive(Clone, Copy, Debug)]
enum Step {
    Write(Kind),
    List(Kind),
}

/// The orders of the four steps of a put and a collection that start together, each holder's
/// write before its listing.
fn orders() -> Vec<[Step; 4]> {
    use Kind::{Gc, Put};
    use Step::{List, Write};
    vec![
        [Write(Put), List(Put), Write(Gc), List(Gc)],
        [Write(Put), Write(Gc), List(Put), List(Gc)],
        [Write(Put), Write(Gc), List(Gc), List(Put)],
        [Write(Gc), Write(Put), List(Put), List(Gc)],
        [Write(Gc), Write(Put), List(Gc), List(Put)],
        [Write(Gc), List(Gc), Write(Put), List(Put)],
    ]
}

/// Takes the lock of `holder`, of `kind`, notes it in `held`, keeps it until `steps_done` gives a
/// permit, and lets it go.
async fn take(holder: &Holder<'_>, kind: Kind, held: &Mutex<Vec<Kind>>, steps_done: &Semaphore) {
    holder
        .hold(async {
            holder.acquire().await.unwrap();
            held.lock().unwrap().push(kind);
            steps_done.acquire().await.unwrap().forget();
        })
        .await;
}

/// Asserts that a put's holder and a collection's that start together, in each of the six orders
/// of their writes and listings (each step let through only once the one before is done), never
/// both take the lock beside the other's: at least one says it waits, and with random numbers that
/// make their waits equal, both have taken the lock and let it go after at most two waits each. It
/// would catch a holder that lists before it writes, or one that takes the lock beside a lock of
/// the other kind.
#[tokio::test(start_paused = true)]
async fn of_a_put_and_a_collection_that_start_together_at_least_one_waits() {
    for order in orders() {
        let clock = Virtual::at(1_000 * MINUTE);
        let store = Store::new(&clock);
        let put = Actor::new(&store, &clock, 7);
        let gc = Actor::new(&store, &clock, 7);
        let put_notice = |said: &str| put.said.lock().unwrap().push(said.to_owned());
        let gc_notice = |said: &str| gc.said.lock().unwrap().push(said.to_owned());
        let put_holder = put.holder(Kind::Put, &put_notice);
        let gc_holder = gc.holder(Kind::Gc, &gc_notice);
        let expiry = clock.now() + AHEAD;
        let write = |kind: Kind| {
            let key = format!("cas/locks/{}", lock_name(kind, expiry, 7));
            store.gate(Call::Create, &key)
        };
        let writes = [(Kind::Put, write(Kind::Put)), (Kind::Gc, write(Kind::Gc))];
        let lists = [
            store.gate(Call::List, "cas/locks/"),
            store.gate(Call::List, "cas/locks/"),
        ];
        let held = Mutex::new(Vec::new());
        // A holder that takes the lock keeps it until the four steps are done.
        let steps_done = Semaphore::new(0);
        let drive = async {
            // The listing gate each holder takes: the next one free once its write is done.
            let mut owner = Vec::new();
            for step in order {
                match step {
                    Step::Write(kind) => {
                        let (_, gate) = writes.iter().find(|(of, _)| *of == kind).unwrap();
                        gate.let_through().await;
                        lists[owner.len()].reached.notified().await;
                        lists[owner.len()].reached.notify_one();
                        owner.push(kind);
                    }
                    Step::List(kind) => {
                        let at = owner.iter().position(|&of| of == kind).unwrap();
                        lists[at].let_through().await;
                    }
                }
            }
            steps_done.add_permits(2);
        };
        let ((), (), ()) = tokio::join!(
            take(&put_holder, Kind::Put, &held, &steps_done),
            take(&gc_holder, Kind::Gc, &held, &steps_done),
            drive
        );
        let (put_waits, gc_waits) = (put.said().len(), gc.said().len());
        assert!(put_waits + gc_waits >= 1, "{order:?}");
        assert!(put_waits <= 2 && gc_waits <= 2, "{order:?}");
        let mut held = held.into_inner().unwrap();
        held.sort_by_key(|kind| kind.word());
        assert_eq!(held, [Kind::Gc, Kind::Put], "{order:?}");
        assert!(store.keys().is_empty(), "{order:?}: {:?}", store.keys());
    }
}

/// Asserts the renewals of a put that runs 12 minutes on its clock: locks written at 0, 5 and 10
/// minutes, each older one deleted right after the next is written, and the last deleted at the
/// end; and that with a key that may not delete under `locks/`, the three are left. It would catch
/// a lock that lapses under a long put, or locks left behind by a key that may delete.
#[tokio::test(start_paused = true)]
async fn a_put_running_twelve_minutes_writes_locks_at_0_5_and_10_minutes() {
    for may_delete in [true, false] {
        let clock = Virtual::at(0);
        let store = Store::new(&clock);
        if !may_delete {
            store.rule(Rule::always(Call::Remove, "cas/locks/", 403));
        }
        let dir = folder("tree-lock-renew", &[("a", 10, b'a')]);
        let tree = tree_of(&dir);
        store.slow(&tree.objects[0].key, Duration::from_secs(12 * 60));
        let put = Actor::new(&store, &clock, 1);
        put.put(dir.path(), &tree, None).await.unwrap();
        let lock = |call: Call| -> Vec<(u64, String)> {
            let calls = store.calls(call).into_iter();
            calls
                .filter(|logged| logged.key.starts_with("cas/locks/") && logged.status < 400)
                .map(|logged| (logged.at, logged.key))
                .collect()
        };
        let written = lock(Call::Create);
        let at: Vec<u64> = written.iter().map(|(at, _)| *at).collect();
        assert_eq!(at, [0, 5 * MINUTE, 10 * MINUTE], "{may_delete}");
        for (time, key) in &written {
            assert_eq!(
                parse_lock(&key["cas/locks/".len()..]),
                Some((Kind::Put, time + AHEAD))
            );
        }
        if may_delete {
            let removed = lock(Call::Remove);
            let expected = vec![
                (5 * MINUTE, written[0].1.clone()),
                (10 * MINUTE, written[1].1.clone()),
                (12 * MINUTE, written[2].1.clone()),
            ];
            assert_eq!(removed, expected);
            assert!(store.under("cas/locks/").is_empty());
        } else {
            let left: Vec<String> = written.into_iter().map(|(_, key)| key).collect();
            assert_eq!(store.under("cas/locks/"), left);
            assert_eq!(
                store.calls(Call::Remove).len(),
                1,
                "one refused delete, then none"
            );
        }
    }
}

/// Asserts a lapse: a holder whose last good write is 15 minutes old has not lapsed, one more
/// millisecond and it has; a renewal then writes no lock; and taking the lock again ends the
/// lapse. It would catch a renewal after a suspend that hides the lapse.
#[tokio::test(start_paused = true)]
async fn a_lock_whose_last_write_is_more_than_fifteen_minutes_old_has_lapsed() {
    let clock = Virtual::at(0);
    let store = Store::new(&clock);
    let actor = Actor::new(&store, &clock, 1);
    let quiet = |_: &str| {};
    let holder = actor.holder(Kind::Gc, &quiet);
    holder.acquire().await.unwrap();
    clock.jump(LAPSE);
    assert!(!holder.lapsed());
    clock.jump(1);
    let creates = store.calls(Call::Create).len();
    holder.renew().await;
    assert_eq!(store.calls(Call::Create).len(), creates);
    assert!(holder.lapsed());
    holder.acquire().await.unwrap();
    assert!(!holder.lapsed());
    assert_eq!(holder.keys().len(), 1);
}

/// Asserts that a renewal of a holder that does not hold the lock writes nothing, even when its
/// clock is long past the lapse: no lock is created, none is kept, and the holder is not marked
/// lapsed. It would catch a renewal that writes a lock for a put that has let go of its lock, and
/// so blocks a collection for up to 30 minutes.
#[tokio::test(start_paused = true)]
async fn a_renewal_of_a_holder_that_does_not_hold_the_lock_writes_nothing() {
    let clock = Virtual::at(0);
    let store = Store::new(&clock);
    let actor = Actor::new(&store, &clock, 1);
    let quiet = |_: &str| {};
    let holder = actor.holder(Kind::Put, &quiet);
    clock.jump(LAPSE + 1);
    holder.renew().await;
    assert!(store.calls(Call::Create).is_empty());
    assert!(holder.keys().is_empty());
    assert!(store.under("cas/locks/").is_empty());
    assert!(
        holder.lapsed(),
        "lapsed by its clock alone, not by the renewal"
    );
}

/// Asserts that a second renewal of a holder whose first found the lock lapsed writes nothing
/// either: the number of creates stays what it was, the lock still reads as lapsed, and the one
/// lock it holds is not deleted. It would catch a renewal that writes a new lock over a lapse
/// and so hides from the holder that a collection may have run.
#[tokio::test(start_paused = true)]
async fn a_second_renewal_of_a_lapsed_lock_writes_nothing() {
    let clock = Virtual::at(0);
    let store = Store::new(&clock);
    let actor = Actor::new(&store, &clock, 1);
    let quiet = |_: &str| {};
    let holder = actor.holder(Kind::Gc, &quiet);
    holder.acquire().await.unwrap();
    clock.jump(LAPSE + 1);
    holder.renew().await;
    let creates = store.calls(Call::Create).len();
    let removes = store.calls(Call::Remove).len();
    holder.renew().await;
    assert_eq!(store.calls(Call::Create).len(), creates);
    assert_eq!(store.calls(Call::Remove).len(), removes);
    assert!(holder.lapsed());
    assert_eq!(holder.keys().len(), 1);
}
