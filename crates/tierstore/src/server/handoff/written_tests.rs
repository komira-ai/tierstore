//! The cache lock after `ready`: the running instance's `written` and its unlock when the
//! successor is gone, and the successor's wait for `written` and its take of the write role.

use std::io::{self, Write};
use std::num::NonZeroU32;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream as StdStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::UnixStream;
use tracing::Level;
use tracing::subscriber::set_default;

use super::super::testing::{beside, hang_up, settle, within};
use super::super::wire;
use super::{Predecessor, Wrote, after_ready, claim_frame, follow, handed_claim};
use crate::server::build_info::stderr_log::LineLog;
use crate::server::local_cache::testing::{Rig, wait_until};
use crate::server::local_cache::{LocalCache, Mode};
use crate::server::lock::{Received, try_take};
use crate::server::outbox::claims::{Asked, HandedClaim};
use crate::server::outbox::files::DirLaneFiles;
use crate::server::outbox::node::{OpenPrefix, Outbox, OutboxSettings};
use crate::{Backend, Clock, MemoryBackend, Mono, TestClock, TokioSleeper};

/// The length of a predecessor's drain no test reaches.
const LONG: Duration = Duration::from_secs(3600);

/// A connected pair of the conversation's streams: the running instance's end, the successor's.
fn pair() -> (UnixStream, UnixStream) {
    let (a, b) = StdStream::pair().unwrap();
    for end in [&a, &b] {
        end.set_nonblocking(true).unwrap();
    }
    (
        UnixStream::from_std(a).unwrap(),
        UnixStream::from_std(b).unwrap(),
    )
}

/// The old instance's cache, handed at `ready`, and the descriptor its successor received.
fn handed(rig: &Rig) -> (LocalCache, Received) {
    let old = rig.locked();
    let (path, fd) = old.lock_to_hand().unwrap().unwrap();
    let received = Received::of(fd, &path).unwrap();
    old.hand_writes();
    (old, received)
}

/// The old instance's cache, holding the claim of `wb/t1/` at generation 1 for a minute of a
/// stepped boot clock at 0 (its outbox, attached while the cache writes, claims a segment below
/// `wb/`), handed at `ready`, and the descriptor its successor received.
async fn handed_claiming(rig: &Rig) -> (LocalCache, Received) {
    let old = rig.locked();
    let mut settings = OutboxSettings::at(rig.dir.path().join("outbox"), 1 << 20);
    settings.open = vec![OpenPrefix {
        prefix: "wb/".to_owned(),
        order: None,
        claim_segments: NonZeroU32::new(1),
    }];
    settings.state_prefix = Some("state/".to_owned());
    let store: Arc<dyn Backend> = Arc::new(MemoryBackend::new());
    let files = Arc::new(DirLaneFiles::new(settings.path.clone()));
    let opened = Outbox::open(
        files,
        &settings,
        Arc::clone(&store),
        Arc::new(TestClock::new()),
        Arc::new(TokioSleeper),
        tierstore_limits::Manager::unlimited(),
    );
    let boot: Arc<dyn Clock> = Arc::new(Mono::new());
    let outbox = opened.unwrap().with_claims(store, boot);
    let claimed = outbox.claims().claim("wb/t1/", Asked::At(1), MINUTE).await;
    assert_eq!(claimed.unwrap(), 1);
    assert!(old.attach_outbox(Arc::new(outbox)));
    let (path, fd) = old.lock_to_hand().unwrap().unwrap();
    let received = Received::of(fd, &path).unwrap();
    old.hand_writes();
    (old, received)
}

/// A minute, in milliseconds.
const MINUTE: u64 = 60_000;

/// Asserts the successor's wait: frames that are not `written` are skipped, `written` ends it,
/// and a connection that ends instead ends it too, as the end of the instance; the wait for the
/// end returns when the instance closes. It would catch a successor that takes the write role at
/// a stray frame, or that never takes it when the instance crashed.
#[tokio::test]
async fn the_successor_waits_for_written_or_the_end() {
    let (old, new) = pair();
    let predecessor = std::sync::Arc::new(Predecessor(new));
    let waiting = tokio::spawn({
        let predecessor = std::sync::Arc::clone(&predecessor);
        async move { predecessor.written(&mut Vec::new()).await }
    });
    wire::send(&old, &["something else".to_owned()], &[])
        .await
        .unwrap();
    // The stray frame is read and skipped before the next is sent: one frame to a read, as the
    // conversation has it.
    for _ in 0..1000 {
        tokio::task::yield_now().await;
    }
    assert!(!waiting.is_finished(), "a stray frame is not written");
    wire::send(&old, &["written".to_owned()], &[])
        .await
        .unwrap();
    assert_eq!(within("written", waiting).await.unwrap(), Wrote::Written);
    drop(old);
    within("the end", predecessor.ended()).await;
    let (old, new) = pair();
    drop(old);
    assert_eq!(
        within("the end", Predecessor(new).written(&mut Vec::new())).await,
        Wrote::Ended
    );
}

/// Asserts that a hand-over keeps the claims of the running instance and their deadlines: a claim
/// goes over as a frame, with its prefix (any bytes), generation and deadline, and the successor
/// keeps every claim sent before `written`; a frame that is not a claim frame, or is one that does
/// not read, is skipped, as a successor of a release before the claims skips every claim frame;
/// and an instance that ends without `written` is told apart (`Wrote::Ended`), on which `follow`
/// takes none of its claims.
#[tokio::test]
async fn a_hand_over_keeps_the_claims_and_their_deadlines() {
    let claims = [
        HandedClaim {
            prefix: "tables/t1/".to_owned(),
            generation: 3,
            until: 90_000,
        },
        HandedClaim {
            prefix: "odd \n prefix/".to_owned(),
            generation: u64::MAX,
            until: 1,
        },
    ];
    for claim in &claims {
        assert_eq!(handed_claim(&claim_frame(claim)).as_ref(), Some(claim));
    }
    let skipped: [&[&str]; 5] = [
        &["claim", "zz", "1", "2"],
        &["claim", "6162", "x", "2"],
        &["claim", "6162", "1", "x"],
        &["claim", "6162", "1"],
        &["other", "6162", "1", "2"],
    ];
    for lines in skipped {
        let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
        assert_eq!(handed_claim(&lines), None, "{lines:?}");
    }
    assert_eq!(
        handed_claim(&[
            "claim".to_owned(),
            "ff".to_owned(),
            "1".to_owned(),
            "2".to_owned()
        ]),
        None
    );

    let (old, new) = pair();
    for claim in &claims {
        wire::send(&old, &claim_frame(claim), &[]).await.unwrap();
    }
    wire::send(&old, &["claim".to_owned()], &[]).await.unwrap();
    wire::send(&old, &["written".to_owned()], &[])
        .await
        .unwrap();
    let mut kept = Vec::new();
    let wrote = within("written", Predecessor(new).written(&mut kept)).await;
    assert_eq!(wrote, Wrote::Written);
    assert_eq!(kept, claims);

    let (old, new) = pair();
    wire::send(&old, &claim_frame(&claims[0]), &[])
        .await
        .unwrap();
    drop(old);
    let wrote = within("the end", Predecessor(new).written(&mut Vec::new())).await;
    assert_eq!(wrote, Wrote::Ended);
}

/// Asserts the running instance after `bye` when its writes end first: it says `written`, keeps
/// the lock while the successor holds the connection, and unlocks once the successor is gone, so
/// that a third process takes the lock then and not before. It would catch an old instance that
/// never says `written`, or that unlocks under a successor that lives.
#[tokio::test]
async fn written_is_said_and_the_lock_is_unlocked_when_the_successor_is_gone() {
    let rig = Rig::new("handoff-written-said");
    let lock = rig.config.path.join(".lock");
    let (old, received) = handed(&rig);
    let (near, far) = pair();
    let running = tokio::spawn(after_ready(near, old.clone()));
    let frame = within("written", wire::recv(&far)).await.unwrap();
    assert_eq!(frame.lines, ["written"]);
    assert!(try_take(&lock).unwrap().is_none(), "the successor holds it");
    assert!(!running.is_finished());
    // A frame after `written` is no end, and is skipped.
    wire::send(&far, &["something".to_owned()], &[])
        .await
        .unwrap();
    crate::server::handoff::testing::settle().await;
    assert!(!running.is_finished());
    // The successor dies: its descriptor of the lock and its end of the connection close.
    drop((far, received));
    within("the unlock", running).await.unwrap();
    assert!(try_take(&lock).unwrap().is_some(), "free for the next");
}

/// Asserts the running instance after `bye` when the successor is gone before the writes end: no
/// `written` is said, the instance waits for its writes in flight, and then unlocks. It would
/// catch an unlock while the old instance still writes, which a successor started again would
/// then scan beside. The clock is paused, and a copy of the successor's descriptor lives on, as a
/// child process that another test of this binary forks holds one: the successor's end reaches the
/// instance all the same.
#[tokio::test(start_paused = true)]
async fn a_successor_gone_before_written_is_unlocked_for_once_the_writes_end() {
    let rig = Rig::new("handoff-written-gone");
    let lock = rig.config.path.join(".lock");
    let (old, received) = handed(&rig);
    let (near, far) = pair();
    old.set_evicting(true);
    let running = tokio::spawn(after_ready(near, old.clone()));
    let copy = far.as_fd().try_clone_to_owned().unwrap();
    drop(far);
    drop(received);
    for _ in 0..1000 {
        tokio::task::yield_now().await;
    }
    assert!(!running.is_finished(), "a write is in flight");
    assert!(try_take(&lock).unwrap().is_none());
    old.set_evicting(false);
    within("the unlock", running).await.unwrap();
    assert!(try_take(&lock).unwrap().is_some());
    drop(copy);
}

/// Asserts the successor's side after `bye`: on `written` it takes the write role with the lock
/// it was handed and offers it to no successor of its own until the instance it came from is
/// gone; on the end of the connection it takes the write role at once; and a lock file replaced
/// meanwhile is not taken, so it stays read-only for its tick. It would catch a successor that
/// writes before its predecessor stopped, or that hands on a lock its predecessor may unlock.
#[tokio::test]
async fn the_successor_takes_the_write_role_on_written_or_the_end() {
    let rig = Rig::new("handoff-follow-written");
    let (old, received) = handed(&rig);
    let new = rig.locked();
    assert_eq!(new.mode(), Mode::ReadOnly);
    let (near, far) = pair();
    let following = tokio::spawn(follow(Predecessor(far), received, new.clone(), LONG));
    for _ in 0..1000 {
        tokio::task::yield_now().await;
    }
    assert_eq!(new.mode(), Mode::ReadOnly, "nothing said yet");
    wire::send(&near, &["written".to_owned()], &[])
        .await
        .unwrap();
    crate::server::local_cache::testing::wait_until("the write role", || {
        new.mode() == Mode::ReadWrite
    })
    .await;
    assert!(
        new.lock_to_hand().unwrap().is_none(),
        "the predecessor lives"
    );
    drop((near, old));
    within("the end of the predecessor", following)
        .await
        .unwrap();
    assert!(new.lock_to_hand().unwrap().is_some());

    let rig = Rig::new("handoff-follow-ended");
    let (old, received) = handed(&rig);
    let new = rig.locked();
    let (near, far) = pair();
    drop((near, old));
    within(
        "the take",
        follow(Predecessor(far), received, new.clone(), LONG),
    )
    .await;
    assert_eq!(new.mode(), Mode::ReadWrite);
    assert!(new.lock_to_hand().unwrap().is_some());

    let rig = Rig::new("handoff-follow-replaced");
    let (_old, received) = handed(&rig);
    let new = rig.locked();
    new.promise_write_role();
    let lock = rig.config.path.join(".lock");
    std::fs::remove_file(&lock).unwrap();
    std::fs::write(&lock, b"").unwrap();
    let (near, far) = pair();
    drop(near);
    within(
        "the refusal",
        follow(Predecessor(far), received, new.clone(), LONG),
    )
    .await;
    assert_eq!(new.mode(), Mode::ReadOnly);
    assert!(
        !new.is_promised(),
        "the hand-over is over for the mount's requests"
    );
}

/// Asserts that a predecessor that has neither said `written` nor ended within the length of its
/// drain ends the promise of the write role: the successor's mount requests wait as on any
/// read-only cache again, and the cache is still read-only; the predecessor's `written` after
/// that still hands the write role over, and the successor ends with the predecessor. The clock is
/// paused. The successor reads on for the predecessor's end before that end comes, and a copy of
/// the predecessor's descriptor lives on, as a child process that another test of this binary
/// forks holds one: the end reaches the successor all the same. It would catch a mount whose
/// requests wait for ever on a predecessor that hangs with its connection open.
#[tokio::test(start_paused = true)]
async fn a_predecessor_silent_past_its_drain_ends_the_promise_and_still_hands_over() {
    let rig = Rig::new("handoff-follow-silent");
    let (_old, received) = handed(&rig);
    let new = rig.locked();
    new.promise_write_role();
    let drain = Duration::from_secs(60);
    let (near, far) = pair();
    let mut following = std::pin::pin!(follow(Predecessor(far), received, new.clone(), drain));
    beside(&mut following, async {
        tokio::time::sleep(drain / 2).await;
        assert!(new.is_promised(), "within the drain the promise lasts");
        tokio::time::sleep(drain).await;
        assert!(!new.is_promised(), "past the drain the promise has ended");
        assert_eq!(new.mode(), Mode::ReadOnly);
        wire::send(&near, &["written".to_owned()], &[])
            .await
            .unwrap();
        wait_until("the write role", || new.mode() == Mode::ReadWrite).await;
        // The successor goes on to read for the predecessor's end, which has not come.
        settle().await;
    })
    .await;
    let copy = near.as_fd().try_clone_to_owned().unwrap();
    drop(near);
    within("the end of the predecessor", following).await;
    drop(copy);
}

/// A writer whose bytes the test reads back: the instance's stderr.
#[derive(Clone, Default)]
struct Stderr(Arc<Mutex<Vec<u8>>>);

impl Stderr {
    fn text(&self) -> String {
        let bytes = self.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }
}

impl Write for Stderr {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Asserts the running instance after `bye` when its `written` cannot be sent: it says so on
/// stderr, keeps the lock locked while the successor's end of the connection is open (a successor
/// that lives holds its descriptor of the lock), and unlocks once that end closes, while its own
/// process (its cache, which keeps its descriptor of the lock) lives on. The order is forced: the
/// successor's end closes only after the instance has said that the send failed. The send fails
/// because the instance's own end can no longer write, which fails it on Linux and macOS alike;
/// a successor that exited fails it the same way when the instance has not yet seen the end of the
/// connection as its writes end. It would catch an instance that keeps the lock locked to the end
/// of its process after its successor has gone, which leaves a successor started again read-only
/// for the whole drain, and one that unlocks under a successor that lives.
#[tokio::test]
async fn a_written_that_cannot_be_sent_keeps_the_lock_until_the_successor_is_gone() {
    let rig = Rig::new("handoff-written-unsent");
    let lock = rig.config.path.join(".lock");
    let (old, received) = handed(&rig);
    let (a, b) = StdStream::pair().unwrap();
    a.shutdown(std::net::Shutdown::Write).unwrap();
    a.set_nonblocking(true).unwrap();
    let near = UnixStream::from_std(a).unwrap();
    let stderr = Stderr::default();
    let _log = set_default(LineLog::new(stderr.clone(), Level::WARN));
    let running = tokio::spawn(after_ready(near, old.clone()));
    wait_until("the instance said that written was not sent", || {
        !stderr.text().is_empty()
    })
    .await;
    assert_eq!(
        stderr.text(),
        "tierstore: hand-off: written was not sent (Broken pipe (os error 32)); the lock is \
         unlocked once the successor is gone\n"
    );
    settle().await;
    assert!(!running.is_finished(), "the successor's end is open");
    assert!(try_take(&lock).unwrap().is_none(), "kept for the successor");
    // The successor dies: its descriptor of the lock and its end of the connection close.
    drop((b, received));
    within("the unlock", running).await.unwrap();
    assert!(try_take(&lock).unwrap().is_some(), "free for the next");
    drop(old);
}

/// Asserts that the running instance passes on its live claims before `written`: one `claim`
/// frame for each, with its prefix, generation and deadline, then `written`, and the unlock once
/// the successor is gone. It would catch an instance whose claims a hand-over drops, or one that
/// sends them after `written`, when the successor no longer reads them.
#[tokio::test]
async fn the_claims_go_to_the_successor_before_written() {
    let rig = Rig::new("handoff-written-claims");
    let lock = rig.config.path.join(".lock");
    let (old, received) = handed_claiming(&rig).await;
    let (near, far) = pair();
    let running = tokio::spawn(after_ready(near, old.clone()));
    let frame = within("the claim", wire::recv(&far)).await.unwrap();
    let claim = HandedClaim {
        prefix: "wb/t1/".to_owned(),
        generation: 1,
        until: MINUTE,
    };
    assert_eq!(frame.lines, claim_frame(&claim));
    assert_eq!(handed_claim(&frame.lines), Some(claim));
    let frame = within("written", wire::recv(&far)).await.unwrap();
    assert_eq!(frame.lines, ["written"]);
    drop((far, received));
    within("the unlock", running).await.unwrap();
    assert!(try_take(&lock).unwrap().is_some(), "free for the next");
}

/// Asserts that a claim that cannot be sent is said on stderr and the rest are not tried: the
/// connection's write side is shut, so the claim's send fails, then `written`'s, and the lock is
/// still kept until the successor is gone. The whole of stderr is asserted.
#[tokio::test]
async fn a_claim_that_cannot_be_sent_is_said_and_the_hand_over_goes_on() {
    let rig = Rig::new("handoff-claim-unsent");
    let lock = rig.config.path.join(".lock");
    let (old, received) = handed_claiming(&rig).await;
    let (a, b) = StdStream::pair().unwrap();
    a.shutdown(std::net::Shutdown::Write).unwrap();
    a.set_nonblocking(true).unwrap();
    let near = UnixStream::from_std(a).unwrap();
    let stderr = Stderr::default();
    let _log = set_default(LineLog::new(stderr.clone(), Level::WARN));
    let running = tokio::spawn(after_ready(near, old.clone()));
    wait_until("the instance said that written was not sent", || {
        stderr.text().contains("written was not sent")
    })
    .await;
    assert_eq!(
        stderr.text(),
        "tierstore: hand-off: a claim was not passed on (Broken pipe (os error 32))\n\
         tierstore: hand-off: written was not sent (Broken pipe (os error 32)); the lock is \
         unlocked once the successor is gone\n"
    );
    assert!(try_take(&lock).unwrap().is_none(), "kept for the successor");
    drop((b, received));
    within("the unlock", running).await.unwrap();
    assert!(try_take(&lock).unwrap().is_some(), "free for the next");
    drop(old);
}

#[tokio::test(start_paused = true)]
async fn before_the_change_a_spawned_follow_misses_an_end_read_in_an_idle_park() {
    let rig = Rig::new("handoff-follow-silent-red");
    let (_old, received) = handed(&rig);
    let new = rig.locked();
    new.promise_write_role();
    let drain = Duration::from_secs(60);
    let (near, far) = pair();
    let following = tokio::spawn(follow(Predecessor(far), received, new.clone(), drain));
    tokio::time::sleep(drain / 2).await;
    tokio::time::sleep(drain).await;
    wire::send(&near, &["written".to_owned()], &[]).await.unwrap();
    wait_until("the write role", || new.mode() == Mode::ReadWrite).await;
    settle().await;
    hang_up(near);
    within("the end of the predecessor", following).await.unwrap();
}
