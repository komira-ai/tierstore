//! The start probe of a prefix with claim segments, against SeaweedFS (`docs/design/write-behind-ownership.md`
//! 5.2): one node of the binary under test whose cold store is a SeaweedFS the rig started
//! (`weed server -s3`, a bucket the rig made, and an identities file), and whose outbox has a
//! prefix open to write-behind with one claim segment and a `state_prefix`. The node's start
//! asks its upstream for what claims need, `probe_conditions`: a create-only put, a put on a tag
//! that is refused for another tag, a generation kept in an object's metadata and given back by
//! a head, and a delete on a tag that is refused for another tag. A node whose upstream lacks
//! one does not start, and says which: the rig's start fails with the node's first line of
//! standard error, `a prefix with claim segments needs a condition the upstream does not do: ...`.
//!
//! The case judges what a start that came up shows:
//! 1. `/readyz` answers 200, asked until it does or `settle` has passed on the rig's clock.
//! 2. The node's outbox opened: `GET /_tierstore/v1/outbox`, signed with the node's full key,
//!    answers 200 (a node whose outbox is not open answers 503).
//! 3. The probe object, `<state_prefix>probe/<node>`, is gone: a listing of the bucket under
//!    `<state_prefix>probe/` names no key.
//!
//! Then the case removes what it made at the upstream: every key of the bucket, and the bucket.
//! The bucket and the scratch directory of the SeaweedFS are the rig's own, in the case's
//! directory; nothing is written outside them.

use super::{Outcome, Params};
use crate::config::{BUCKET, STATE_PREFIX};
use crate::rig::{Call, Member, Rig, Target};
use crate::sigv4::key_path;

/// The most listings, each of at most 1,000 keys, the removal of the bucket takes.
const MOST_ROUNDS: usize = 8;

/// The keys of the XML of a listing of a bucket (`<Key>...</Key>`), with the five XML entities
/// of a name resolved.
pub(super) fn keys_of(xml: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut rest = xml;
    while let Some((_, after)) = rest.split_once("<Key>") {
        let Some((key, tail)) = after.split_once("</Key>") else {
            break;
        };
        keys.push(
            key.replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&apos;", "'")
                .replace("&amp;", "&"),
        );
        rest = tail;
    }
    keys
}

pub(super) async fn run<R: Rig>(rig: &mut R, p: &Params, out: &mut Outcome) -> Result<(), String> {
    let node = Target::Node(Member::A);
    let since = rig.now();
    loop {
        let (status, body) = rig.ready().await?;
        if status == 200 {
            out.note(format!("/readyz answered 200: {}", body.trim()));
            break;
        }
        if rig.now().saturating_sub(since) >= p.settle {
            out.fail(format!(
                "/readyz answered {status} for {:?}: {}",
                p.settle,
                body.trim()
            ));
            return remove(rig, out).await;
        }
        rig.pause(p.look).await;
    }
    match rig.call(node, &Call::get("/_tierstore/v1/outbox")).await {
        Ok(reply) if reply.status == 200 => {
            out.note("the outbox opened: the node checked what the upstream does");
        }
        Ok(reply) => out.fail(format!(
            "the outbox is not open: GET /_tierstore/v1/outbox answered {}: {}",
            reply.status,
            reply.text()
        )),
        Err(why) => out.fail(format!("GET /_tierstore/v1/outbox: {why}")),
    }
    let listing = Call::get(&format!("/{BUCKET}"))
        .with_query("list-type", "2")
        .with_query("prefix", &format!("{STATE_PREFIX}probe/"));
    match rig.call(Target::Upstream, &listing).await {
        Ok(reply) if reply.status == 200 => match keys_of(&reply.text()).as_slice() {
            [] => out.note("the probe object was deleted"),
            left => out.fail(format!("the probe left {left:?} at the upstream")),
        },
        Ok(reply) => out.fail(format!(
            "the listing of the probe's prefix answered {}: {}",
            reply.status,
            reply.text()
        )),
        Err(why) => out.fail(format!("the listing of the probe's prefix: {why}")),
    }
    remove(rig, out).await
}

/// Deletes every key of the bucket at the upstream, in listings of at most [`MOST_ROUNDS`], and
/// then the bucket: a failure is a failure of the case, since what the case made is to be gone.
async fn remove<R: Rig>(rig: &mut R, out: &mut Outcome) -> Result<(), String> {
    let upstream = Target::Upstream;
    let mut removed = 0_usize;
    for _ in 0..MOST_ROUNDS {
        let listing = Call::get(&format!("/{BUCKET}")).with_query("list-type", "2");
        let reply = rig.call(upstream, &listing).await?;
        if reply.status != 200 {
            out.fail(format!(
                "the listing of the bucket answered {}: {}",
                reply.status,
                reply.text()
            ));
            return Ok(());
        }
        let keys = keys_of(&reply.text());
        if keys.is_empty() {
            break;
        }
        for key in keys {
            let gone = rig
                .call(
                    upstream,
                    &Call::delete(&format!("/{BUCKET}/{}", key_path(&key))),
                )
                .await?;
            if !(200..300).contains(&gone.status) {
                out.fail(format!("the delete of {key} answered {}", gone.status));
                return Ok(());
            }
            removed += 1;
        }
    }
    let bucket = rig
        .call(upstream, &Call::delete(&format!("/{BUCKET}")))
        .await?;
    if (200..300).contains(&bucket.status) {
        out.note(format!(
            "the bucket's {removed} keys and the bucket were removed"
        ));
    } else {
        out.fail(format!(
            "the bucket was not removed: answered {}: {}",
            bucket.status,
            bucket.text()
        ));
    }
    Ok(())
}
