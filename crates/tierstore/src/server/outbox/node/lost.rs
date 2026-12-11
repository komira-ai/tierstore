//! A failed sync (`docs/design/ack-levels.md` 6.2; slice 7 of section 16).
//!
//! A group commit whose sync fails fails every `disk` write of its round, and the lanes take no
//! record after it (the group commit, `outbox::commit`). After a failed `fdatasync` the kernel may
//! have dropped the file's dirty pages, so the records of each lane file whose sync failed are
//! suspect: the first writer told of the failure reads back every record of those files that has
//! not passed (the records since the file's last good sync are among them; those before it were
//! synced and read back as written) and checks it as a replay and a read do: its header and
//! trailer, their CRC, the trailer's sequence number, length and SHA-256, and its body's chunks.
//! It does so on the blocking thread of its commit, which finishes even if the writer goes away.
//!
//! A record that does not check is **lost on a live node**: named by key in the log, counted, taken
//! out of the copier (never sent) and out of the index, so a read no longer finds it (a record of
//! a key with an older record not yet passed leaves the index when that older one passes; until
//! then a read of the key finds the lost record, and fails its check). One whose copy is in flight
//! is left to that copy, which checks the bytes it sends and keeps a record whose bytes are not its
//! own (7.2). Those that check stay for the copier. From then on the outbox takes no write behind
//! until the process restarts (the module `bounds`).

use std::sync::atomic::Ordering;

use super::ledger::{LostRecord, LostWhy};
use super::{Held, Shared, take_out};
use crate::outbox_copier::{Copier, Seq};

/// A record read back after a failed sync that did not check.
struct Unread {
    seq: u64,
    key: String,
    why: String,
}

impl Shared {
    /// Reads back the records of the lane files whose sync failed, once (the first call after the
    /// failure; later calls do nothing), and loses those that do not check: logged by key,
    /// counted, out of `copier` and the index. One whose copy is in flight is left to it.
    pub(super) fn lose_unread(&self, copier: &Copier) {
        for Unread { seq, key, why } in self.read_back_failed() {
            if !copier.lose(Seq(seq)) {
                tracing::warn!(
                    "tierstore: outbox: record {seq} of {key} does not read back after a failed sync ({why}); its copy is in flight, and checks the bytes it sends"
                );
                continue;
            }
            self.ledger.lose(LostRecord {
                seq,
                key: key.clone(),
                why: LostWhy::SyncFailed,
            });
            tracing::error!(
                "tierstore: outbox: record {seq} of {key} is lost: a sync of its lane file failed, and it does not read back ({why})"
            );
            let mut state = self.state();
            state.passed.push(seq);
            take_out(&mut state);
        }
    }

    /// The records of the lane files whose sync failed that do not check, once (see
    /// [`Shared::lose_unread`]).
    fn read_back_failed(&self) -> Vec<Unread> {
        if self.checked.swap(true, Ordering::AcqRel) {
            return Vec::new();
        }
        // The lanes are there: a sync of theirs failed.
        self.lanes_now()
            .into_iter()
            .flat_map(|lanes| {
                let files = lanes.failed_files();
                let suspects: Vec<(u64, Held)> = {
                    let state = self.state();
                    let held = state.held.iter();
                    let in_failed = held.filter(|(_, held)| files.contains(&held.stored.at.file));
                    in_failed.map(|(seq, held)| (*seq, held.clone())).collect()
                };
                let checked = suspects.into_iter().filter_map(|(seq, held)| {
                    let why = lanes.check(&held.stored).err()?;
                    Some(Unread {
                        seq,
                        key: held.key,
                        why: why.to_string(),
                    })
                });
                checked.collect::<Vec<_>>()
            })
            .collect()
    }
}
