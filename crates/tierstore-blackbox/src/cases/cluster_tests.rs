//! The cases of write-behind ownership against the model of two nodes and their upstream
//! (`cluster_model.rs`): each passes against a healthy pair, saying what it saw, and fails,
//! saying what failed, against nodes that do what the case is the test of.

use objstore_s3::s3::fake::Serving;

use super::claims_upstream::keys_of;
use super::model::Model;
use super::owner_reads::{LATER, PREFIX, SEGMENT, claim_body, path_of, segment};
use super::*;
use crate::rig::{Call, Member, Target};

async fn against(case: Case, model: &mut Model) -> Outcome {
    run(case, model, &Params::defaults()).await
}

/// Asserts the names and the shape of the two cases: they are named in the run that selects them,
/// need no mount, are left out of a run that names no case, and shape the rig as each needs.
#[test]
fn the_ownership_cases_are_named_only_and_need_no_mount() {
    assert_eq!(Case::of("owner-reads"), Some(Case::OwnerReads));
    assert_eq!(Case::of("claims-upstream"), Some(Case::ClaimsUpstream));
    for case in [Case::OwnerReads, Case::ClaimsUpstream] {
        assert!(!case.mounts(), "{}", case.name());
        assert!(case.named_only(), "{}", case.name());
        assert!(!case.switches() && case.during().is_none() && !case.farm_file());
    }
    assert_eq!(
        Case::OwnerReads.owns(),
        Some(Owns {
            second: true,
            peers: true,
            seaweed: false
        })
    );
    assert_eq!(
        Case::ClaimsUpstream.owns(),
        Some(Owns {
            second: false,
            peers: false,
            seaweed: true
        })
    );
    for case in Case::ALL.into_iter().filter(|case| case.owns().is_none()) {
        assert!(!case.named_only(), "{}", case.name());
    }
}

/// Asserts the bytes of the segment, the claim bodies and the path: a segment of 4,099 bytes that
/// no shift of 251 repeats, a claim with its deadline and a release without, and the path of a key
/// in the bucket.
#[test]
fn the_segment_the_claims_and_the_path_are_as_the_case_sends_them() {
    let bytes = segment();
    assert_eq!(bytes.len(), 4099);
    assert_eq!(&bytes[..3], [0, 1, 2]);
    assert_eq!(bytes[251], 0);
    assert_eq!(
        claim_body(2, true),
        "{\"prefix\":\"wb/p0/\",\"generation\":2,\"valid_for_ms\":600000}"
    );
    assert_eq!(
        claim_body(1, false),
        "{\"prefix\":\"wb/p0/\",\"generation\":1}"
    );
    assert_eq!(path_of(SEGMENT), "/cas/wb/p0/seg-1");
    assert!(SEGMENT.starts_with(PREFIX) && LATER.starts_with(PREFIX));
}

/// Asserts that `owner-reads` passes against a healthy pair that lands the held copy when the
/// upstream serves, noting that A answered at disk and then at hot, that B read the segment from
/// the upstream, and the peer reads; and that against a pair whose upstream does not land the held
/// copy B reads the segment from A over the peer channel, which the note says.
#[tokio::test]
async fn owner_reads_passes_and_says_where_b_read_the_segment() {
    let mut model = Model::healthy();
    let out = against(Case::OwnerReads, &mut model).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert_eq!(
        out.notes,
        [
            "A answered the segment at disk",
            "the copy of the segment was held at the upstream",
            "B answered the segment byte-exact",
            "B read the segment from the upstream (peer reads: record 0, tombstone 0, none 0, unreachable 0)",
            "A, holding no claim, answered a put at disk at hot",
        ]
    );
    assert_eq!(model.cluster.store[SEGMENT], segment());
    assert_eq!(model.cluster.store[LATER], segment());

    let mut model = Model::healthy();
    model.cluster.copy_stays_held = true;
    let out = against(Case::OwnerReads, &mut model).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert!(
        out.notes.contains(
            &"B read the segment from A over the peer channel (peer reads: record 2, tombstone 0, none 0, unreachable 0)"
                .to_owned()
        ),
        "{:?}",
        out.notes
    );
}

/// Asserts that a refused claim of A, a refused put at disk, a put answered at another level, a
/// stall that held no copy, a refused release and a refused claim of B each end the case with the
/// step named, and that a rig that fails a call ends it as a failure of the rig.
#[tokio::test]
async fn owner_reads_names_the_step_that_failed() {
    let mut model = Model::healthy();
    model.cluster.claim_refused = Some((1, 503));
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["the claim of A at generation 1: answered 503, not 200: refused"]
    );

    let mut model = Model::healthy();
    model.cluster.put_refused = Some((0, 500));
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["A's put of the segment at disk: answered 500, not 200: refused"]
    );

    let mut model = Model::healthy();
    model.cluster.claimed_level = Some("hot");
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["A answered the put at disk with the level Some(\"hot\"), not disk"]
    );

    let mut model = Model::healthy();
    model.cluster.unheld = true;
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["the upstream held no request for the copy of the segment within 60s"]
    );

    let mut model = Model::healthy();
    model.cluster.release_status = Some(500);
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["the release of A's claim: answered 500, not 200: refused"]
    );

    let mut model = Model::healthy();
    model.cluster.claim_refused = Some((2, 409));
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["the claim of B at generation 2: answered 409, not 200: refused"]
    );

    let mut model = Model::healthy();
    model.rig_fails = Some("call");
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["the claim of A at generation 1: call failed"]
    );

    let mut model = Model::healthy();
    model.rig_fails = Some("serve_as");
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(out.failures, ["the rig: serve_as failed"]);
}

/// Asserts the failures of the read on B: a segment that never comes (a 404, and a read that
/// cannot be made, each with the last answer), bytes that are not the segment's, a head that is
/// refused or names another length, a `/metricz` that is refused or shows no peer reads, a read of a
/// claimant that went unanswered; and the failures of the last put: refused, or answered at a level
/// but hot.
#[tokio::test]
async fn owner_reads_fails_a_read_on_b_that_is_not_the_segment_and_a_put_that_is_not_hot() {
    let mut model = Model::healthy();
    model.cluster.b_missing = true;
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures[0],
        "B did not answer the segment within 120s; the last answer answered 404: NoSuchKey"
    );

    let mut model = Model::healthy();
    model.cluster.b_errors = true;
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures[0],
        "B did not answer the segment within 120s; the last answer connection refused"
    );

    let mut model = Model::healthy();
    model.cluster.b_wrong = true;
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["B answered the segment with 4099 bytes that are not its 4099"]
    );

    let mut model = Model::healthy();
    model.cluster.head_status = Some(403);
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["B's head of the segment: answered 403, not 200: refused"]
    );

    let mut model = Model::healthy();
    model.cluster.head_length_off = true;
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["B's head of the segment has the content-length Some(\"4098\"), not 4099"]
    );

    let mut model = Model::healthy();
    model.cluster.metrics_status = Some(500);
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["B's /metricz: answered 500, not 200: refused"]
    );

    let mut model = Model::healthy();
    model.cluster.no_peer_metric = true;
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["B's /metricz does not show tierstore_peer_reads_total"]
    );

    let mut model = Model::healthy();
    model.cluster.peer_unreachable = true;
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["1 of B's reads of a claimant went unanswered"]
    );

    let mut model = Model::healthy();
    model.cluster.put_refused = Some((1, 503));
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["A's put at disk without a claim: answered 503, not 200: refused"]
    );

    let mut model = Model::healthy();
    model.cluster.unclaimed_level = Some("disk");
    let out = against(Case::OwnerReads, &mut model).await;
    assert_eq!(
        out.failures,
        ["A answered a put at disk, holding no claim, with the level Some(\"disk\"), not hot"]
    );
}

/// Asserts the model's own answers that the case does not ask while it passes: a claim of B at a
/// generation A holds is a conflict, a release of a generation the node does not hold is `409`, a
/// release by a node that holds nothing is `200`, a call that is none of the model's is `404`, a
/// node B's miss of a key nobody holds counts `none`, and a read of a held key under a stall is
/// an error.
#[tokio::test]
async fn the_model_of_the_nodes_answers_the_claims_and_the_reads_it_is_asked() {
    let mut model = Model::healthy();
    let (a, b) = (Target::Node(Member::A), Target::Node(Member::B));
    let claim = |generation| Call::post("/_tierstore/v1/claim", &claim_body(generation, true));
    assert_eq!(model.call(a, &claim(1)).await.unwrap().status, 200);
    assert_eq!(model.call(b, &claim(1)).await.unwrap().status, 409);
    let release = |generation| {
        Call::post(
            "/_tierstore/v1/claim/release",
            &claim_body(generation, false),
        )
    };
    assert_eq!(model.call(a, &release(2)).await.unwrap().status, 409);
    assert_eq!(model.call(b, &release(1)).await.unwrap().status, 200);
    assert_eq!(model.call(a, &release(1)).await.unwrap().status, 200);
    assert_eq!(
        model
            .call(a, &Call::post("/no/such", "{}"))
            .await
            .unwrap()
            .status,
        404
    );
    let missing = Call::get(&path_of("wb/p0/none"));
    assert_eq!(model.call(b, &missing).await.unwrap().status, 404);
    assert_eq!(model.cluster.reads, [0, 0, 1, 0]);
    model
        .serve_as(Serving::Stalled {
            prefix: "wb/".to_owned(),
        })
        .await
        .unwrap();
    let hung = model.call(b, &missing).await.unwrap_err();
    assert_eq!(
        hung,
        "the read of wb/p0/none is held by the stalled upstream"
    );
    let outside = model
        .call(a, &Call::put("/other/x", Vec::new()))
        .await
        .unwrap_err();
    assert_eq!(outside, "a put outside the bucket");
    let outside = model.call(b, &Call::get("/other/x")).await.unwrap_err();
    assert_eq!(outside, "a read outside the bucket");
    assert_eq!(model.stalled().await.unwrap(), 0);
}

/// Asserts that `claims-upstream` passes against a node that is ready, whose outbox is open and
/// whose probe object is gone, noting each, and that it removes what is at the upstream: the
/// keys in the bucket, which the model has two of, and the bucket.
#[tokio::test]
async fn claims_upstream_passes_when_the_node_is_ready_with_its_outbox_and_cleans_up() {
    let mut model = Model::healthy();
    model
        .cluster
        .store
        .insert("state/nodes/n/report/1".to_owned(), b"r".to_vec());
    model
        .cluster
        .store
        .insert("other/key".to_owned(), b"o".to_vec());
    let out = against(Case::ClaimsUpstream, &mut model).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert_eq!(
        out.notes,
        [
            "/readyz answered 200: ready read-cache",
            "the outbox opened: the node checked what the upstream does",
            "the probe object was deleted",
            "the bucket's 2 keys and the bucket were removed",
        ]
    );
    assert!(model.cluster.store.is_empty() && model.cluster.bucket_removed);
}

/// Asserts the failures of `claims-upstream`: a node never ready (after the case's wait, with
/// the bucket still removed), an outbox that is not open or whose call cannot be made, a probe object
/// left at the upstream, a listing that is refused (of the probe's prefix, and of the bucket), a
/// delete that is refused, a bucket that is not removed, and a bucket whose keys the deletes do not
/// remove.
#[tokio::test]
async fn claims_upstream_names_what_the_node_or_the_upstream_got_wrong() {
    let mut model = Model::healthy();
    model.ready = 503;
    let out = against(Case::ClaimsUpstream, &mut model).await;
    assert_eq!(
        out.failures,
        ["/readyz answered 503 for 60s: ready read-cache"]
    );
    assert!(model.cluster.bucket_removed);

    let mut model = Model::healthy();
    model.cluster.outbox_closed = true;
    let out = against(Case::ClaimsUpstream, &mut model).await;
    assert_eq!(
        out.failures,
        ["the outbox is not open: GET /_tierstore/v1/outbox answered 503: the outbox is not open"]
    );

    let mut model = Model::healthy();
    model
        .cluster
        .store
        .insert("state/probe/n".to_owned(), b"probe".to_vec());
    let out = against(Case::ClaimsUpstream, &mut model).await;
    assert_eq!(
        out.failures,
        ["the probe left [\"state/probe/n\"] at the upstream"]
    );

    let mut model = Model::healthy();
    model.cluster.listing_refused = Some((0, 403));
    let out = against(Case::ClaimsUpstream, &mut model).await;
    assert_eq!(
        out.failures,
        [
            "the listing of the probe's prefix answered 403: refused",
            "the listing of the bucket answered 403: refused"
        ]
    );

    let mut model = Model::healthy();
    model.cluster.listing_refused = Some((1, 500));
    model.cluster.store.insert("k".to_owned(), b"k".to_vec());
    let out = against(Case::ClaimsUpstream, &mut model).await;
    assert_eq!(
        out.failures,
        ["the listing of the bucket answered 500: refused"]
    );

    let mut model = Model::healthy();
    model.cluster.store.insert("k".to_owned(), b"k".to_vec());
    model.cluster.delete_status = Some(403);
    let out = against(Case::ClaimsUpstream, &mut model).await;
    assert_eq!(out.failures, ["the delete of k answered 403"]);

    let mut model = Model::healthy();
    model.cluster.bucket_status = Some(409);
    let out = against(Case::ClaimsUpstream, &mut model).await;
    assert_eq!(out.failures, ["the bucket was not removed: answered 409: "]);

    let mut model = Model::healthy();
    model.cluster.store.insert("k".to_owned(), b"k".to_vec());
    model.cluster.delete_keeps = true;
    let out = against(Case::ClaimsUpstream, &mut model).await;
    assert!(out.passed(), "{:?}", out.failures);
    assert!(
        out.notes
            .contains(&"the bucket's 8 keys and the bucket were removed".to_owned()),
        "{:?}",
        out.notes
    );

    let mut model = Model::healthy();
    model.rig_fails = Some("ready");
    let out = against(Case::ClaimsUpstream, &mut model).await;
    assert_eq!(out.failures, ["the rig: ready failed"]);

    let mut model = Model::healthy();
    model.rig_fails = Some("call");
    let out = against(Case::ClaimsUpstream, &mut model).await;
    assert_eq!(
        out.failures,
        [
            "GET /_tierstore/v1/outbox: call failed",
            "the listing of the probe's prefix: call failed",
            "the rig: call failed"
        ]
    );
}

/// Asserts the keys of a listing: each `<Key>` in order, the five XML entities of a name
/// resolved, and the keys before a `<Key>` that never closes.
#[test]
fn the_keys_of_a_listing_are_its_key_elements() {
    let xml = "<ListBucketResult><Contents><Key>a/b</Key><Size>1</Size></Contents>\
               <Contents><Key>x&amp;y&lt;z&gt;&quot;q&quot;&apos;</Key></Contents>\
               <Contents><Key>cut";
    assert_eq!(keys_of(xml), ["a/b", "x&y<z>\"q\"'"]);
    assert!(keys_of("<ListBucketResult></ListBucketResult>").is_empty());
}

/// Asserts the model's claims and reads that the cases do not reach: its holder claims again at
/// its generation and keeps the claim, the other node claims over it at a higher generation, and
/// node A reads the upstream alone, an object it has and a `404` for one it lacks, counting no
/// peer read.
#[test]
fn the_model_grants_a_holder_again_and_a_higher_generation_and_reads_on_a_from_the_upstream() {
    let mut model = super::cluster_model::ClusterModel::default();
    let claim = |generation| {
        let mut call = Call::new("POST", "/_tierstore/v1/claim");
        call.body = claim_body(generation, true).into_bytes();
        call
    };
    let status = |model: &mut super::cluster_model::ClusterModel, member, call: &Call| {
        model.call(Target::Node(member), call).unwrap().status
    };
    assert_eq!(status(&mut model, Member::A, &claim(1)), 200);
    assert_eq!(status(&mut model, Member::A, &claim(1)), 200, "its holder");
    assert_eq!(status(&mut model, Member::B, &claim(1)), 409, "not over it");
    assert_eq!(
        status(&mut model, Member::B, &claim(2)),
        200,
        "a higher one"
    );

    model.store.insert("wb/p0/k".to_owned(), b"bytes".to_vec());
    let found = model.call(Target::Node(Member::A), &Call::get(&path_of("wb/p0/k")));
    let found = found.unwrap();
    assert_eq!((found.status, found.body), (200, b"bytes".to_vec()));
    let missing = Call::get(&path_of("wb/p0/none"));
    assert_eq!(status(&mut model, Member::A, &missing), 404);
    assert_eq!(model.reads, [0, 0, 0, 0]);
}
