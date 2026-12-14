//! The part of the cases' model that the cases of write-behind ownership ask (`owner-reads`,
//! `claims-upstream`): two nodes that share an upstream, as they look from the calls the cases
//! send them, with a switch for each way a node can go wrong that a case is the test of.
//!
//! A claim is granted when no other node holds the prefix at the same or a higher generation, and
//! a release ends the holder's. A put of a key under the open prefix is answered at the level the
//! model has for a node that holds the claim (`disk`) or does not (`hot`); one under a stall of
//! the upstream is held until the upstream serves again, and then lands. A `GET` or `HEAD` on
//! the node that does not hold the claim reads the upstream; a key the upstream lacks and the
//! holder's copy still holds is read from the holder and counted as a `record` of the peer
//! reads, and any other missing key is counted `none`. `/metricz` shows the four peer reads.
//! The upstream answers the listing and the deletes of a bucket, as SeaweedFS does for the
//! case `claims-upstream`.

use std::collections::BTreeMap;

use objstore_s3::s3::fake::Serving;

use crate::rig::{Call, Member, Reply, Target};

/// The model of the nodes and their upstream (module docs); every switch is off in
/// [`ClusterModel::default`].
#[derive(Debug, Default)]
pub(crate) struct ClusterModel {
    /// The claim of the prefix: its generation and holder, none once released.
    holder: Option<(u64, Member)>,
    /// The objects of the upstream.
    pub store: BTreeMap<String, Vec<u8>>,
    /// The copies a stall of the upstream holds: key and bytes.
    pub held: Vec<(String, Vec<u8>)>,
    /// The prefix of the keys the upstream holds, when it stalls.
    stalling: Option<String>,
    /// The peer reads of node B: record, tombstone, none, unreachable.
    pub reads: [u64; 4],
    /// A claim at this generation is answered with this status.
    pub claim_refused: Option<(u64, u16)>,
    /// A release is answered with this status.
    pub release_status: Option<u16>,
    /// The puts after this many are answered with this status.
    pub put_refused: Option<(usize, u16)>,
    /// The puts taken so far.
    puts: usize,
    /// A stalled upstream holds no copy: a put under the stall lands.
    pub unheld: bool,
    /// The level a node that holds the claim answers a put at, when it is not `disk`.
    pub claimed_level: Option<&'static str>,
    /// The level a node that holds no claim answers a put at, when it is not `hot`.
    pub unclaimed_level: Option<&'static str>,
    /// An upstream that serves again does not land the copies it held: node B finds the segment
    /// only at the node that wrote it.
    pub copy_stays_held: bool,
    /// Node B answers the first byte of what it reads changed.
    pub b_wrong: bool,
    /// Node B answers every read 404.
    pub b_missing: bool,
    /// A read on node B fails to be made.
    pub b_errors: bool,
    /// A head is answered with this status.
    pub head_status: Option<u16>,
    /// A head names a content length one byte short.
    pub head_length_off: bool,
    /// `/metricz` is answered with this status.
    pub metrics_status: Option<u16>,
    /// `/metricz` shows no peer reads.
    pub no_peer_metric: bool,
    /// `/metricz` counts one read of a claimant that went unanswered.
    pub peer_unreachable: bool,
    /// The outbox of node A is not open: its `/_tierstore/v1/outbox` answers 503.
    pub outbox_closed: bool,
    /// The listings of the upstream after this many are answered with this status.
    pub listing_refused: Option<(usize, u16)>,
    /// The listings taken so far.
    listings: usize,
    /// The status the upstream answers a delete of a key with, when it is not 204.
    pub delete_status: Option<u16>,
    /// A delete of a key is answered 204 and the key stays.
    pub delete_keeps: bool,
    /// The status the upstream answers a delete of the bucket with, when it is not 204.
    pub bucket_status: Option<u16>,
    /// The bucket was removed.
    pub bucket_removed: bool,
}

/// An answer of `status` with the text `body`.
fn reply(status: u16, body: &str) -> Reply {
    Reply {
        status,
        body: body.as_bytes().to_vec(),
        ..Reply::default()
    }
}

/// The number after `"generation":` in the JSON `body` of a call.
fn generation_of(body: &[u8]) -> u64 {
    let text = String::from_utf8_lossy(body);
    text.split_once("\"generation\":")
        .map(|(_, rest)| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|digits| digits.parse().ok())
        .unwrap_or_default()
}

/// The key a path of a bucket names: after `/cas/`.
fn key_of(path: &str) -> Option<&str> {
    path.strip_prefix("/cas/")
}

impl ClusterModel {
    /// The upstream serves as `serving` says now: a stall holds the copies of its keys, and
    /// serving again lands what was held, unless the model keeps it held.
    pub(crate) fn serving(&mut self, serving: &Serving) {
        self.stalling = match serving {
            Serving::Stalled { prefix } => Some(prefix.clone()),
            Serving::All | Serving::Failing { .. } => None,
        };
        if self.stalling.is_none() && !self.copy_stays_held {
            for (key, bytes) in std::mem::take(&mut self.held) {
                self.store.insert(key, bytes);
            }
        }
    }

    /// Whether the upstream holds the requests for `key` now.
    fn stalls(&self, key: &str) -> bool {
        self.stalling
            .as_ref()
            .is_some_and(|prefix| key.starts_with(prefix.as_str()))
    }

    /// Answers `call` sent to `target`.
    pub(crate) fn call(&mut self, target: Target, call: &Call) -> Result<Reply, String> {
        match target {
            Target::Node(member) => self.node(member, call),
            Target::Upstream => Ok(self.upstream(call)),
        }
    }

    /// Whether `member` holds the claim.
    fn holds(&self, member: Member) -> bool {
        self.holder.is_some_and(|(_, holder)| holder == member)
    }

    fn node(&mut self, member: Member, call: &Call) -> Result<Reply, String> {
        let path = call.path.as_str();
        match (call.method.as_str(), path) {
            ("POST", "/_tierstore/v1/claim") => Ok(self.claim(member, &call.body)),
            ("POST", "/_tierstore/v1/claim/release") => Ok(self.release(member, &call.body)),
            ("GET", "/_tierstore/v1/outbox") => Ok(if self.outbox_closed {
                reply(503, "the outbox is not open")
            } else {
                reply(200, "{}")
            }),
            ("GET", "/metricz") => Ok(self.metrics()),
            ("PUT", _) => self.put(member, call),
            ("GET" | "HEAD", _) => self.read(member, call),
            _ => Ok(reply(404, "no such call")),
        }
    }

    fn claim(&mut self, member: Member, body: &[u8]) -> Reply {
        let generation = generation_of(body);
        if let Some((at, status)) = self.claim_refused
            && at == generation
        {
            return reply(status, "refused");
        }
        match self.holder {
            Some((held, holder)) if held >= generation && holder != member => {
                reply(409, "ClaimConflict")
            }
            _ => {
                self.holder = Some((generation, member));
                reply(200, &format!("{{\"generation\":{generation}}}"))
            }
        }
    }

    fn release(&mut self, member: Member, body: &[u8]) -> Reply {
        if let Some(status) = self.release_status {
            return reply(status, "refused");
        }
        let generation = generation_of(body);
        match self.holder {
            Some((held, holder)) if holder == member && held == generation => {
                self.holder = None;
                reply(200, &format!("{{\"unpassed\":{}}}", self.held.len()))
            }
            Some((_, holder)) if holder == member => reply(409, "NotClaimed"),
            _ => reply(200, "{\"unpassed\":0}"),
        }
    }

    fn put(&mut self, member: Member, call: &Call) -> Result<Reply, String> {
        self.puts += 1;
        if let Some((after, status)) = self.put_refused
            && self.puts > after
        {
            return Ok(reply(status, "refused"));
        }
        let key = key_of(&call.path).ok_or("a put outside the bucket")?;
        let level = if self.holds(member) {
            self.claimed_level.unwrap_or("disk")
        } else {
            self.unclaimed_level.unwrap_or("hot")
        };
        if self.stalls(key) && !self.unheld {
            self.held.push((key.to_owned(), call.body.clone()));
        } else {
            self.store.insert(key.to_owned(), call.body.clone());
        }
        let mut answer = reply(200, "");
        answer
            .headers
            .push(("x-tierstore-ack".to_owned(), level.to_owned()));
        Ok(answer)
    }

    fn read(&mut self, member: Member, call: &Call) -> Result<Reply, String> {
        let key = key_of(&call.path).ok_or("a read outside the bucket")?;
        if member == Member::B && self.b_errors {
            return Err("connection refused".to_owned());
        }
        if call.method == "HEAD"
            && let Some(status) = self.head_status
        {
            return Ok(reply(status, "refused"));
        }
        if self.stalls(key) {
            return Err(format!("the read of {key} is held by the stalled upstream"));
        }
        let mut found = self.store.get(key).cloned();
        if found.is_none() && member == Member::B {
            let peer = self.held.iter().find(|(held, _)| held == key);
            found = peer.map(|(_, bytes)| bytes.clone());
            self.reads[if found.is_some() { 0 } else { 2 }] += 1;
        }
        let Some(mut bytes) = found.filter(|_| !(member == Member::B && self.b_missing)) else {
            return Ok(reply(404, "NoSuchKey"));
        };
        if member == Member::B && self.b_wrong {
            bytes[0] ^= 1;
        }
        let mut answer = reply(200, "");
        let short = usize::from(self.head_length_off && call.method == "HEAD");
        let length = bytes.len().saturating_sub(short);
        answer
            .headers
            .push(("content-length".to_owned(), length.to_string()));
        if call.method == "GET" {
            answer.body = bytes;
        }
        Ok(answer)
    }

    fn metrics(&self) -> Reply {
        if let Some(status) = self.metrics_status {
            return reply(status, "refused");
        }
        if self.no_peer_metric {
            return reply(200, "tierstore_claims{state=\"held\"} 0\n");
        }
        let mut reads = self.reads;
        reads[3] += u64::from(self.peer_unreachable);
        let labels = ["record", "tombstone", "none", "unreachable"];
        let mut text = String::from("# TYPE tierstore_peer_reads_total counter\n");
        for (label, count) in labels.into_iter().zip(reads) {
            text.push_str(&format!(
                "tierstore_peer_reads_total{{outcome=\"{label}\"}} {count}\n"
            ));
        }
        reply(200, &text)
    }

    fn upstream(&mut self, call: &Call) -> Reply {
        match (call.method.as_str(), call.path.as_str()) {
            ("GET", "/cas") => {
                self.listings += 1;
                if let Some((after, status)) = self.listing_refused
                    && self.listings > after
                {
                    return reply(status, "refused");
                }
                let prefix = call
                    .query
                    .iter()
                    .find(|(name, _)| name == "prefix")
                    .map_or("", |(_, value)| value.as_str());
                let keys: String = (self.store.keys())
                    .filter(|key| key.starts_with(prefix))
                    .map(|key| format!("<Contents><Key>{key}</Key></Contents>"))
                    .collect();
                reply(200, &format!("<ListBucketResult>{keys}</ListBucketResult>"))
            }
            ("DELETE", "/cas") => {
                let status = self.bucket_status.unwrap_or(204);
                self.bucket_removed = status == 204;
                reply(status, "")
            }
            ("DELETE", path) => {
                if let Some(status) = self.delete_status {
                    return reply(status, "refused");
                }
                if let Some(key) = key_of(path).filter(|_| !self.delete_keeps) {
                    self.store.remove(key);
                }
                reply(204, "")
            }
            _ => reply(404, "no such call"),
        }
    }
}
