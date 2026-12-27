//! The marker that stays: a job declares the digest of its object with an empty
//! `<name>.sha256-<hex>.part` made by a plain create, which stays until the ingest finishes the
//! file, and commits by renaming `<name>.part` to `<name>`. The declaration so survives a hand-off
//! between two instances, and the ingest removes the marker when it stores, refuses or abandons the
//! file, or finds it gone.

use std::sync::{Arc, Mutex, PoisonError};

use super::store::Refusal;
use super::testing::{Bench, commit, commit_marked, mark, sha, stage};
use super::{ABANDONED_MS, GRACE_MS, Report};
use crate::Clock;
use crate::server::local_cache::testing::wait_until;

/// Asserts the hand-off: an instance that saw the marker and the staged bytes is stopped before the
/// commit, the job commits while no instance watches, and a second instance over the same root,
/// which saw no event of the declaration, stores the pack once the grace has passed rather than
/// refusing it, and removes the pack, its marker and its emptied directory.
#[tokio::test]
async fn a_pack_committed_during_a_hand_off_is_stored_from_its_marker() {
    let mut bench = Bench::new("ingest-marker-hand-off");
    let dir = bench.job("b1", "n1");
    bench.start().await;
    let bytes = b"committed in the hand-off window".to_vec();
    let marker = mark(&dir, "pack", sha(&bytes));
    let part = stage(&dir, "pack", &bytes);
    bench.scan("mark1").await;
    assert!(bench.quiet());
    bench.stop().await;
    std::fs::rename(&part, dir.join("pack")).unwrap();
    bench.clock.advance(GRACE_MS);
    bench.start().await;
    let key = "cas/b/b1/n1/pack".to_owned();
    assert_eq!(
        bench.outcome().await,
        Report::Stored {
            key: key.clone(),
            created: true
        }
    );
    assert_eq!(bench.object(&key).await, Some(bytes));
    assert!(!dir.join("pack").exists());
    assert!(!marker.exists());
    assert!(!dir.exists());
    bench.stop().await;
}

/// Asserts that a pack committed with its marker while an instance watches is stored, and that its
/// file, its marker and its emptied directory are removed.
#[tokio::test]
async fn a_pack_committed_with_its_marker_while_watched_is_stored() {
    let mut bench = Bench::new("ingest-marker-watched");
    let dir = bench.job("b1", "n1");
    bench.start().await;
    let bytes = b"committed under watch".to_vec();
    let marker = commit_marked(&dir, "pack", &bytes, sha(&bytes));
    assert_eq!(
        bench.outcome().await,
        Report::Stored {
            key: "cas/b/b1/n1/pack".to_owned(),
            created: true
        }
    );
    assert_eq!(bench.object("cas/b/b1/n1/pack").await, Some(bytes));
    assert!(!marker.exists());
    assert!(!dir.exists());
    bench.stop().await;
}

/// Asserts that a pack whose bytes are not the digest its marker declares is refused, nothing is
/// stored, and its file, its marker and its emptied directory are removed.
#[tokio::test]
async fn a_refused_pack_takes_its_marker_with_it() {
    let mut bench = Bench::new("ingest-marker-refused");
    let dir = bench.job("b1", "n1");
    bench.start().await;
    let marker = commit_marked(&dir, "pack", b"other bytes", sha(b"the declared bytes"));
    assert_eq!(
        bench.outcome().await,
        Report::Refused {
            key: "cas/b/b1/n1/pack".to_owned(),
            why: Refusal::NotItsDigest
        }
    );
    assert_eq!(bench.object("cas/b/b1/n1/pack").await, None);
    assert!(!dir.join("pack").exists());
    assert!(!marker.exists());
    assert!(!dir.exists());
    bench.stop().await;
}

/// Asserts that only the marker of the finished name goes: a second pack of the same directory,
/// whose marker is made and whose bytes are staged but not committed, keeps its marker and its
/// directory when the first is stored, and is stored when it is committed.
#[tokio::test]
async fn the_marker_of_another_name_stays_until_its_own_pack_is_finished() {
    let mut bench = Bench::new("ingest-marker-other-name");
    let dir = bench.job("b1", "n1");
    bench.start().await;
    let late = b"committed second".to_vec();
    let late_marker = mark(&dir, "late", sha(&late));
    let late_part = stage(&dir, "late", &late);
    let first = b"committed first".to_vec();
    let first_marker = commit_marked(&dir, "first", &first, sha(&first));
    assert_eq!(
        bench.outcome().await,
        Report::Stored {
            key: "cas/b/b1/n1/first".to_owned(),
            created: true
        }
    );
    assert!(!first_marker.exists());
    assert!(late_marker.exists());
    assert!(late_part.exists());
    std::fs::rename(&late_part, dir.join("late")).unwrap();
    assert_eq!(
        bench.outcome().await,
        Report::Stored {
            key: "cas/b/b1/n1/late".to_owned(),
            created: true
        }
    );
    assert!(!late_marker.exists());
    assert!(!dir.exists());
    bench.stop().await;
}

/// Asserts that a marker whose pack never comes, alone in its directory, is removed with the
/// directory once it has been unchanged for a day, and nothing is stored.
#[tokio::test]
async fn a_marker_whose_pack_never_comes_goes_with_its_abandoned_directory() {
    let mut bench = Bench::new("ingest-marker-abandoned");
    let dir = bench.job("b1", "n1");
    bench.start().await;
    let marker = mark(&dir, "pack", sha(b"never committed"));
    bench.scan("mark1").await;
    assert!(marker.exists());
    let changed = std::fs::metadata(&dir).unwrap().modified().unwrap();
    let changed = changed.duration_since(std::time::UNIX_EPOCH).unwrap();
    let changed = u64::try_from(changed.as_millis()).unwrap();
    bench.clock.set(changed + ABANDONED_MS + 1000);
    bench.scan("mark2").await;
    assert!(!marker.exists());
    assert!(!dir.exists());
    assert_eq!(bench.object("cas/b/b1/n1/pack").await, None);
    bench.stop().await;
}

/// A clock that removes one file the first time it is read after the file is named.
struct Vanishing {
    victim: Mutex<Option<std::path::PathBuf>>,
}

impl Clock for Vanishing {
    fn now(&self) -> u64 {
        let mut victim = self.victim.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(path) = victim.take() {
            std::fs::remove_file(path).unwrap();
        }
        0
    }
}

/// Asserts that a committed pack that is gone when its put opens it (finished by someone else)
/// has its marker removed, and then its emptied directory, with nothing stored.
#[tokio::test]
async fn a_pack_gone_before_its_put_takes_its_marker_and_directory() {
    let mut bench = Bench::new("ingest-marker-gone");
    let dir = bench.job("b1", "n1");
    let clock = Arc::new(Vanishing {
        victim: Mutex::new(None),
    });
    bench.spawn_clocked(bench.cache.clone(), clock.clone());
    bench.wait(|report| *report == Report::Watching).await;
    *clock.victim.lock().unwrap() = Some(dir.join("pack"));
    let bytes = b"gone at its put".to_vec();
    let marker = commit_marked(&dir, "pack", &bytes, sha(&bytes));
    bench.putting("cas/b/b1/n1/pack").await;
    wait_until("the marker of the gone pack is removed", || {
        !marker.exists()
    })
    .await;
    wait_until("its emptied directory is removed", || !dir.exists()).await;
    assert!(bench.quiet());
    assert_eq!(bench.object("cas/b/b1/n1/pack").await, None);
    bench.stop().await;
}

/// Asserts that a committed pack the first whole scan finds, gone when its put opens it, has its
/// put started, its marker removed and then its emptied directory, with nothing stored: as one an
/// event tells of. The pack is committed before the ingest starts, so that the scan is what finds
/// it on every system.
#[tokio::test]
async fn a_pack_a_scan_finds_gone_before_its_put_takes_its_marker_and_directory() {
    let mut bench = Bench::new("ingest-marker-gone-scan");
    let dir = bench.job("b1", "n1");
    let bytes = b"gone at its put".to_vec();
    let marker = commit_marked(&dir, "pack", &bytes, sha(&bytes));
    let clock = Arc::new(Vanishing {
        victim: Mutex::new(Some(dir.join("pack"))),
    });
    bench.spawn_clocked(bench.cache.clone(), clock);
    assert_eq!(
        bench.next().await,
        Report::Putting {
            key: "cas/b/b1/n1/pack".to_owned()
        }
    );
    wait_until("the marker of the gone pack is removed", || {
        !marker.exists()
    })
    .await;
    wait_until("its emptied directory is removed", || !dir.exists()).await;
    assert!(bench.quiet());
    assert_eq!(bench.object("cas/b/b1/n1/pack").await, None);
    bench.stop().await;
}

/// Asserts that the three renames are still taken beside the marker: a pack committed by them is
/// stored while another name of the same directory has its marker made and its bytes staged (the
/// marker stays), and that one is stored when it is committed, its marker and the directory then
/// removed.
#[tokio::test]
async fn the_three_renames_and_the_marker_are_taken_side_by_side() {
    let mut bench = Bench::new("ingest-marker-both");
    let dir = bench.job("b1", "n1");
    bench.start().await;
    let marked = b"a marker".to_vec();
    let marker = mark(&dir, "marked", sha(&marked));
    let part = stage(&dir, "marked", &marked);
    let renamed = b"three renames".to_vec();
    commit(&dir, "renamed", &renamed, sha(&renamed));
    assert_eq!(
        bench.outcome().await,
        Report::Stored {
            key: "cas/b/b1/n1/renamed".to_owned(),
            created: true
        }
    );
    assert!(marker.exists());
    std::fs::rename(&part, dir.join("marked")).unwrap();
    assert_eq!(
        bench.outcome().await,
        Report::Stored {
            key: "cas/b/b1/n1/marked".to_owned(),
            created: true
        }
    );
    assert_eq!(bench.object("cas/b/b1/n1/renamed").await, Some(renamed));
    assert_eq!(bench.object("cas/b/b1/n1/marked").await, Some(marked));
    assert!(!marker.exists());
    assert!(!dir.exists());
    bench.stop().await;
}

/// Asserts that a file the job put at the path while the put of the pack before it ran (a new inode
/// with the same bytes) keeps the marker when the first is stored, so that the next scan still
/// finds its declaration and puts it (the object there already: `created: false`), and only then
/// does the marker go, with the directory.
#[tokio::test]
async fn a_file_put_at_the_path_during_its_put_keeps_the_marker() {
    let mut bench = Bench::new("ingest-marker-replaced");
    let dir = bench.job("b1", "n1");
    bench.start().await;
    let held = bench.rig.disk.hold_writes();
    let first = b"the first pack".to_vec();
    let marker = commit_marked(&dir, "pack", &first, sha(&first));
    bench.putting("cas/b/b1/n1/pack").await;
    let part = stage(&dir, "pack", &first);
    std::fs::rename(&part, dir.join("pack")).unwrap();
    held.add_permits(1000);
    assert_eq!(
        bench.outcome().await,
        Report::Stored {
            key: "cas/b/b1/n1/pack".to_owned(),
            created: true
        }
    );
    assert_eq!(std::fs::read(dir.join("pack")).unwrap(), first);
    assert!(marker.exists());
    std::fs::create_dir_all(bench.root.join("cas/b/mark")).unwrap();
    assert_eq!(
        bench.outcome().await,
        Report::Stored {
            key: "cas/b/b1/n1/pack".to_owned(),
            created: false
        }
    );
    assert!(!dir.join("pack").exists());
    assert_eq!(bench.object("cas/b/b1/n1/pack").await, Some(first));
    assert!(!marker.exists());
    assert!(!dir.exists());
    bench.stop().await;
}
