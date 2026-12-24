//! The puts of a proxy whose format is active (the format says `active`): every put, held or
//! streamed, presigned or the completion of a multipart upload, is made on the journal entry of its
//! key. The entry decides which of several puts of one key wins. The entry reconciler
//! (`EntryReconciler`, implemented in the library) copies the object to the cold tier, removes the
//! entry, and reaps the ones left behind by a proxy that departed. The binary starts entry
//! reconciliation when a round observes the active format with an epoch of 2 or more.
//!
//! A put, in order:
//!
//! 1. The proxy must be live (`Proxy::is_live`): else the put is refused with
//!    [`Error::Unavailable`], and nothing is read or written.
//! 2. The hot tier has the key: [`Error::AlreadyExists`], and no entry is made (a put of a key
//!    that exists is one request).
//! 3. The entry is created, create-only, as `(PUT, HELD)` owned by this proxy. If one exists, the
//!    put is refused: with [`Error::AlreadyExists`] when the entry is settled (pending or sealed)
//!    and a tier holds the key, and with [`Error::Unavailable`] otherwise (a put, delete or copy
//!    of the key is in flight). It looks again if the entry was gone in between, at most
//!    [`ProxyConfig::entry_rounds`](super::ProxyConfig::entry_rounds) times.
//! 4. Under the entry, the hot tier and the cold tier are asked once more, together. The first
//!    answer of the hot tier (step 2) may be stale by now: another put may have landed and been
//!    released since, and a put at `Full` would land in the cold tier beside it. A cold tier that
//!    cannot be asked is an [`Error::Unavailable`]: a new key is not accepted while it is down.
//! 5. The object lands, create-only: in the hot tier, or in the cold tier when the hot tier is
//!    full (a presigned put answers [`Error::SlowDown`] instead). The completion of a multipart
//!    upload lands in the tier that holds the upload (`uploads.rs`): the hot tier unless the upload
//!    was begun while it was full. A streamed put does not wait for step 4 to write its body: while
//!    the tiers are asked, the hot tier takes the body where no read finds it
//!    ([`Backend::stage_stream`](crate::Backend::stage_stream): a directory writes and syncs a
//!    temporary file), and the object is made only once both tiers said they do not hold the
//!    key; a refusal of step 4 drops what was written. The cold tier is written only after step 4.
//! 6. The entry becomes `(PUT, PENDING)`, which is the acknowledgement of the put. If the entry
//!    changed, the put is not acknowledged and touches nothing again. If the proxy is no longer
//!    live when the replace has answered, the put is not acknowledged either ([`Error::Unavailable`]),
//!    and the entry stays pending.
//!
//! The replace of step 6 and the removal of an entry (below) are tried again when the hot tier
//! fails them ambiguously ([`StepRetry`](super::StepRetry); `entry_retry.rs` says how). The put is
//! acknowledged only when a try is known to have landed, by the store's answer or by the nonce
//! of the entry read back.
//!
//! A put that fails before the object landed removes its entry and leaves nothing. A put whose
//! landing may have happened (the store did not answer) makes the entry pending all the same, and
//! fails, and the entry stays pending. A put that cannot reach the entry in any of its tries
//! leaves it held. Copying, removing and taking over such entries is the work of
//! `EntryReconciler`: it copies a pending one, finishes a held one once its owner has departed or
//! it has stood unchanged for `held_ttl`, and removes it.

use std::future::Future;
use std::pin::pin;

use bytes::Bytes;
use futures::future::{Either, select};
use tokio::sync::oneshot;

use super::put::Offered;
use super::{Inner, Level};
use crate::entry::{Created, Entry, EntryOp, EntryState, Outcome, Seen, Step, Take};
use crate::{Error, PartBody, PutAnswer};

/// Why an object did not land.
pub(super) enum Failed {
    /// Nothing landed, and nothing will: the put ends and its entry goes.
    Definite(Error),
    /// The store did not say whether the object landed: the entry is handed to the reconciler.
    Maybe(Error),
}

/// The answer of the proxy to a write the hot tier had no room for ([`Error::Full`]) and that it
/// does not take to the cold tier: [`Error::SlowDown`], which the S3 front answers 503 with
/// `Retry-After`. The hot tier makes room on its own (the proxy sends new keys to the cold tier
/// while it is full, and the reconciler copies its objects there and evicts them), so a retry
/// after a moment may succeed. A [`Error::Full`] of the cold tier is passed on as it is: the store
/// itself has no room, which the S3 front answers 507. Any other error is passed on.
pub(super) fn hot_full(error: Error) -> Error {
    match error {
        Error::Full(what) => Error::SlowDown(format!("the hot tier has no room: {what}")),
        other => other,
    }
}

/// Sorts the error of a landing: a store that did not answer may have written.
pub(super) fn landing(error: Error) -> Failed {
    match error {
        Error::Unavailable(_) | Error::Other(_) => Failed::Maybe(error),
        definite => Failed::Definite(definite),
    }
}

/// The word of the check of the tiers (step 4) to the landing of step 5, which runs beside it: a
/// landing writes ahead what nothing reads (the body of a staged put) and makes nothing visible
/// before [`Checked::passed`] has answered.
pub(super) struct Checked(pub(super) oneshot::Receiver<()>);

impl Checked {
    /// Waits until neither tier was found to hold the key. A check that refused ends the landing
    /// before this answers; a check that ended with no word is a refusal all the same.
    pub(super) async fn passed(self) -> Result<(), Failed> {
        self.0.await.map_err(|_| {
            let why = "the check of the tiers ended without an answer";
            Failed::Definite(Error::Other(why.to_owned()))
        })
    }
}

/// A refusal that a client retries.
pub(super) fn retry(key: &str, why: &str) -> Error {
    Error::Unavailable(format!("{why} for {key}; retry later"))
}

/// Whether a put may be answered "exists" from the heads of the tiers: the entry is settled.
fn is_settled(entry: &Entry) -> bool {
    matches!(
        (entry.op, entry.st),
        (_, EntryState::Sealed) | (EntryOp::Put | EntryOp::Cb, EntryState::Pending)
    )
}

impl Inner {
    /// Whether the hot tier has an object under `key`.
    async fn hot_has(&self, key: &str) -> Result<bool, Error> {
        match self.hot.head(key).await {
            Ok(_) => Ok(true),
            Err(Error::NotFound(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Whether the cold tier has an object under `key`; a cold tier that cannot be asked is
    /// [`Error::Unavailable`].
    async fn cold_has(&self, key: &str) -> Result<bool, Error> {
        match self.cold.head(key).await {
            Ok(_) => Ok(true),
            Err(Error::NotFound(_)) => Ok(false),
            Err(error @ Error::Unavailable(_)) => Err(error),
            Err(error) => Err(Error::Unavailable(format!(
                "the cold tier did not answer for {key}: {error}"
            ))),
        }
    }

    /// Fails with [`Error::Unavailable`] unless this proxy may destroy and acknowledge now.
    pub(super) fn require_live(&self, key: &str) -> Result<(), Error> {
        if self.heartbeat.deadline.allows_start() {
            Ok(())
        } else {
            Err(retry(key, "this proxy's registration is not live"))
        }
    }

    /// Takes the entry of `key` for a put, or says why the put is refused.
    async fn take_put(&self, key: &str) -> Result<Seen, Error> {
        for _ in 0..self.config.entry_rounds {
            match self.entries.create(key, Take::Put).await? {
                Created::Taken(seen) => return Ok(seen),
                Created::Exists => {}
            }
            let Some(found) = self.entries.read(key).await? else {
                continue;
            };
            if is_settled(&found.entry) && (self.hot_has(key).await? || self.cold_has(key).await?) {
                return Err(Error::AlreadyExists(key.to_owned()));
            }
            return Err(retry(key, "a put, delete or copy is in flight"));
        }
        Err(retry(key, "the entry keeps changing"))
    }

    /// Removes the entry of a put that ended before landing, if this proxy may still destroy:
    /// each try is cut when it has not answered within the margin, and a failed one is tried
    /// again. An entry that is left is taken by the reconciler once this proxy is gone or the entry
    /// has stood unchanged for `held_ttl`.
    async fn drop_entry(&self, key: &str, seen: &Seen) {
        let _ = self.release_retrying(key, seen).await;
    }

    /// The acknowledgement of a put: `(PUT, HELD, me)` to `(PUT, PENDING)`, if this proxy is still
    /// live and the entry is still the one it holds. Liveness is checked again once the replace
    /// has answered: a proxy that is no longer live then does not acknowledge, and the entry stays
    /// pending for the reconciler.
    async fn land_put(&self, key: &str, seen: &Seen) -> Result<(), Error> {
        let once = || async {
            if !self.heartbeat.deadline.is_live() {
                return Err(retry(key, "this proxy's registration is no longer live"));
            }
            self.entries.try_advance(seen, Step::LandPut).await
        };
        match self.advance_retrying(seen, once).await {
            Ok(Outcome::Done(_)) if !self.heartbeat.deadline.is_live() => Err(retry(
                key,
                "this proxy's registration stopped being live while the entry was written",
            )),
            Ok(Outcome::Done(_)) => Ok(()),
            Ok(Outcome::Lost | Outcome::Refused) => Err(retry(key, "the entry changed")),
            Err(error @ Error::Unavailable(_)) => Err(error),
            Err(error) => Err(retry(
                key,
                &format!("the entry could not be written: {error}"),
            )),
        }
    }

    /// A put of `key` on its entry whose object `land` writes. `land` runs under the entry, beside
    /// the check of the tiers, and makes the object only once its [`Checked`] says the tiers do not
    /// hold the key; it says what it wrote.
    pub(super) async fn put_on_entry<T, F, Fut>(&self, key: &str, land: F) -> Result<T, Error>
    where
        F: FnOnce(Checked) -> Fut,
        Fut: Future<Output = Result<T, Failed>>,
    {
        self.require_live(key)?;
        if self.hot_has(key).await? {
            return Err(Error::AlreadyExists(key.to_owned()));
        }
        // The entry is in the hot tier: one it has no room for is its fullness, not the store's.
        let seen = self.take_put(key).await.map_err(hot_full)?;
        let landed = self.land_checked(key, land).await;
        match landed {
            Ok(value) => self.land_put(key, &seen).await.map(|()| value),
            Err(Failed::Definite(error)) => {
                self.drop_entry(key, &seen).await;
                Err(error)
            }
            Err(Failed::Maybe(error)) => {
                let _ = self.land_put(key, &seen).await;
                Err(retry(
                    key,
                    &format!("the object may not have landed: {error}"),
                ))
            }
        }
    }

    /// Runs `land` beside the check of the tiers under the entry, and gives what it landed. A check
    /// that refuses ends the landing where it stands, so nothing it wrote ahead is made the object,
    /// and is the answer. A landing that ends before the check has answered failed before it needed
    /// the word (its body failed, or the tier was full); the check's refusal still comes first, as
    /// when the body was read only after the check.
    async fn land_checked<T, F, Fut>(&self, key: &str, land: F) -> Result<T, Failed>
    where
        F: FnOnce(Checked) -> Fut,
        Fut: Future<Output = Result<T, Failed>>,
    {
        let (pass, word) = oneshot::channel();
        let landing = pin!(land(Checked(word)));
        let checking = pin!(self.check_tiers(key));
        match select(checking, landing).await {
            Either::Left((checked, landing)) => {
                checked?;
                let _ = pass.send(());
                landing.await
            }
            Either::Right((landed, checking)) => {
                checking.await?;
                landed
            }
        }
    }

    /// Under the entry: neither tier holds the key. The two heads are asked together, since neither
    /// answer is needed to ask the other; the hot tier's answer is judged first, so the errors and
    /// the refusals are the ones of asking them one after the other.
    async fn check_tiers(&self, key: &str) -> Result<(), Failed> {
        let (hot, cold) = futures::join!(self.hot_has(key), self.cold_has(key));
        if hot.map_err(Failed::Definite)? {
            return Err(Failed::Definite(Error::AlreadyExists(key.to_owned())));
        }
        if cold.map_err(Failed::Definite)? {
            return Err(Failed::Definite(Error::AlreadyExists(key.to_owned())));
        }
        Ok(())
    }

    /// The put of a held body on its entry.
    pub(super) async fn put_held_on_entry(&self, key: &str, body: Bytes) -> Result<(), Error> {
        self.put_on_entry(key, |checked| async move {
            checked.passed().await?;
            match self.level().await {
                Level::Full => self.cold.put(key, body).await.map_err(landing),
                Level::Critical | Level::Open => match self.hot.put(key, body.clone()).await {
                    Err(Error::Full(_)) => {
                        self.latch_full();
                        self.cold.put(key, body).await.map_err(landing)
                    }
                    other => other.map_err(landing),
                },
            }
        })
        .await
    }

    /// The put of a streamed body on its entry; `hot_only` is a presigned put, which is never
    /// written to the cold tier. Gives what the hot tier's answer to the write says of the object
    /// (see [`Backend::put_stream_answered`]), or `None` when the object went to the cold tier or
    /// the hot tier's answer says nothing.
    pub(super) async fn put_streamed_on_entry(
        &self,
        key: &str,
        len: Option<u64>,
        body: PartBody<'_>,
        hot_only: bool,
    ) -> Result<Option<PutAnswer>, Error> {
        let offered = Offered::new(body);
        self.put_on_entry(key, |checked| async move {
            let full = || Failed::Definite(hot_full(Error::Full(key.to_owned())));
            if matches!(self.level().await, Level::Full) {
                if hot_only {
                    return Err(full());
                }
                checked.passed().await?;
                return self.land_cold(key, len, &offered).await;
            }
            // The body is written to the hot tier where nothing reads it while the tiers are
            // asked, and becomes the object only once they were found not to hold the key. A hot
            // tier that writes nothing ahead takes the body when the put is published.
            let staged = self.hot.stage_stream(key, len, offered.view(), false).await;
            let (hot, checked) = match staged {
                Ok(staged) => {
                    checked.passed().await?;
                    (staged.publish().await, None)
                }
                Err(error) => (Err(error), Some(checked)),
            };
            match hot {
                Err(Error::Full(_)) => {
                    self.latch_full();
                    if hot_only || offered.taken() > 0 {
                        return Err(full());
                    }
                    if let Some(checked) = checked {
                        checked.passed().await?;
                    }
                    self.land_cold(key, len, &offered).await
                }
                other => other.map_err(|error| self.sort(&offered, error)),
            }
        })
        .await
    }

    /// Lands the rest of a streamed body in the cold tier, once the tiers were found not to hold
    /// the key. The answer says nothing of the object: its tag is the cold tier's.
    async fn land_cold(
        &self,
        key: &str,
        len: Option<u64>,
        offered: &Offered<'_>,
    ) -> Result<Option<PutAnswer>, Failed> {
        let cold = self.cold.put_stream(key, len, offered.view()).await;
        cold.map(|()| None)
            .map_err(|error| self.sort(offered, error))
    }

    /// The error of a streamed landing: one that the body gave left nothing, and any other may
    /// have landed.
    pub(super) fn sort(&self, offered: &Offered<'_>, error: Error) -> Failed {
        if offered.failed() {
            Failed::Definite(error)
        } else {
            landing(error)
        }
    }
}
