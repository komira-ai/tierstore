//! What the tests of the outbox calls and of `tierstore outbox` share: a node whose cache has an
//! outbox with a `state_prefix` (the keys under `wb/` open to write-behind), over an upstream that
//! the test writes to, served in process or on a loopback port.

use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use http_body_util::BodyExt as _;
use hyper::{Request, StatusCode};
use tierstore_limits::Manager;
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::outbox_copier::CopierConfig;
use crate::server::auth::{sign, sign_as};
use crate::server::local_cache::testing::{Rig, wait_until};
use crate::server::outbox::files::{DirLaneFiles, LaneFiles};
use crate::server::outbox::lanes::LaneConfig;
use crate::server::outbox::node::{OpenPrefix, Ordered, Outbox, OutboxSettings, PeerSettings};
use crate::server::peer::{Channel, serve as serve_peer};
use crate::server::testing::{BUCKET, KEY_ID, NOW, Never, Reply, SECRET};
use crate::server::{AccessKey, Server, ServerConfig};
use crate::{Backend, Clock, Sleeper};

/// The id and the secret of a read-only key of the node.
pub(in crate::server) const READER: (&str, &str) = ("AKIDREADER", "reader-secret-0123456789");

/// The prefix of the keys of the upstream the node's report is under.
pub(in crate::server) const STATE_PREFIX: &str = "state/";

/// The header that asks for a write to be answered at `disk`.
pub(in crate::server) const DISK: (&str, &str) = ("x-tierstore-ack", "disk");

/// The header that makes a put create-only.
pub(in crate::server) const CREATE: (&str, &str) = ("if-none-match", "*");

/// The server in front of the cache of `rig`, which takes writes and has the full key and the
/// key [`READER`] reads with, and its settings.
pub(in crate::server) fn front_of(rig: &Rig) -> (Arc<Server>, ServerConfig) {
    let mut config = ServerConfig::new(BUCKET, KEY_ID, SECRET, rig.clock.clone());
    config.rate_clock = rig.clock.clone();
    config.cache = Some(rig.cache.clone());
    config.cache_writes = true;
    config.read_only_keys = vec![AccessKey::new(READER.0, READER.1)];
    (
        Server::new(Arc::new(rig.cache.clone()), config.clone()),
        config,
    )
}

/// Serves `server` on a loopback port: its address, and the task that serves.
pub(in crate::server) async fn serve(server: &Arc<Server>) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let at = listener.local_addr().expect("an address");
    let server = Arc::clone(server);
    let serving = tokio::spawn(async move {
        let _ = server.serve(listener).await;
    });
    (at, serving)
}

/// The id and the secret of the peer key of the nodes of the tests, which a test that signs a
/// call of the peer channel signs with.
pub(in crate::server) const PEER_KEY: (&str, &str) = ("AKIDPEER", "peer-secret-0123456789");

/// A sleeper that waits for ever but for the sleeps of one length, which it holds until the test
/// releases them: the deadline of a read that asks the claimants (`peer_read_wait`), which the
/// test passes by hand.
pub(in crate::server) struct Deadline {
    length: Duration,
    open: watch::Sender<bool>,
    waiting: AtomicUsize,
}

impl Deadline {
    /// A sleeper that holds the sleeps of `length`.
    pub(in crate::server) fn holding(length: Duration) -> Arc<Self> {
        Arc::new(Self {
            length,
            open: watch::channel(false).0,
            waiting: AtomicUsize::new(0),
        })
    }

    /// Lets the sleeps of its length end, those that wait now and those that come.
    pub(in crate::server) fn release(&self) {
        self.open.send_replace(true);
    }

    /// Holds the sleeps of its length again, after a release.
    pub(in crate::server) fn hold(&self) {
        self.open.send_replace(false);
    }

    /// How many sleeps of its length have begun.
    pub(in crate::server) fn begun(&self) -> usize {
        self.waiting.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Sleeper for Deadline {
    async fn sleep(&self, duration: Duration) {
        if duration != self.length {
            std::future::pending::<()>().await;
        }
        let mut open = self.open.subscribe();
        let _ = self.waiting.fetch_add(1, Ordering::SeqCst);
        let _ = open.wait_for(|open| *open).await;
    }
}

/// The front of a node and its outbox, whose copier runs until the node is stopped.
pub(in crate::server) struct Node {
    pub(in crate::server) rig: Rig,
    pub(in crate::server) outbox: Arc<Outbox>,
    pub(in crate::server) server: Arc<Server>,
    pub(in crate::server) config: ServerConfig,
    /// The address its peer channel is served at, if it serves one.
    pub(in crate::server) peer: Option<SocketAddr>,
    halt: Arc<Notify>,
    running: JoinHandle<()>,
    peering: Option<JoinHandle<()>>,
}

impl Node {
    /// A node of the scratch directory `name`, with a `state_prefix` and `wb/` open to write-behind,
    /// whose waits never end, at the time [`NOW`].
    pub(in crate::server) fn start(name: &str) -> Self {
        Self::started(Rig::writing(name), Arc::new(Never), |_| {})
    }

    /// The node over the rig `rig`, whose copier and barriers wait through `sleeper`, with the
    /// settings of its outbox changed by `change`.
    pub(in crate::server) fn started(
        rig: Rig,
        sleeper: Arc<dyn Sleeper>,
        change: impl FnOnce(&mut OutboxSettings),
    ) -> Self {
        Self::claiming(rig, sleeper, change, None)
    }

    /// [`Node::started`], whose outbox keeps its claim objects in the store and its deadlines on
    /// the clock of `claims`, if it is given.
    pub(in crate::server) fn claiming(
        rig: Rig,
        sleeper: Arc<dyn Sleeper>,
        change: impl FnOnce(&mut OutboxSettings),
        claims: Option<(Arc<dyn Backend>, Arc<dyn Clock>)>,
    ) -> Self {
        Self::built(rig, sleeper, change, claims, false)
    }

    /// [`Node::claiming`], whose outbox also holds the peer key [`PEER_KEY`] and serves its peer
    /// channel on a loopback port the system picked, which its claim objects name as its `peer`
    /// ([`Node::peer`]). `change` may change the peer settings too (`settings.peer`).
    pub(in crate::server) fn peering(
        rig: Rig,
        sleeper: Arc<dyn Sleeper>,
        change: impl FnOnce(&mut OutboxSettings),
        claims: Option<(Arc<dyn Backend>, Arc<dyn Clock>)>,
    ) -> Self {
        Self::built(rig, sleeper, change, claims, true)
    }

    /// The node of [`Node::claiming`], with the peer channel of [`Node::peering`] if `peering`.
    fn built(
        rig: Rig,
        sleeper: Arc<dyn Sleeper>,
        change: impl FnOnce(&mut OutboxSettings),
        claims: Option<(Arc<dyn Backend>, Arc<dyn Clock>)>,
        peering: bool,
    ) -> Self {
        rig.clock.set(NOW);
        let wb = "wb/".to_owned();
        let mut settings = OutboxSettings {
            path: rig.dir.path().join("outbox"),
            budget: 1 << 30,
            high_water: 80,
            max_age: Duration::from_secs(60),
            lanes: LaneConfig {
                lanes: NonZeroUsize::MIN.saturating_add(1),
                lane_bytes: 1 << 20,
            },
            copier: CopierConfig {
                copy_parallel: NonZeroUsize::MIN,
                retry_min: Duration::from_millis(1),
                retry_max: Duration::from_millis(1),
                max_records: NonZeroUsize::MIN.saturating_add(99),
            },
            open: vec![OpenPrefix {
                prefix: wb.clone(),
                order: None,
                claim_segments: None,
            }],
            barrier_wait: OutboxSettings::BARRIER_WAIT,
            ordered: vec![Ordered {
                prefix: wb,
                order: None,
            }],
            state_prefix: Some(STATE_PREFIX.to_owned()),
            report_interval: OutboxSettings::REPORT_INTERVAL,
            report_keys: OutboxSettings::REPORT_KEYS,
            earlier_max: OutboxSettings::EARLIER_MAX,
            peer: PeerSettings::default(),
        };
        let bound = peering.then(|| {
            let socket = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
            socket.set_nonblocking(true).expect("a non-blocking socket");
            let at = socket.local_addr().expect("an address");
            settings.peer.listen = Some(at);
            settings.peer.advertise = Some(at.to_string());
            (TcpListener::from_std(socket).expect("a listener"), at)
        });
        change(&mut settings);
        let files: Arc<dyn LaneFiles> = Arc::new(DirLaneFiles::new(settings.path.clone()));
        let upstream: Arc<dyn Backend> = Arc::new(rig.cache.clone());
        let opened = Outbox::open(
            files,
            &settings,
            upstream,
            rig.clock.clone(),
            sleeper,
            Manager::unlimited(),
        );
        let mut outbox = opened.expect("an outbox");
        if let Some((store, boot)) = claims {
            outbox = outbox.with_claims(store, boot);
        }
        let outbox = Arc::new(outbox);
        assert!(rig.cache.attach_outbox(Arc::clone(&outbox)));
        let (peer, peering) = match bound {
            Some((listener, at)) => {
                let key = (PEER_KEY.0.to_owned(), PEER_KEY.1.to_owned());
                outbox.peers().install(Channel {
                    key: Some(key),
                    listener: Some(listener),
                });
                let (cache, outbox) = (rig.cache.clone(), Arc::clone(&outbox));
                let serving = tokio::spawn(async move { serve_peer(&cache, &outbox).await });
                (Some(at), Some(serving))
            }
            None => (None, None),
        };
        let (server, config) = front_of(&rig);
        let halt = Arc::new(Notify::new());
        let running = tokio::spawn({
            let (outbox, halt) = (Arc::clone(&outbox), Arc::clone(&halt));
            async move { outbox.run(&halt).await }
        });
        Self {
            rig,
            outbox,
            server,
            config,
            peer,
            halt,
            running,
            peering,
        }
    }

    /// What the server answers to `request`.
    pub(in crate::server) async fn answer<B>(&self, request: Request<B>) -> Reply
    where
        B: hyper::body::Body + Send,
        B::Data: Send,
        B::Error: Into<crate::server::request::BoxError>,
    {
        let response = self.server.handle(request).await;
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.expect("a whole body").to_bytes();
        Reply {
            status: parts.status,
            headers: parts.headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    /// A call of the path `path`, signed with the full key.
    pub(in crate::server) async fn call(&self, method: &str, path: &str, body: &[u8]) -> Reply {
        self.answer(sign(&self.config, method, path, &[], body))
            .await
    }

    /// A call of the path `path`, signed with the key `key`.
    pub(in crate::server) async fn call_as(
        &self,
        key: (&str, &str),
        method: &str,
        path: &str,
        body: &[u8],
    ) -> Reply {
        self.answer(sign_as(&self.config, key, method, path, &[], body))
            .await
    }

    /// A put of `key` with `extra` headers, answered.
    pub(in crate::server) async fn put(
        &self,
        key: &str,
        extra: &[(&str, &str)],
        body: &[u8],
    ) -> Reply {
        let uri = format!("/{BUCKET}/{key}");
        let request = sign(&self.config, "PUT", &uri, extra, body);
        let reply = self.answer(request).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply
    }

    /// A create-only put of `key` at `disk` of a key the upstream holds with other bytes: its
    /// record is kept as a conflict. Gives its sequence number.
    pub(in crate::server) async fn conflict(&self, key: &str) -> u64 {
        let before = self.outbox.kept().len();
        self.rig.put(key, b"other bytes").await;
        self.put(key, &[DISK, CREATE], b"mine").await;
        wait_until("the record is kept", || self.outbox.kept().len() > before).await;
        let kept = self.outbox.kept();
        let record = kept.iter().find(|record| record.key == key);
        record.expect("the kept record").seq.0
    }

    /// Serves the node on a loopback port: its address, and the task that serves.
    pub(in crate::server) async fn serve(&self) -> (SocketAddr, JoinHandle<()>) {
        serve(&self.server).await
    }

    /// Stops the copier as a stop does.
    pub(in crate::server) async fn stop(self) {
        self.halt.notify_one();
        self.running.await.expect("the copier stops");
        if let Some(serving) = self.peering {
            serving.abort();
        }
    }
}
