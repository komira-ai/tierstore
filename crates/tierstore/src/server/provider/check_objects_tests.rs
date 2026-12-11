//! [`CheckObjects`]: the update check's objects located and read from memory in front of the read
//! path's upstream, the manifest of the tree without one a definitive miss, and every other key
//! handed to the upstream.

use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt as _;
use tierstore_fetch_api::fake::{FakeObject, FakeUpstream};
use tierstore_fetch_api::ids::{ByteRange, Class, ClientId, PackKey, Rank};
use tierstore_fetch_api::upstream::{
    GetRequest, Located, Location, PartResponse, Report, Source, Upstream, UpstreamError,
};
use tierstore_format::ids::Generation;

use super::check::{CheckObjects, CheckUpstream, WITH_SIDECAR, WITHOUT_SIDECAR, pack, pack_key};
use crate::server::local_cache::large::upstream::{STORE, generation_of, whole};
use crate::{Backend as _, ContentAddressed, MemoryBackend};

/// A part of `key` at `generation`: `len` bytes from `offset`.
fn part(key: &str, generation: Generation, offset: u64, len: u64) -> GetRequest {
    GetRequest {
        key: PackKey(key.to_owned()),
        source: whole(pack().len() as u64),
        range: ByteRange { offset, len },
        generation,
        class: Class::Demand,
        client: ClientId(1),
        rank: Rank(0),
    }
}

/// Every byte of a part, or its first error.
async fn bytes_of(response: PartResponse) -> Result<Vec<u8>, UpstreamError> {
    let mut body = response.body;
    let mut bytes = Vec::new();
    while let Some(piece) = body.next().await {
        bytes.extend_from_slice(&piece?);
    }
    Ok(bytes)
}

/// The check's objects that are there: each key with its bytes (the pack, both lists, the one
/// manifest).
fn present() -> Vec<(String, Vec<u8>)> {
    vec![
        (pack_key(), pack()),
        (WITH_SIDECAR.key(), WITH_SIDECAR.list.to_vec()),
        (WITHOUT_SIDECAR.key(), WITHOUT_SIDECAR.list.to_vec()),
        (
            WITH_SIDECAR.sidecar_key(),
            WITH_SIDECAR.sidecar.unwrap().to_vec(),
        ),
    ]
}

/// The generation the read path's client of the cold store names for the tag the node's
/// [`CheckUpstream`] gives the object at `key`.
async fn tagged_generation(key: &str) -> Generation {
    let up = CheckUpstream::new(Arc::new(MemoryBackend::new()), &ContentAddressed::default());
    generation_of(&up.head(key).await.unwrap().tag)
}

/// Asserts that a `locate` of each of the check's objects that is there (the pack, both lists,
/// the one manifest) is found with its size, one source (the whole of it) and the generation of
/// the tag the node's [`CheckUpstream`] gives it, and that its parts (a range inside it, its last
/// byte, the whole of it) are its bytes of that generation, though the upstream under it holds
/// nothing and is never asked. Catches a read path that asks the cold store for the check's
/// objects: there are none there, so the cache finds no list of the check's trees, and the tree
/// placed from its manifest reads as an I/O error through the mount.
#[tokio::test]
async fn the_check_objects_are_located_and_read_from_memory() {
    let inner = Arc::new(FakeUpstream::new());
    let up = CheckObjects::new(inner.clone(), &ContentAddressed::default());
    for (key, bytes) in present() {
        let size = bytes.len() as u64;
        let generation = tagged_generation(&key).await;
        let expected = Location {
            generation,
            size: Some(size),
            sources: vec![whole(size)],
            conflicts: Vec::new(),
        };
        let located = up.locate(&PackKey(key.clone())).await.unwrap();
        assert_eq!(located, Located::Found(expected), "{key}");
        for (offset, len) in [(2, 5), (size - 1, 1), (0, size)] {
            let answered = up.get(part(&key, generation, offset, len)).await.unwrap();
            assert_eq!(answered.generation, generation, "{key}");
            let (start, end) = (
                usize::try_from(offset).unwrap(),
                usize::try_from(offset + len).unwrap(),
            );
            let read = bytes_of(answered).await.unwrap();
            assert_eq!(read, bytes[start..end], "{key}");
        }
    }
    assert!(inner.locates().is_empty(), "{:?}", inner.locates());
    assert!(inner.gets().is_empty(), "{:?}", inner.gets());
}

/// Asserts that the manifest of the tree without one is a definitive miss to `locate` and
/// `NotFound` to a part, as the cold store answers a key it does not hold, without asking the
/// upstream. Catches a tree without a manifest that is found to have one, or whose absence is
/// asked of the network.
#[tokio::test]
async fn the_manifest_of_the_tree_without_one_is_a_definitive_miss() {
    let inner = Arc::new(FakeUpstream::new());
    let up = CheckObjects::new(inner.clone(), &ContentAddressed::default());
    let key = WITHOUT_SIDECAR.sidecar_key();
    let located = up.locate(&PackKey(key.clone())).await.unwrap();
    assert_eq!(located, Located::DefinitiveMiss);
    let refused = up
        .get(part(&key, Generation([1; 16]), 0, 1))
        .await
        .unwrap_err();
    let expected = UpstreamError::NotFound {
        key: PackKey(key),
        device: STORE,
    };
    assert_eq!(refused, expected);
    assert!(inner.locates().is_empty(), "{:?}", inner.locates());
    assert!(inner.gets().is_empty(), "{:?}", inner.gets());
}

/// Asserts that a part of one of the check's objects of another generation is
/// `PreconditionFailed` naming the object's own, and that a range not within the object (past its
/// end by one byte, empty, or whose end overflows) is a transport failure that names the range and
/// the object's size, as the cold store's client refuses them; none of them asks the upstream.
/// Catches a part served of a generation the fill did not pin, or bytes cut short without a
/// failure.
#[tokio::test]
async fn a_part_of_another_generation_or_not_within_the_object_is_refused() {
    let inner = Arc::new(FakeUpstream::new());
    let up = CheckObjects::new(inner.clone(), &ContentAddressed::default());
    let key = pack_key();
    let size = pack().len() as u64;
    let generation = tagged_generation(&key).await;
    let other = Generation([7; 16]);
    let refused = up.get(part(&key, other, 0, size)).await.unwrap_err();
    let expected = UpstreamError::PreconditionFailed {
        key: PackKey(key.clone()),
        device: STORE,
        actual: Some(generation),
    };
    assert_eq!(refused, expected);
    for (offset, len) in [(size - 1, 2), (0, 0), (u64::MAX, 2)] {
        let refused = up
            .get(part(&key, generation, offset, len))
            .await
            .unwrap_err();
        let range = ByteRange { offset, len };
        let reason =
            format!("the range {range:?} is not within the update check's object of {size} bytes");
        let expected = UpstreamError::Transport {
            key: PackKey(key.clone()),
            device: STORE,
            reason,
        };
        assert_eq!(refused, expected);
    }
    assert!(inner.gets().is_empty(), "{:?}", inner.gets());
}

/// Asserts that every other key goes to the upstream unchanged: a job's pack is located and read
/// from it, a key that is the check's pack key and one more character is the upstream's
/// definitive miss, and a report on any key but the check's reaches it, while a report on one of
/// the check's keys (an object there, or the absent manifest) is dropped. Catches a front that
/// answers or hides a job's objects.
#[tokio::test]
async fn every_other_key_goes_to_the_upstream() {
    let inner = Arc::new(FakeUpstream::new());
    let job = PackKey("cas/pack/one".to_owned());
    let bytes = Bytes::from_static(b"the bytes of a job's pack");
    let size = bytes.len() as u64;
    let generation = Generation([3; 16]);
    let location = Location {
        generation,
        size: Some(size),
        sources: vec![whole(size)],
        conflicts: Vec::new(),
    };
    let object = FakeObject {
        generation,
        bytes: bytes.clone(),
        location: location.clone(),
    };
    inner.insert(job.clone(), object);
    let up = CheckObjects::new(inner.clone(), &ContentAddressed::default());

    assert_eq!(up.locate(&job).await.unwrap(), Located::Found(location));
    let answered = up.get(part(&job.0, generation, 4, 5)).await.unwrap();
    assert_eq!(bytes_of(answered).await.unwrap(), bytes[4..9]);
    let near = PackKey(format!("{}0", pack_key()));
    assert_eq!(up.locate(&near).await.unwrap(), Located::DefinitiveMiss);
    assert_eq!(inner.locates(), [job.clone(), near]);
    assert_eq!(inner.gets().len(), 1);

    let source = whole(size);
    let range = ByteRange { offset: 0, len: 1 };
    for check in [pack_key(), WITHOUT_SIDECAR.sidecar_key()] {
        up.report(&PackKey(check), &source, range, Report::Bitrot)
            .await;
    }
    up.report(&job, &source, range, Report::Bitrot).await;
    assert_eq!(inner.reports(), [(job, source, range, Report::Bitrot)]);
}

/// An upstream that keeps the class each key was located as of, and has no object: every
/// location is a definitive miss, every part not found, every report dropped.
#[derive(Default)]
struct Classes {
    located: std::sync::Mutex<Vec<(PackKey, Class)>>,
}

#[async_trait::async_trait]
impl Upstream for Classes {
    async fn locate(&self, key: &PackKey) -> Result<Located, UpstreamError> {
        self.locate_as(key, Class::Background).await
    }

    async fn locate_as(&self, key: &PackKey, class: Class) -> Result<Located, UpstreamError> {
        let mut located = self.located.lock().unwrap();
        located.push((key.clone(), class));
        Ok(Located::DefinitiveMiss)
    }

    async fn get(&self, req: GetRequest) -> Result<PartResponse, UpstreamError> {
        Err(UpstreamError::NotFound {
            key: req.key,
            device: STORE,
        })
    }

    async fn report(&self, _: &PackKey, _: &Source, _: ByteRange, _: Report) {}
}

/// Asserts that a key not the check's is located by the upstream as of the class it was asked
/// as of (`locate_as`), and as of `demand` by a plain `locate`; that the check's own objects are
/// located here whatever the class, the upstream not asked. Catches a front that drops the class
/// of a fill's `LOCATE`, so that the store's queue takes a read ahead of the job as one the job
/// waits for. Its part and report go to the upstream, which has nothing.
#[tokio::test]
async fn a_key_not_the_checks_is_located_as_of_the_class_asked() {
    let inner = Arc::new(Classes::default());
    let up = CheckObjects::new(inner.clone(), &ContentAddressed::default());
    let job = PackKey("cas/pack/two".to_owned());
    for class in [Class::Prepare, Class::Background] {
        assert_eq!(
            up.locate_as(&job, class).await.unwrap(),
            Located::DefinitiveMiss
        );
        let own = up.locate_as(&PackKey(pack_key()), class).await.unwrap();
        assert!(matches!(own, Located::Found(_)), "{own:?}");
    }
    up.locate(&job).await.unwrap();
    assert_eq!(
        *inner.located.lock().unwrap(),
        [
            (job.clone(), Class::Prepare),
            (job.clone(), Class::Background),
            (job.clone(), Class::Demand),
        ]
    );
    let missing = up.get(part(&job.0, Generation([1; 16]), 0, 1)).await;
    assert!(matches!(missing, Err(UpstreamError::NotFound { .. })));
    inner
        .report(
            &job,
            &whole(1),
            ByteRange { offset: 0, len: 1 },
            Report::Bitrot,
        )
        .await;
    assert_eq!(inner.locate(&job).await.unwrap(), Located::DefinitiveMiss);
}
