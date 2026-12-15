//! Write-behind ownership across two nodes (`docs/design/write-behind-ownership.md` 12.2): two
//! nodes of the binary under test over one upstream, each with an outbox, the peer channel and a
//! policy that opens `wb/` to write-behind with one claim segment.
//!
//! 1. Node A claims `wb/p0/` at generation 1 (`POST /_tierstore/v1/claim`, signed with the node's
//!    full key) and the upstream stalls the key of the segment, so that A's copy is held.
//! 2. A writes the segment at `disk` (`x-tierstore-ack: disk`, create-only): A answers at `disk`,
//!    and the upstream has held a request of the copy.
//! 3. A releases its claim, and node B claims `wb/p0/` at generation 2.
//! 4. The upstream serves again, and a `GET` and a `HEAD` of the segment on B answer it, byte for
//!    byte: from the upstream once the copy has landed, or from A over the peer channel while it
//!    has not (a miss on B asks the claimants). B's `/metricz` says which: it shows
//!    `tierstore_peer_reads_total{outcome}`, and no read of a claimant was left unanswered.
//! 5. A put at `disk` on A, which holds no claim now, is answered at `hot`: a level is a floor.
//!
//! The case waits on answers and on the upstream's count of held requests, never on a timer: each
//! wait is a bound on a condition, read on the rig's clock.

use objstore_s3::s3::fake::Serving;

use super::{Outcome, Params};
use crate::config::BUCKET;
use crate::metrics::peer_reads_of;
use crate::rig::{Call, Member, Reply, Rig, Target};

/// The claimable prefix: the policy's prefix and one more segment.
pub(super) const PREFIX: &str = "wb/p0/";

/// The key of the segment node A writes and node B reads.
pub(super) const SEGMENT: &str = "wb/p0/seg-1";

/// The key of the put node A answers at `hot` once it holds no claim.
pub(super) const LATER: &str = "wb/p0/seg-2";

/// How long a claim lasts: past the whole case, which renews none.
const VALID_FOR_MS: u64 = 600_000;

/// The bytes of a segment: 4,099 bytes of a pattern of 251 values, so that a read that is cut,
/// shifted or repeated differs.
pub(super) fn segment() -> Vec<u8> {
    (0..4099_u32).map(|n| (n % 251) as u8).collect()
}

/// The path of the key `key` on a node's S3 front.
pub(super) fn path_of(key: &str) -> String {
    format!("/{BUCKET}/{key}")
}

/// The body of the claim, renewal or release of `prefix` at `generation`.
pub(super) fn claim_body(generation: u64, with_deadline: bool) -> String {
    let deadline = if with_deadline {
        format!(",\"valid_for_ms\":{VALID_FOR_MS}")
    } else {
        String::new()
    };
    format!("{{\"prefix\":\"{PREFIX}\",\"generation\":{generation}{deadline}}}")
}

/// A put of `body` at the key `key`, create-only, asking for the level `disk`.
fn put_at_disk(key: &str, body: Vec<u8>) -> Call {
    Call::put(&path_of(key), body)
        .with_header("x-tierstore-ack", "disk")
        .with_header("if-none-match", "*")
}

/// Whether `reply` is the status `status`; when it is not, the failure that says what `what`
/// got instead.
fn status_is(
    out: &mut Outcome,
    what: &str,
    reply: &Result<Reply, String>,
    status: u16,
) -> Option<Reply> {
    match reply {
        Ok(reply) if reply.status == status => Some(reply.clone()),
        Ok(reply) => {
            out.fail(format!(
                "{what}: answered {}, not {status}: {}",
                reply.status,
                reply.text()
            ));
            None
        }
        Err(why) => {
            out.fail(format!("{what}: {why}"));
            None
        }
    }
}

pub(super) async fn run<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    let (a, b) = (Target::Node(Member::A), Target::Node(Member::B));
    let claim = |generation| Call::post("/_tierstore/v1/claim", &claim_body(generation, true));
    let first = rig.call(a, &claim(1)).await;
    if status_is(out, "the claim of A at generation 1", &first, 200).is_none() {
        return Ok(());
    }
    let held = Serving::Stalled {
        prefix: SEGMENT.to_owned(),
    };
    rig.serve_as(held).await?;
    let written = rig.call(a, &put_at_disk(SEGMENT, segment())).await;
    let Some(written) = status_is(out, "A's put of the segment at disk", &written, 200) else {
        return Ok(());
    };
    match written.header("x-tierstore-ack") {
        Some("disk") => out.note("A answered the segment at disk"),
        other => {
            out.fail(format!(
                "A answered the put at disk with the level {other:?}, not disk"
            ));
            return Ok(());
        }
    }
    let since = rig.now();
    while rig.stalled().await? == 0 {
        if rig.now().saturating_sub(since) >= p.settle {
            out.fail(format!(
                "the upstream held no request for the copy of the segment within {:?}",
                p.settle
            ));
            return Ok(());
        }
        rig.pause(p.look).await;
    }
    out.note("the copy of the segment was held at the upstream");

    let release = Call::post("/_tierstore/v1/claim/release", &claim_body(1, false));
    let released = rig.call(a, &release).await;
    if status_is(out, "the release of A's claim", &released, 200).is_none() {
        return Ok(());
    }
    let second = rig.call(b, &claim(2)).await;
    if status_is(out, "the claim of B at generation 2", &second, 200).is_none() {
        return Ok(());
    }
    rig.serve_as(Serving::All).await?;

    read_on_b(rig, p, out).await?;

    let later = rig.call(a, &put_at_disk(LATER, segment())).await;
    if let Some(later) = status_is(out, "A's put at disk without a claim", &later, 200) {
        match later.header("x-tierstore-ack") {
            Some("hot") => out.note("A, holding no claim, answered a put at disk at hot"),
            other => out.fail(format!(
                "A answered a put at disk, holding no claim, with the level {other:?}, not hot"
            )),
        }
    }
    Ok(())
}

/// Asks B for the segment until it answers it or `p.tree_wait` has passed on the rig's clock,
/// then for its head, and reads B's `/metricz` for the peer reads.
async fn read_on_b<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    let b = Target::Node(Member::B);
    let until = rig.now() + p.tree_wait;
    let want = segment();
    loop {
        let reply = rig.call(b, &Call::get(&path_of(SEGMENT))).await;
        let last = match reply {
            Ok(reply) if reply.status == 200 && reply.body == want => break,
            Ok(reply) if reply.status == 200 => {
                out.fail(format!(
                    "B answered the segment with {} bytes that are not its {}",
                    reply.body.len(),
                    want.len()
                ));
                return Ok(());
            }
            Ok(reply) => format!("answered {}: {}", reply.status, reply.text()),
            Err(why) => why,
        };
        if rig.now() >= until {
            out.fail(format!(
                "B did not answer the segment within {:?}; the last answer {last}",
                p.tree_wait
            ));
            return Ok(());
        }
        rig.pause(p.look).await;
    }
    out.note("B answered the segment byte-exact");
    let head = rig.call(b, &Call::head(&path_of(SEGMENT))).await;
    if let Some(head) = status_is(out, "B's head of the segment", &head, 200) {
        let length = head.header("content-length").map(str::to_owned);
        if length != Some(want.len().to_string()) {
            out.fail(format!(
                "B's head of the segment has the content-length {length:?}, not {}",
                want.len()
            ));
        }
    }
    let metrics = rig.call(b, &Call::get("/metricz").unsigned()).await;
    let Some(metrics) = status_is(out, "B's /metricz", &metrics, 200) else {
        return Ok(());
    };
    match peer_reads_of(&metrics.text()) {
        None => out.fail("B's /metricz does not show tierstore_peer_reads_total"),
        Some(reads) => {
            if reads.unreachable > 0 {
                out.fail(format!(
                    "{} of B's reads of a claimant went unanswered",
                    reads.unreachable
                ));
            }
            let from = if reads.record > 0 {
                "from A over the peer channel"
            } else {
                "from the upstream"
            };
            out.note(format!(
                "B read the segment {from} (peer reads: record {}, tombstone {}, none {}, unreachable {})",
                reads.record, reads.tombstone, reads.none, reads.unreachable
            ));
        }
    }
    Ok(())
}
