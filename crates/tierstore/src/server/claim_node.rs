//! The node whose claims, puts and peer channel the black-box contract of
//! `docs/design/write-behind-ownership.md` (section 12.2, `tests/ownership_contract.rs`) drives: the
//! real S3 front over a local cache whose outbox has [`PREFIX`] open to write-behind under
//! claims, built from the text of a node's configuration file by the loader the binary uses, so
//! that `writers = "node"` in the file is what opens the prefix.
//!
//! It is a test's node, not a way to run one: it is not the `tierstore` binary, and nothing of
//! the process (its signals, its hand-over, its resource budgets) is in it. What a test injects
//! is what the contract needs to step: the upstream (the claim objects and the copies go to it),
//! the wall clock (what requests are signed and judged by), the clock the claims' deadlines run
//! on (a [`Mono`](crate::Mono) of its own for each node, so that nodes can run at rates a little
//! apart) and the [`Sleeper`] the copier, the report and the deadline of a read that asks the
//! claimants wait through.
//!
//! The node serves its S3 front in process: [`ClaimNode::send`] makes a request, signs it with
//! the node's full key ([`KEY_ID`], [`SECRET`]) and gives the answer, with no connection in it.
//! Its peer channel is served on a loopback socket the system picked (`peer_listen =
//! "127.0.0.1:0"`), signed with the peer key ([`PEER_ID`], [`PEER_SECRET`]), which [`ClaimNode::open`]
//! writes to the key file the node file names, with mode 0600, before it loads the file. `/metricz`
//! is [`ClaimNode::metricz`].
//!
//! [`node_file`] is the text of the node file a test starts from, for a node whose files are under
//! one directory; a test may change it, as long as it is the file of a cache node with an outbox
//! with a `state_prefix`.

use std::fmt;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use hyper::Request;
use sha2::{Digest as _, Sha256};
use tierstore_limits::Manager;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::server::auth::Signer;
use crate::server::config::{PerRun, Settings, settings_from_text};
use crate::server::local_cache::{LocalCache, SystemDisk};
use crate::server::outbox::claims::claim_key;
use crate::server::outbox::files::{DirLaneFiles, LaneFiles};
use crate::server::outbox::node::Outbox;
use crate::server::peer::{self, serve as serve_peer};
use crate::server::{Server, ServerConfig};
use crate::{Backend, Clock, Sleeper};

/// The prefix of the keys the node file opens to write-behind: the claimable prefixes are two
/// segments below it (`wb/<topic>/<partition>/`).
pub const PREFIX: &str = "wb/";

/// The bucket the node serves.
pub const BUCKET: &str = "contract";

/// The id of the node's full key.
pub const KEY_ID: &str = "AKIDCONTRACT";

/// The secret of the node's full key.
pub const SECRET: &str = "contract-secret-0123456789-abcdefghij";

/// The id of the peer key every node of a test signs the peer channel with.
pub const PEER_ID: &str = "AKIDCONTRACTPEER";

/// The secret of the peer key.
pub const PEER_SECRET: &str = "contract-peer-secret-0123456789-abcd";

/// The prefix of the keys of the upstream the node keeps its claims and its report under.
pub const STATE_PREFIX: &str = "state/";

/// The host the requests are signed for, which their signature covers.
const HOST: &str = "contract.local";

/// The name of the peer key file in the node's directory.
const PEER_KEY_FILE: &str = "peer-key";

/// What the node could not do.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ClaimNodeError {
    /// A key file could not be written.
    #[error("the key file {}: {source}", .path.display())]
    KeyFile {
        /// The path of the key file.
        path: PathBuf,
        /// What the system said.
        #[source]
        source: std::io::Error,
    },
    /// The loader refused the text of the node file.
    #[error("the node file: {0}")]
    Config(String),
    /// The text loads, but is not the file of a cache node with an outbox.
    #[error("the node file is not that of a cache node with [local_cache.outbox]")]
    NotAWritingCacheNode,
    /// The cache directory could not be opened.
    #[error("the cache in {}: {source}", .path.display())]
    Cache {
        /// The directory of the cache.
        path: PathBuf,
        /// What the system said.
        #[source]
        source: std::io::Error,
    },
    /// The outbox or its peer channel could not be opened.
    #[error("the outbox: {0}")]
    Outbox(String),
    /// A request could not be made and signed.
    #[error("{target} is no request: {message}")]
    Request {
        /// The path of the request.
        target: String,
        /// Why it is no request.
        message: String,
    },
}

/// What a node is given by the test that opens it: the injected parts of its world.
pub struct Wiring {
    /// The upstream: the node's cache reads and writes it, and the claim objects, the fence of
    /// generations and the report go to it directly.
    pub upstream: Arc<dyn Backend>,
    /// The wall clock: what requests are signed and judged by, and the outbox's times.
    pub clock: Arc<dyn Clock>,
    /// The clock the node's claims run their deadlines on.
    pub boot: Arc<dyn Clock>,
    /// What the copier, the report and the deadline of a read that asks the claimants wait
    /// through.
    pub sleeper: Arc<dyn Sleeper>,
}

impl fmt::Debug for Wiring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Wiring").finish_non_exhaustive()
    }
}

/// An answer of the front, read whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    /// The status.
    pub status: u16,
    /// The headers that have a text value, in the order the answer gave them.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl Reply {
    /// The value of the header `name` (lower case), if the answer has it.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        let found = self.headers.iter().find(|(have, _)| have == name);
        found.map(|(_, value)| value.as_str())
    }

    /// The body as text, with what is not UTF-8 replaced.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// The text of the node file of a node whose files are under `dir`: a cache node over a memory
/// cold store, writing through, with `wb/` open to write-behind (`writers = "node"`, two
/// segments of a key make a claimable prefix), an outbox with a `state_prefix` and a peer
/// channel on a loopback port the system picks, signed with the key file `dir/peer-key`.
/// `dir` must be a path that needs no escaping in a TOML string.
#[must_use]
pub fn node_file(dir: &Path) -> String {
    let dir = dir.display();
    format!(
        r#"
[[interface]]
type   = "s3"
params = {{ addresses = ["127.0.0.1:0"] }}

[server]
proxy_id        = "contract-node"
bucket          = "{BUCKET}"
access_key_file = "{dir}/access-key"

[local_cache]
path          = "{dir}/cache"
budget        = 1073741824
free_floor    = 0
write_through = true

[local_cache.outbox]
path         = "{dir}/outbox"
budget       = 1073741824
state_prefix = "{STATE_PREFIX}"
peer_listen  = "127.0.0.1:0"
peer_key_file = "{dir}/{PEER_KEY_FILE}"

[cold_store]
kind = "memory"

[[policy]]
prefix = "cas/"
cache  = true

[[policy]]
prefix         = "{PREFIX}"
writers        = "node"
claim_segments = 2
"#
    )
}

/// The key of the claim object of `prefix` in the upstream.
#[must_use]
pub fn claim_key_of(prefix: &str) -> String {
    claim_key(STATE_PREFIX, prefix)
}

/// The node: the S3 front over a cache whose outbox has [`PREFIX`] open, its copier, and its peer
/// channel, which run until [`ClaimNode::stop`] or the end of the value.
pub struct ClaimNode {
    server: Arc<Server>,
    config: ServerConfig,
    outbox: Arc<Outbox>,
    peer: Option<String>,
    halt: Arc<Notify>,
    running: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for ClaimNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaimNode")
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

/// Writes the key `(id, secret)` to `path` in the two-line form, readable by its owner alone.
fn write_key(path: &Path, id: &str, secret: &str) -> Result<(), ClaimNodeError> {
    let fail = |source| ClaimNodeError::KeyFile {
        path: path.to_path_buf(),
        source,
    };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(fail)?;
    file.write_all(format!("{id}\n{secret}\n").as_bytes())
        .map_err(fail)
}

impl ClaimNode {
    /// Opens the node of the file `text` (see [`node_file`]) whose files are under `dir`, with
    /// the world `wiring`, and runs its copier and its peer channel on the current runtime. The
    /// peer key file the text names is written first, as `dir/peer-key`. An outbox directory that
    /// is there is replayed, as a start of the process does it.
    ///
    /// # Errors
    /// [`ClaimNodeError::KeyFile`] when the peer key file cannot be written,
    /// [`ClaimNodeError::Config`] when the loader refuses `text`,
    /// [`ClaimNodeError::NotAWritingCacheNode`] when it is not a cache node's with an outbox,
    /// [`ClaimNodeError::Cache`] and [`ClaimNodeError::Outbox`] when the cache, the outbox or its
    /// peer channel cannot be opened.
    pub async fn open(dir: &Path, text: &str, wiring: Wiring) -> Result<Self, ClaimNodeError> {
        write_key(&dir.join(PEER_KEY_FILE), PEER_ID, PEER_SECRET)?;
        let loaded = settings_from_text(text, PerRun::default());
        let loaded = loaded.map_err(|error| ClaimNodeError::Config(error.to_string()))?;
        let Settings::Cache(loaded) = loaded else {
            return Err(ClaimNodeError::NotAWritingCacheNode);
        };
        let config = loaded.cache;
        let Some(mut settings) = config.outbox.clone() else {
            return Err(ClaimNodeError::NotAWritingCacheNode);
        };
        let path = config.path.clone();
        let opened = LocalCache::open(
            config,
            Arc::clone(&wiring.upstream),
            Arc::new(SystemDisk),
            Arc::clone(&wiring.clock),
        );
        let cache = opened.map_err(|source| ClaimNodeError::Cache { path, source })?;
        let channel = peer::open(&mut settings.peer)
            .await
            .map_err(|error| ClaimNodeError::Outbox(error.to_string()))?;
        let files: Arc<dyn LaneFiles> = Arc::new(DirLaneFiles::new(settings.path.clone()));
        let opened = Outbox::open(
            files,
            &settings,
            Arc::new(cache.clone()),
            Arc::clone(&wiring.clock),
            wiring.sleeper,
            Manager::unlimited(),
        );
        let outbox = opened.map_err(|error| ClaimNodeError::Outbox(error.to_string()))?;
        let outbox = Arc::new(outbox.with_claims(wiring.upstream, wiring.boot));
        outbox.peers().install(channel);
        // A cache opened here holds no lock and is read-write, and no outbox is attached to it
        // yet, so the outbox is attached whatever this says.
        let _ = cache.attach_outbox(Arc::clone(&outbox));
        let mut served = ServerConfig::new(BUCKET, KEY_ID, SECRET, Arc::clone(&wiring.clock));
        served.rate_clock = wiring.clock;
        served.cache = Some(cache.clone());
        served.cache_writes = true;
        let server = Server::new(Arc::new(cache.clone()), served.clone());
        let halt = Arc::new(Notify::new());
        let running = tokio::spawn({
            let (outbox, halt) = (Arc::clone(&outbox), Arc::clone(&halt));
            async move {
                tokio::select! {
                    () = outbox.run(&halt) => {}
                    () = serve_peer(&cache, &outbox) => {}
                }
            }
        });
        Ok(Self {
            server,
            config: served,
            peer: settings.peer.advertise,
            outbox,
            halt,
            running: Mutex::new(Some(running)),
        })
    }

    /// The id of the node, as its claim objects name it.
    #[must_use]
    pub fn id(&self) -> &str {
        self.outbox.claims().node()
    }

    /// The address its peer channel is served at, as its claim objects name it.
    #[must_use]
    pub fn peer(&self) -> Option<&str> {
        self.peer.as_deref()
    }

    /// Sends the request `method` of `uri` with the headers `extra` and `body`, signed with the
    /// node's full key at the time of the wall clock, to the front, and reads the whole answer,
    /// whatever its status.
    ///
    /// # Errors
    /// [`ClaimNodeError::Request`] when the arguments make no request.
    pub async fn send(
        &self,
        method: &str,
        uri: &str,
        extra: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Reply, ClaimNodeError> {
        let signer = Signer {
            host: HOST,
            region: &self.config.region,
            key: (KEY_ID, SECRET),
        };
        let payload = hex::encode(Sha256::digest(body));
        let now = self.config.clock.now();
        let signed = signer.request(now, (method, uri), extra, &payload, body);
        let request = signed.map_err(|error| ClaimNodeError::Request {
            target: uri.to_owned(),
            message: error.to_string(),
        })?;
        Ok(self.answer(request).await)
    }

    /// The text of `GET /metricz`.
    pub async fn metricz(&self) -> String {
        let request = Request::builder()
            .method("GET")
            .uri("/metricz")
            .body(Full::new(Bytes::new()));
        match request {
            Ok(request) => self.answer(request).await.text(),
            Err(error) => error.to_string(),
        }
    }

    /// What the front answers to `request`, read whole.
    async fn answer(&self, request: Request<Full<Bytes>>) -> Reply {
        let (parts, body) = self.server.handle(request).await.into_parts();
        // A body that ends unclean has no error to give here; what came before it is the answer.
        let bytes = body
            .collect()
            .await
            .map(|whole| whole.to_bytes())
            .unwrap_or_default();
        let headers = parts
            .headers
            .iter()
            .filter_map(|(name, value)| {
                let value = value.to_str().ok()?;
                Some((name.as_str().to_owned(), value.to_owned()))
            })
            .collect();
        Reply {
            status: parts.status.as_u16(),
            headers,
            body: bytes.to_vec(),
        }
    }

    /// Stops the copier and the peer channel as a stop of the process does, and waits for them.
    /// What the node holds of its outbox stays as it is: the front still answers, but nothing is
    /// copied.
    pub async fn stop(&self) {
        self.halt.notify_one();
        let running = self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(running) = running {
            let _ = running.await;
        }
    }
}

impl Drop for ClaimNode {
    fn drop(&mut self) {
        let running = self.running.get_mut();
        let running = running.unwrap_or_else(PoisonError::into_inner);
        if let Some(running) = running.take() {
            running.abort();
        }
    }
}
