//! [`CheckPacks`]: the fills of the update check's pack answered from memory, and every other key
//! handed to the read path's upstream.

use std::sync::Arc;

use bytes::Bytes;
use futures::StreamExt as _;
use tierstore_fetch_api::fake::{FakeObject, FakeUpstream};
use tierstore_fetch_api::ids::{ByteRange, Class, JobId, PackKey, Rank};
use tierstore_fetch_api::upstream::{
    GetRequest, Located, Location, PartResponse, Report, Upstream as _, UpstreamError,
};
use tierstore_format::ids::Generation;

use super::check::{CheckPacks, CheckUpstream, pack, pack_key};
use crate::server::local_cache::large::upstream::{STORE, generation_of, whole};
use crate::{Backend as _, MemoryBackend};

/// A part of `key` at `generation`: `len` bytes from `offset`.
fn part(key: &str, generation: Generation, offset: u64, len: u64) -> GetRequest {
    GetRequest {
        key: PackKey(key.to_owned()),
        source: whole(pack().len() as u64),
        range: ByteRange { offset, len },
        generation,
        class: Class::Demand,
        job: JobId(1),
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

/// The generation the read path's client of the cold store names for the tag the node's
/// [`CheckUpstream`] gives the check's pack.
async fn tagged_generation() -> Generation {
    let up = CheckUpstream::new(Arc::new(MemoryBackend::new()));
    generation_of(&up.head(&pack_key()).await.unwrap().tag)
}

/// Asserts that a `locate` of the check's pack is answered with its size, one source (the whole
/// of it) and the generation of the tag the node's [`CheckUpstream`] gives it, and that its parts
/// (a range inside it, its last byte, the whole of it) are its bytes of that generation, though
/// the upstream under it holds nothing and is never asked. Catches a read path that asks the cold
/// store for the check's pack: there is none there, and the tree of the check placed from its
/// manifest reads as an I/O error through the mount.
#[tokio::test]
async fn the_fills_of_the_check_pack_are_answered_from_memory() {
    let inner = Arc::new(FakeUpstream::new());
    let up = CheckPacks::new(inner.clone());
    let (bytes, key) = (pack(), pack_key());
    let size = bytes.len() as u64;
    let generation = tagged_generation().await;
    let expected = Location {
        generation,
        size: Some(size),
        sources: vec![whole(size)],
        conflicts: Vec::new(),
    };
    let located = up.locate(&PackKey(key.clone())).await.unwrap();
    assert_eq!(located, Located::Found(expected));
    for (offset, len) in [(2, 5), (size - 1, 1), (0, size)] {
        let answered = up.get(part(&key, generation, offset, len)).await.unwrap();
        assert_eq!(answered.generation, generation);
        let end = usize::try_from(offset + len).unwrap();
        let start = usize::try_from(offset).unwrap();
        assert_eq!(bytes_of(answered).await.unwrap(), bytes[start..end]);
    }
    assert!(inner.locates().is_empty(), "{:?}", inner.locates());
    assert!(inner.gets().is_empty(), "{:?}", inner.gets());
}

/// Asserts that a part of the check's pack of another generation is `PreconditionFailed` naming
/// the pack's own, and that a range not within the pack (past its end by one byte, empty, or
/// whose end overflows) is a transport failure that names the range and the pack's size, as the
/// cold store's client refuses them; none of them asks the upstream. Catches a part served of a
/// generation the fill did not pin, or bytes cut short without a failure.
#[tokio::test]
async fn a_part_of_another_generation_or_not_within_the_pack_is_refused() {
    let inner = Arc::new(FakeUpstream::new());
    let up = CheckPacks::new(inner.clone());
    let key = pack_key();
    let size = pack().len() as u64;
    let generation = tagged_generation().await;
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
            format!("the range {range:?} is not within the update check's pack of {size} bytes");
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
/// from it, a key that shares the check's prefix but is not its pack's is the upstream's
/// definitive miss, and a report on any key but the check's pack reaches it, while a report on the
/// check's pack is dropped. Catches a front that answers or hides a job's packs.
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
    let up = CheckPacks::new(inner.clone());

    assert_eq!(up.locate(&job).await.unwrap(), Located::Found(location));
    let answered = up.get(part(&job.0, generation, 4, 5)).await.unwrap();
    assert_eq!(bytes_of(answered).await.unwrap(), bytes[4..9]);
    let near = PackKey(format!("{}0", pack_key()));
    assert_eq!(up.locate(&near).await.unwrap(), Located::DefinitiveMiss);
    assert_eq!(inner.locates(), [job.clone(), near]);
    assert_eq!(inner.gets().len(), 1);

    let source = whole(size);
    let range = ByteRange { offset: 0, len: 1 };
    let check = PackKey(pack_key());
    up.report(&check, &source, range, Report::Bitrot).await;
    up.report(&job, &source, range, Report::Bitrot).await;
    assert_eq!(inner.reports(), [(job, source, range, Report::Bitrot)]);
}
