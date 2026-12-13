//! What the tests of the outbox calls and of `tierstore outbox` share: a node whose cache has an
//! outbox with a `state_prefix` (the keys under `wb/` open to write-behind), over an upstream that
//! the test writes to, served in process or on a loopback port.

use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::BodyExt as _;
use hyper::{Request, StatusCode};
use tierstore_limits::Manager;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::outbox_copier::CopierConfig;
use crate::server::auth::{sign, sign_as};
use crate::server::local_cache::testing::{Rig, wait_until};
use crate::server::outbox::files::{DirLaneFiles, LaneFiles};
use crate::server::outbox::lanes::LaneConfig;
use crate::server::outbox::node::{OpenPrefix, Ordered, Outbox, OutboxSettings};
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

/// The front of a node and its outbox, whose copier runs until the node is stopped.
pub(in crate::server) struct Node {
    pub(in crate::server) rig: Rig,
    pub(in crate::server) outbox: Arc<Outbox>,
    pub(in crate::server) server: Arc<Server>,
    pub(in crate::server) config: ServerConfig,
    halt: Arc<Notify>,
    running: JoinHandle<()>,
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
        };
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
            halt,
            running,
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
    }
}
