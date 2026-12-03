use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt as _;
use tierstore::{
    Backend, BodyDigests, ByteRange, Error, MemoryBackend, PartBody, PutClaim, PutKind, Span,
    entry_key,
};

use super::{Class, ENTRIES, Recorder, Tier, TimingBackend};
use crate::clock::SteppingClock;

fn body(text: &'static str) -> Bytes {
    Bytes::from_static(text.as_bytes())
}

fn stream(text: &'static str) -> PartBody<'static> {
    futures::stream::once(std::future::ready(Ok(body(text)))).boxed()
}

fn wrapped(tier: Tier) -> (Arc<MemoryBackend>, Arc<Recorder>, TimingBackend) {
    let mem = Arc::new(MemoryBackend::new());
    let recorder = Recorder::new(Arc::new(SteppingClock::default()));
    recorder.enable();
    let timing = TimingBackend::new(mem.clone(), recorder.clone(), tier);
    (mem, recorder, timing)
}

fn count(recorder: &Recorder, class: Class) -> usize {
    recorder.durations(class).len()
}

/// Asserts that the keys of entries are what the classifier takes them to be: the prefix is the
/// one `entry_key` makes.
#[test]
fn the_entries_prefix_is_the_one_of_entry_keys() {
    assert!(entry_key("k").starts_with(ENTRIES));
}

/// Asserts that a call is passed on and not timed while the recorder is off, and that the clock is
/// not read then.
#[tokio::test]
async fn a_recorder_that_is_off_passes_calls_and_writes_nothing() {
    let recorder = Recorder::new(Arc::new(SteppingClock::default()));
    let timing = TimingBackend::new(Arc::new(MemoryBackend::new()), recorder.clone(), Tier::Hot);
    timing.put("k", body("v")).await.unwrap();
    assert_eq!(timing.get("k", None).await.unwrap(), body("v"));
    assert_eq!(recorder.counts(), vec![0; Class::ALL.len()]);
}

/// Asserts the class of each hot call: a HEAD, the tagged put and the conditional put of an
/// entry, the streamed put of an object, and the same calls on other keys, which are others.
#[tokio::test]
async fn hot_calls_are_told_apart_by_kind_and_key() {
    let (_mem, recorder, hot) = wrapped(Tier::Hot);
    let entry = entry_key("k");
    hot.put("k", body("v")).await.unwrap();
    hot.head("k").await.unwrap();
    let tag = hot.put_tagged(&entry, body("e")).await.unwrap();
    hot.put_tagged("t", body("e")).await.unwrap();
    hot.put_stream("s", Some(1), stream("v")).await.unwrap();
    hot.put_stream(&entry_key("s"), Some(1), stream("v"))
        .await
        .unwrap();
    hot.put_if_match(&entry, body("e2"), &tag).await.unwrap();
    hot.put_if_match("k", body("v2"), &hot.head("k").await.unwrap().tag)
        .await
        .unwrap();
    assert_eq!(count(&recorder, Class::HotHead), 2);
    assert_eq!(count(&recorder, Class::EntryCreate), 1);
    assert_eq!(count(&recorder, Class::Object), 1);
    assert_eq!(count(&recorder, Class::EntryAdvance), 1);
    // put, put_tagged of a non-entry, put_stream of an entry key, put_if_match of an object.
    assert_eq!(count(&recorder, Class::HotOther), 4);
    assert_eq!(count(&recorder, Class::ColdHead), 0);
    assert_eq!(count(&recorder, Class::ColdOther), 0);
}

/// Asserts that on the cold tier a HEAD is a cold HEAD and every other call is another cold call,
/// whatever the key.
#[tokio::test]
async fn cold_calls_are_heads_and_others() {
    let (_mem, recorder, cold) = wrapped(Tier::Cold);
    cold.put("k", body("v")).await.unwrap();
    cold.put_tagged(&entry_key("k"), body("v")).await.unwrap();
    cold.head("k").await.unwrap();
    assert_eq!(count(&recorder, Class::ColdHead), 1);
    assert_eq!(count(&recorder, Class::ColdOther), 2);
    assert_eq!(count(&recorder, Class::HotHead), 0);
}

/// Asserts that a call is timed from the clock's reading before it to the one after: the
/// stepping clock is read twice, ten microseconds apart.
#[tokio::test]
async fn a_call_is_timed_between_two_readings_of_the_clock() {
    let (_mem, recorder, hot) = wrapped(Tier::Hot);
    hot.put("k", body("v")).await.unwrap();
    assert_eq!(recorder.durations(Class::HotOther), vec![10]);
}

/// Asserts that every method of the backend is forwarded to the wrapped one (the data it answers
/// is the wrapped store's), and counted under its class, and that the answers of the settings
/// are the wrapped backend's.
#[tokio::test]
async fn every_call_reaches_the_wrapped_backend() {
    let (mem, recorder, hot) = wrapped(Tier::Hot);
    let mut calls = 0;
    assert_eq!(hot.needs_length(), mem.needs_length());
    assert_eq!(
        hot.refuses_held_key_after_body(),
        mem.refuses_held_key_after_body()
    );
    assert_eq!(hot.single_put_max(), mem.single_put_max());
    hot.put("a", body("va")).await.unwrap();
    hot.put_tagged("b", body("vb")).await.unwrap();
    hot.put_stream("c", None, stream("vc")).await.unwrap();
    hot.put_stream_tagged("d", None, stream("vd"))
        .await
        .unwrap();
    hot.put_stream_answered("e", None, stream("ve"), false)
        .await
        .unwrap();
    hot.put_stream_hot_only("f", None, stream("vf"))
        .await
        .unwrap();
    hot.stage_stream("s1", None, stream("v1"), false)
        .await
        .unwrap()
        .publish()
        .await
        .unwrap();
    assert_eq!(count(&recorder, Class::ObjectStage), 1);
    assert_eq!(count(&recorder, Class::ObjectPublish), 1);
    assert_eq!(mem.get("s1", None).await.unwrap(), body("v1"));
    hot.put_stream_digested(
        "g",
        None,
        stream("vg"),
        PutKind::Creates,
        BodyDigests::default(),
    )
    .await
    .unwrap();
    let claim = PutClaim::default();
    hot.put_stream_replacing("h", None, stream("vh"), &claim)
        .await
        .unwrap();
    calls += 10;
    let meta = hot.head("a").await.unwrap();
    assert!(hot.same_version(&meta, &meta));
    assert!(hot.tags_are_md5());
    let short = Arc::new(MemoryBackend::new().with_short_tags());
    let unread = Recorder::new(Arc::new(SteppingClock::default()));
    assert!(!TimingBackend::new(short, unread, Tier::Hot).tags_are_md5());
    calls += 1;
    let tag = mem.head("b").await.unwrap().tag;
    hot.put_if_match("b", body("vb2"), &tag).await.unwrap();
    let tag = mem.head("c").await.unwrap().tag;
    hot.put_stream_if_match("c", None, stream("vc2"), &tag)
        .await
        .unwrap();
    calls += 2;
    assert_eq!(hot.get("a", None).await.unwrap(), body("va"));
    let (got, _) = hot
        .get_tagged("a", Some(ByteRange::new(0, 1)))
        .await
        .unwrap();
    assert_eq!(got, body("v"));
    let mut read = hot.get_stream("a", None).await.unwrap();
    assert_eq!(read.next().await.unwrap().unwrap(), body("va"));
    let opened = hot.open_read("a", Some(Span::Suffix(1))).await;
    assert_eq!(
        opened.is_ok(),
        mem.open_read("a", Some(Span::Suffix(1))).await.is_ok()
    );
    calls += 4;
    assert_eq!(hot.list("").await.unwrap().len(), 9);
    calls += 1;
    hot.delete("a").await.unwrap();
    let tag = mem.head("b").await.unwrap().tag;
    hot.delete_if_match("b", &tag).await.unwrap();
    calls += 2;
    let id = hot.create_upload("u").await.unwrap();
    let part = hot.upload_part("u", &id, 1, stream("p1")).await.unwrap();
    let part2 = hot
        .upload_part_with_len("u", &id, 2, Some(2), stream("p2"))
        .await
        .unwrap();
    let listed = hot.list_parts("u", &id, None, 10).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(hot.list_uploads("", None, 10).await.unwrap().len(), 1);
    let parts = [(1, part), (2, part2)];
    let done = hot.complete_upload("u", &id, &parts).await.unwrap();
    assert_eq!(mem.get("u", None).await.unwrap(), body("p1p2"));
    let id = hot.create_upload("v").await.unwrap();
    let part = hot.upload_part("v", &id, 1, stream("q")).await.unwrap();
    let parts = [(1, part)];
    let conditional = hot.complete_upload_if_match("v", &id, &parts, &done).await;
    // An upload of `v` but no object `v`: the replacement by the tag finds nothing to replace,
    // and the wrapper passes that answer on as it is.
    assert_eq!(conditional, Err(Error::NotFound("v".to_owned())));
    assert!(mem.head("v").await.is_err());
    let id = hot.create_upload("w").await.unwrap();
    hot.abort_upload("w", &id).await.unwrap();
    calls += 11;
    let total: usize = recorder.counts().iter().sum();
    assert!(total >= calls, "{total} calls counted, {calls} made");
    assert_eq!(mem.get("c", None).await.unwrap(), body("vc2"));
}

/// Asserts that an error of the wrapped backend is the wrapper's answer, and is still timed.
#[tokio::test]
async fn an_error_is_passed_on_and_timed() {
    let (_mem, recorder, hot) = wrapped(Tier::Hot);
    let missing = hot.head("nothing").await;
    assert!(matches!(missing, Err(Error::NotFound(_))));
    assert_eq!(count(&recorder, Class::HotHead), 1);
}
