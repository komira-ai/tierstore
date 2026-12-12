//! The node's report (`docs/design/ack-levels.md`, section 9): what the node has not copied and what
//! it has lost, published to the upstream so that a node that is lost can be told by key.
//!
//! The report is a create-only object `<state_prefix>nodes/unclaimed/report/<n>`, `n` written in
//! 20 digits so that the listing order is the number order. [`report`] is the loop
//! [`Outbox::run`] runs beside the copier, for an outbox that has a `state_prefix`:
//!
//! 1. It reads the last report: the highest `n` listed under the node's report prefix, got, and
//!    read again after the copier's waits between attempts while the upstream fails. No report is
//!    the first start of the node.
//! 2. It checks the start (section 9): each record the last report lists among the oldest that
//!    the replay of the outbox did not find (and that is not below the replay's floor, where every
//!    record had passed) is lost `missing_at_start`; the losses the last report names are named
//!    again, not counted again, so a restart does not forget them.
//! 3. Then, at once and after each `report_interval` (by the outbox's sleeper), it writes the
//!    report if its content differs from that of the last one written or read: the records not
//!    passed (their count, bytes and the keys of the oldest `report_keys`), and the losses (their
//!    keys up to `report_keys`, and a count of the rest). The time of the report and the age of the
//!    oldest record do not count as a change. The report of number `n + 1` is put once the one of
//!    number `n` is, and the one before is deleted when it has landed (a failed delete is logged and
//!    left). A put that fails, or finds the number taken (a report of the same node written by
//!    another process, or by an earlier put whose answer was lost), is tried again at the next
//!    tick, at the number after; the report taken is left, and only the report this node wrote
//!    is deleted.
//!
//! The report is JSON, `format` 1. A reader ignores the fields it does not know, and the node
//! carries those of the last report it read, at the top level, into the reports it writes
//! (a later release's fields are not lost by this one). An outbox that has stopped, for a hand-over
//! of the cache lock or the loss of it, writes no more reports from the loop. A hand-over writes
//! one last report ([`last_report`]) after it has settled, so that the process that takes the lock
//! reads a report that names every loss of the old one and the records it left: the losses and
//! the passing since the loop's last report would else be known to no report. It is written only
//! if the loop has read the last report (the writer is shared with the loop and held for each
//! write, so the two do not race), in one attempt (a failed put is logged and the hand-over goes
//! on), and only if its content differs from the last shown. The outbox that lost the lock writes
//! none.

use std::future::pending;

use bytes::Bytes;
use futures::{StreamExt as _, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::node::{LostRecord, LostWhy, Outbox, View};
use crate::Error;
use crate::entry_reconciler::retry_delay;

/// The format of the report this release writes.
const FORMAT: u64 = 1;

/// The directory of the node's reports under the `state_prefix`, until the node claims of
/// `docs/design/write-behind-ownership.md` exist: a placeholder, so a `state_prefix` must be one
/// node's own. Slice C2 of that design replaces it with the id the node claimed.
const UNCLAIMED: &str = "unclaimed";

/// The digits of the number in a report's key.
const NUMBER_DIGITS: usize = 20;

/// A report, as it is written and read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Report {
    /// The format of the report.
    format: u64,
    /// The number of the report: the last digits of its key.
    n: u64,
    /// When the report was made, by the outbox's clock, in milliseconds.
    time_ms: u64,
    /// The records that have not passed.
    unpassed: Unpassed,
    /// The oldest records that have not passed, oldest first, at most `report_keys`.
    oldest: Vec<Entry>,
    /// The records that have not passed and are not listed.
    more_unpassed: u64,
    /// The records lost, at most `report_keys`.
    lost: Vec<Loss>,
    /// The losses not listed.
    more_lost: u64,
    /// The fields of a later release, which this one keeps and writes again.
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// What the records that have not passed come to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Unpassed {
    /// How many.
    records: u64,
    /// Their bodies, in bytes.
    bytes: u64,
    /// The age of the oldest, in milliseconds; none when there is none.
    oldest_age_ms: Option<u64>,
}

/// A record that has not passed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    /// Its sequence number.
    seq: u64,
    /// Its key.
    key: String,
}

/// A record lost.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Loss {
    /// Its sequence number.
    seq: u64,
    /// Its key.
    key: String,
    /// Why: one of the words of [`LostWhy::label`], or a word of a later release.
    why: String,
}

impl Report {
    /// The report number `n` at `time_ms` that shows `view`, with the fields of a later release in
    /// `extra`.
    fn of(n: u64, time_ms: u64, view: &View, extra: Map<String, Value>) -> Self {
        let listed = u64::try_from(view.oldest.len()).unwrap_or(u64::MAX);
        let oldest = view.oldest.iter().map(|(seq, key)| Entry {
            seq: *seq,
            key: key.clone(),
        });
        let lost = view.lost.iter().map(|record| Loss {
            seq: record.seq,
            key: record.key.clone(),
            why: record.why.label().to_owned(),
        });
        Self {
            format: FORMAT,
            n,
            time_ms,
            unpassed: Unpassed {
                records: view.records,
                bytes: view.bytes,
                oldest_age_ms: view.oldest_ms,
            },
            oldest: oldest.collect(),
            more_unpassed: view.records.saturating_sub(listed),
            lost: lost.collect(),
            more_lost: view.more_lost,
            extra,
        }
    }

    /// What the report shows: everything but the number, the time, the age of the oldest record
    /// and the fields of a later release.
    fn content(&self) -> impl PartialEq + '_ {
        let (records, bytes) = (self.unpassed.records, self.unpassed.bytes);
        (
            (self.format, records, bytes),
            (&self.oldest, self.more_unpassed),
            (&self.lost, self.more_lost),
        )
    }
}

/// The prefix of the keys of the node's reports under `state_prefix`.
pub(super) fn reports_of(state_prefix: &str) -> String {
    format!("{state_prefix}nodes/{UNCLAIMED}/report/")
}

/// The key of the report number `n` under `reports`.
pub(super) fn key_of(reports: &str, n: u64) -> String {
    format!("{reports}{n:0NUMBER_DIGITS$}")
}

/// The most bytes of a last report this release reads: 64 KiB, and 2 KiB for each of `report_keys`
/// (a report names at most that many oldest records and that many losses). A larger one is not
/// read; it is treated as one that does not read, and its number is kept.
fn last_report_bound(report_keys: usize) -> u64 {
    let keys = u64::try_from(report_keys).unwrap_or(u64::MAX);
    LAST_BASE_BYTES.saturating_add(keys.saturating_mul(LAST_KEY_BYTES))
}

/// The bytes of a last report besides its keys.
const LAST_BASE_BYTES: u64 = 64 * 1024;

/// The bytes a last report may have for each of `report_keys`.
const LAST_KEY_BYTES: u64 = 2 * 1024;

/// The most bytes (serialized) of a field of a later release that is carried; a larger one is
/// dropped, and logged, so a report does not grow without end.
const CARRIED_FIELD_BYTES: usize = 64 * 1024;

/// The number of the report `key` names under `reports`, if it names one: the prefix and 20
/// digits.
pub(super) fn number_of(reports: &str, key: &str) -> Option<u64> {
    let digits = key.strip_prefix(reports).unwrap_or(key);
    if digits.len() != NUMBER_DIGITS || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The last report of the node: its number, and the report if it reads.
struct Last {
    n: u64,
    report: Option<Report>,
}

impl Last {
    /// The report number `n` whose bytes are `bytes`: one that does not read as a report is
    /// logged, and leaves only its number.
    fn of(n: u64, bytes: &[u8]) -> Self {
        let report = serde_json::from_slice::<Report>(bytes).inspect_err(|error| {
            tracing::error!(
                "tierstore: outbox: the last report, number {n}, does not read ({error}): what it lists is not checked against the start"
            );
        });
        Self {
            n,
            report: report.ok(),
        }
    }
}

/// The report with the highest number under `reports`, or none. One larger than
/// [`last_report_bound`] (by its size in the listing) is not got: it leaves only its number.
async fn find(outbox: &Outbox, reports: &str) -> Result<Option<Last>, Error> {
    let upstream = outbox.upstream();
    let listed = upstream.list(reports).await?;
    let numbered = listed.iter().filter_map(|it| {
        let n = number_of(reports, &it.key)?;
        Some((n, it.size))
    });
    let Some((n, size)) = numbered.max_by_key(|(n, _)| *n) else {
        return Ok(None);
    };
    let bound = last_report_bound(outbox.report_keys());
    if size > bound {
        tracing::error!(
            "tierstore: outbox: the last report, number {n}, is {size} bytes, over the {bound} this node reads: it is not read, and what it lists is not checked against the start"
        );
        return Ok(Some(Last { n, report: None }));
    }
    let bytes = upstream.get(&key_of(reports, n), None).await?;
    Ok(Some(Last::of(n, &bytes)))
}

/// The last report of the node: read again, after the waits of the copier's retries, while the
/// upstream fails; none when the node has written none.
async fn read_last(outbox: &Outbox, reports: &str) -> Option<Last> {
    let (min, max) = outbox.retry_waits();
    let mut failures = 0_u32;
    loop {
        match find(outbox, reports).await {
            Ok(found) => return found,
            Err(error) => {
                failures = failures.saturating_add(1);
                tracing::warn!(
                    "tierstore: outbox: the last report under {reports} is not read yet: {error}"
                );
                outbox
                    .sleeper()
                    .sleep(retry_delay(min, max, failures))
                    .await;
            }
        }
    }
}

/// The start check (section 9): the records the last report lists that the replay lacks are lost
/// `missing_at_start`, and the losses it names are named again (those whose reason this release
/// does not know, and those it did not name, are carried as a count).
fn check_start(outbox: &Outbox, last: &Report) {
    let mut unnamed = last.more_lost;
    let mut carried = Vec::new();
    for loss in &last.lost {
        let Some(why) = LostWhy::parse(&loss.why) else {
            tracing::warn!(
                "tierstore: outbox: the last report names record {} of {} lost for {:?}, which this release does not know: it is counted among the losses not named",
                loss.seq,
                loss.key,
                loss.why
            );
            unnamed = unnamed.saturating_add(1);
            continue;
        };
        carried.push(LostRecord {
            seq: loss.seq,
            key: loss.key.clone(),
            why,
        });
    }
    outbox.carry_lost(carried, unnamed);
    let Some(replayed) = outbox.take_replayed() else {
        return;
    };
    let seen = |seq: u64| seq < replayed.floor || replayed.seqs.contains(&seq);
    let missing = last.oldest.iter().filter(|entry| !seen(entry.seq));
    let missing = missing.map(|entry| (entry.seq, entry.key.clone()));
    outbox.note_missing(missing.collect());
}

/// What the loop knows of the reports it has read and written; it is shared with the hand-over
/// ([`Outbox::writer`]) once the last report is read.
pub(super) struct Writer {
    /// The prefix of the keys of the node's reports.
    reports: String,
    /// The number of the next report to put.
    next: u64,
    /// The number of the report to delete once the next one lands.
    previous: Option<u64>,
    /// The last report read or written: what the next one is compared with.
    shown: Option<Report>,
    /// The fields of a later release in the last report read.
    carried: Map<String, Value>,
}

impl Writer {
    /// A writer that goes on after `last`.
    fn after(reports: String, last: Option<Last>) -> Self {
        let n = last.as_ref().map(|last| last.n);
        let mut report = last.and_then(|last| last.report);
        let mut carried = report
            .as_mut()
            .map(|report| std::mem::take(&mut report.extra))
            .unwrap_or_default();
        carried.retain(|name, value| {
            let size = value.to_string().len();
            let keep = size <= CARRIED_FIELD_BYTES;
            if !keep {
                tracing::error!(
                    "tierstore: outbox: the field {name:?} of the last report is {size} bytes, over the {CARRIED_FIELD_BYTES} this node carries: it is dropped"
                );
            }
            keep
        });
        Self {
            reports,
            next: n.map_or(1, |n| n.saturating_add(1)),
            previous: n,
            carried,
            shown: report,
        }
    }

    /// Puts the report of the outbox now, if it takes writes and the report differs from the last
    /// one shown.
    async fn tick(&mut self, outbox: &Outbox) {
        if outbox.takes_writes() {
            self.write(outbox).await;
        }
    }

    /// Puts the report of the outbox now, stopped or not, if it differs from the last one shown:
    /// one attempt.
    async fn write(&mut self, outbox: &Outbox) {
        let view = outbox.view(outbox.report_keys());
        let now = outbox.clock().now();
        let report = Report::of(self.next, now, &view, self.carried.clone());
        if self
            .shown
            .as_ref()
            .is_some_and(|shown| shown.content() == report.content())
        {
            return;
        }
        let n = self.next;
        match self.put(outbox, &report).await {
            Ok(()) => {
                self.shown = Some(report);
                self.next = n.saturating_add(1);
                self.delete_previous(outbox).await;
                self.previous = Some(n);
            }
            Err(Error::AlreadyExists(_)) => {
                self.next = n.saturating_add(1);
            }
            Err(error) => tracing::warn!(
                "tierstore: outbox: the report number {n} is not written yet: {error}"
            ),
        }
    }

    /// Puts `report` under its number, only if there is no object there.
    async fn put(&self, outbox: &Outbox, report: &Report) -> Result<(), Error> {
        let key = key_of(&self.reports, report.n);
        let body = serde_json::to_vec(report).unwrap_or_default();
        let len = u64::try_from(body.len()).ok();
        let body = stream::iter([Ok(Bytes::from(body))]).boxed();
        outbox.upstream().put_stream(&key, len, body).await
    }

    /// Deletes the report before the one that landed; a failed delete is logged and left.
    async fn delete_previous(&self, outbox: &Outbox) {
        let Some(n) = self.previous else {
            return;
        };
        let key = key_of(&self.reports, n);
        if let Err(error) = outbox.upstream().delete(&key).await {
            tracing::warn!(
                "tierstore: outbox: the report {key} before the last one is not deleted: {error}"
            );
        }
    }
}

/// The loop of the report (see the module): reads the last report, checks the start, and writes the
/// report at once and then after each `report_interval`. It does not end; an outbox with no
/// `state_prefix` has nothing to report, and waits for ever.
pub(super) async fn report(outbox: &Outbox) {
    let Some(state_prefix) = outbox.state_prefix() else {
        return pending().await;
    };
    let reports = reports_of(state_prefix);
    let last = read_last(outbox, &reports).await;
    if let Some(last) = last.as_ref().and_then(|last| last.report.as_ref()) {
        check_start(outbox, last);
    } else {
        drop(outbox.take_replayed());
    }
    *outbox.writer().lock().await = Some(Writer::after(reports, last));
    loop {
        if let Some(writer) = outbox.writer().lock().await.as_mut() {
            writer.tick(outbox).await;
        }
        outbox.sleeper().sleep(outbox.report_interval()).await;
    }
}

/// The last report of a hand-over (see the module): written after the outbox has settled, even
/// though it is stopped. Nothing is written before the loop has read the last report (there is no
/// writer yet, as for an outbox with no `state_prefix`).
pub(super) async fn last_report(outbox: &Outbox) {
    if let Some(writer) = outbox.writer().lock().await.as_mut() {
        writer.write(outbox).await;
    }
}
