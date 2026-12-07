//! What the tests of the locks, the collector and the delete share: a store in memory that logs
//! every call with the time of its clock and answers as its rules say, a clock that runs with
//! tokio's paused time and can jump, random numbers a test chooses, folders made into trees, and a
//! put and a collection run as the verb runs them.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use objstore_s3::{
    BodyStream, KeyPrefix, ListPage, ListToken, ObjectInfo, ObjectKey, ObjectStoreError, gather,
};
use tierstore_testkit::dir::TestDir;
use tokio::sync::Notify;

use super::tree_gc::{Collector, GcError, Plan};
use super::tree_lock::{Dice, Holder, Kind};
use super::tree_put::{Done, PutError, Sender, TreeStore};
use crate::{Clock, ContentAddressed, ContentHash, FolderTree, TokioSleeper, tree_from_folder};

/// A minute, in milliseconds.
pub(super) const MINUTE: u64 = 60_000;

/// The smallest file sent as a whole object.
pub(super) const WHOLE: usize = 4 << 20;

/// The private folder of the tests' store.
pub(super) fn cas() -> ContentAddressed {
    ContentAddressed::new("cas/", ContentHash::Sha256).unwrap()
}

/// A call to the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Call {
    Head,
    Create,
    Remove,
    List,
    Read,
}

/// A call as the store logged it: its kind, its key (or prefix), its answer and the time on the
/// store's clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Logged {
    pub call: Call,
    pub key: String,
    pub status: u16,
    pub at: u64,
}

/// A refusal the store answers: the calls `call` of a key under `prefix`, after the first `skip`
/// of them, are answered `status`, `times` times (none: always).
#[derive(Clone, Debug)]
pub(super) struct Rule {
    pub call: Call,
    pub prefix: String,
    pub status: u16,
    pub skip: usize,
    pub times: Option<usize>,
}

impl Rule {
    /// Every call `call` under `prefix` answered `status`.
    pub(super) fn always(call: Call, prefix: &str, status: u16) -> Self {
        Self {
            call,
            prefix: prefix.to_owned(),
            status,
            skip: 0,
            times: None,
        }
    }
}

/// A point a call waits at: the call says it reached it, waits to be let go, and says when it is
/// done.
#[derive(Default)]
pub(super) struct Gate {
    pub reached: Notify,
    pub go: Notify,
    pub done: Notify,
}

/// A call let through a gate, which says it is done when it is dropped.
struct Passed(Option<Arc<Gate>>);

impl Drop for Passed {
    fn drop(&mut self) {
        if let Some(gate) = &self.0 {
            gate.done.notify_one();
        }
    }
}

impl Gate {
    /// Waits for the call to reach the gate, lets it go, and waits for it to be done.
    pub(super) async fn let_through(&self) {
        self.reached.notified().await;
        self.go.notify_one();
        self.done.notified().await;
    }
}

#[derive(Default)]
struct State {
    objects: BTreeMap<String, Bytes>,
    log: Vec<Logged>,
    rules: Vec<Rule>,
    /// The creates and deletes that may still change the store; each one after them is answered
    /// 403 and changes nothing.
    changes_left: Option<usize>,
    /// The deletes that may still be made; the one after them never ends.
    removes_left: Option<usize>,
    /// A wait before the create of a key.
    slow: BTreeMap<String, Duration>,
}

/// The gates of each call of each key, in the order they were set.
type Gates = BTreeMap<(Call, String), VecDeque<Arc<Gate>>>;

/// A store in memory, as its rules say, whose listing pages hold `page` keys.
pub(super) struct Store {
    state: Mutex<State>,
    clock: Arc<Virtual>,
    page: usize,
    gates: Mutex<Gates>,
    /// Told when a delete reached the limit `removes_left` and will never end.
    pub stuck: Notify,
}

/// The refusal `status`.
pub(super) fn refusal(status: u16) -> ObjectStoreError {
    ObjectStoreError::Service {
        status,
        code: String::new(),
        message: String::new(),
    }
}

impl Store {
    /// An empty store on `clock`, with pages of 1000 keys.
    pub(super) fn new(clock: &Arc<Virtual>) -> Self {
        Self::paged(clock, 1000)
    }

    /// An empty store on `clock`, with pages of `page` keys.
    pub(super) fn paged(clock: &Arc<Virtual>, page: usize) -> Self {
        Self {
            state: Mutex::default(),
            clock: Arc::clone(clock),
            page,
            gates: Mutex::default(),
            stuck: Notify::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The keys of the objects, in order.
    pub(super) fn keys(&self) -> Vec<String> {
        self.state().objects.keys().cloned().collect()
    }

    /// The keys of the objects that are not locks, in order.
    pub(super) fn keys_but_locks(&self) -> Vec<String> {
        self.keys()
            .into_iter()
            .filter(|key| !key.starts_with("cas/locks/"))
            .collect()
    }

    /// The keys of the objects under `prefix`, in order.
    pub(super) fn under(&self, prefix: &str) -> Vec<String> {
        let keys = self.keys().into_iter();
        keys.filter(|key| key.starts_with(prefix)).collect()
    }

    /// The objects, keys and bytes.
    pub(super) fn objects(&self) -> BTreeMap<String, Bytes> {
        self.state().objects.clone()
    }

    /// Puts `bytes` at `key`, as another writer would.
    pub(super) fn insert(&self, key: &str, bytes: &[u8]) {
        let bytes = Bytes::copy_from_slice(bytes);
        self.state().objects.insert(key.to_owned(), bytes);
    }

    /// Deletes the object at `key`, as another writer would.
    pub(super) fn take(&self, key: &str) {
        self.state().objects.remove(key);
    }

    /// Every call logged so far.
    pub(super) fn log(&self) -> Vec<Logged> {
        self.state().log.clone()
    }

    /// The calls `call` logged so far.
    pub(super) fn calls(&self, call: Call) -> Vec<Logged> {
        let log = self.log().into_iter();
        log.filter(|logged| logged.call == call).collect()
    }

    /// Adds `rule`.
    pub(super) fn rule(&self, rule: Rule) {
        self.state().rules.push(rule);
    }

    /// Lets `changes` more creates and deletes change the store, and refuses every one after them
    /// with 403 (none: every one changes it).
    pub(super) fn changes_left(&self, changes: Option<usize>) {
        self.state().changes_left = changes;
    }

    /// Lets `removes` more deletes be made, and makes the next one never end (none: every one is
    /// made).
    pub(super) fn removes_left(&self, removes: Option<usize>) {
        self.state().removes_left = removes;
    }

    /// Makes the create of `key` take `wait`.
    pub(super) fn slow(&self, key: &str, wait: Duration) {
        self.state().slow.insert(key.to_owned(), wait);
    }

    /// A gate the calls `call` of `key` wait at, after those of the gates set before it: each
    /// gate stops one call.
    pub(super) fn gate(&self, call: Call, key: &str) -> Arc<Gate> {
        let gate = Arc::new(Gate::default());
        let mut gates = self.gates.lock().unwrap();
        let queue = gates.entry((call, key.to_owned())).or_default();
        queue.push_back(Arc::clone(&gate));
        gate
    }

    /// Waits at the next gate of `call` of `key`, if there is one, and takes it away.
    async fn pass(&self, call: Call, key: &str) -> Passed {
        let gate = self
            .gates
            .lock()
            .unwrap()
            .get_mut(&(call, key.to_owned()))
            .and_then(VecDeque::pop_front);
        if let Some(gate) = &gate {
            gate.reached.notify_one();
            gate.go.notified().await;
        }
        Passed(gate)
    }

    /// Logs `call` of `key` answered `status`.
    fn logged(&self, state: &mut State, call: Call, key: &str, status: u16) {
        state.log.push(Logged {
            call,
            key: key.to_owned(),
            status,
            at: self.clock.now(),
        });
    }

    /// The refusal of `call` of `key` a rule asks for, logged.
    fn refused(&self, call: Call, key: &str) -> Option<ObjectStoreError> {
        let mut state = self.state();
        let rule = state
            .rules
            .iter_mut()
            .find(|rule| rule.call == call && key.starts_with(&rule.prefix))?;
        if rule.skip > 0 {
            rule.skip -= 1;
            return None;
        }
        if let Some(times) = rule.times.as_mut() {
            if *times == 0 {
                return None;
            }
            *times -= 1;
        }
        let status = rule.status;
        self.logged(&mut state, call, key, status);
        Some(refusal(status))
    }

    /// Whether a change may be made; one that may not is logged as refused with 403.
    fn may_change(&self, state: &mut State, call: Call, key: &str) -> bool {
        match state.changes_left.as_mut() {
            Some(0) => {
                self.logged(state, call, key, 403);
                false
            }
            Some(left) => {
                *left -= 1;
                true
            }
            None => true,
        }
    }
}

#[async_trait]
impl TreeStore for Store {
    async fn length(&self, key: &ObjectKey) -> Result<Option<u64>, ObjectStoreError> {
        tokio::task::yield_now().await;
        let key = key.as_str();
        if let Some(refusal) = self.refused(Call::Head, key) {
            return Err(refusal);
        }
        let mut state = self.state();
        let found = state.objects.get(key).map(|bytes| bytes.len() as u64);
        let status = if found.is_some() { 200 } else { 404 };
        self.logged(&mut state, Call::Head, key, status);
        Ok(found)
    }

    async fn create(
        &self,
        key: &ObjectKey,
        len: u64,
        body: BodyStream,
        sha256: [u8; 32],
    ) -> Result<(), ObjectStoreError> {
        tokio::task::yield_now().await;
        let name = key.as_str();
        let _passed = self.pass(Call::Create, name).await;
        let slow = self.state().slow.get(name).copied();
        if let Some(wait) = slow {
            tokio::time::sleep(wait).await;
        }
        if let Some(refusal) = self.refused(Call::Create, name) {
            return Err(refusal);
        }
        let bytes = gather(body, len).await?;
        assert_eq!(crate::TreeDigest::of(&bytes).as_bytes(), &sha256, "{name}");
        let mut state = self.state();
        if state.objects.contains_key(name) {
            self.logged(&mut state, Call::Create, name, 412);
            return Err(ObjectStoreError::AlreadyExists(key.clone()));
        }
        if !self.may_change(&mut state, Call::Create, name) {
            return Err(refusal(403));
        }
        state.objects.insert(name.to_owned(), bytes);
        self.logged(&mut state, Call::Create, name, 200);
        Ok(())
    }

    async fn remove(&self, key: &ObjectKey) -> Result<(), ObjectStoreError> {
        tokio::task::yield_now().await;
        let name = key.as_str();
        let _passed = self.pass(Call::Remove, name).await;
        if let Some(refusal) = self.refused(Call::Remove, name) {
            return Err(refusal);
        }
        let stuck = {
            let mut state = self.state();
            match state.removes_left.as_mut() {
                Some(0) => true,
                Some(left) => {
                    *left -= 1;
                    false
                }
                None => false,
            }
        };
        if stuck {
            self.stuck.notify_one();
            std::future::pending::<()>().await;
        }
        let mut state = self.state();
        if !self.may_change(&mut state, Call::Remove, name) {
            return Err(refusal(403));
        }
        state.objects.remove(name);
        self.logged(&mut state, Call::Remove, name, 204);
        Ok(())
    }

    async fn page(
        &self,
        prefix: &KeyPrefix,
        after: Option<&ListToken>,
    ) -> Result<ListPage, ObjectStoreError> {
        tokio::task::yield_now().await;
        let name = prefix.as_str();
        let _passed = self.pass(Call::List, name).await;
        if let Some(refusal) = self.refused(Call::List, name) {
            return Err(refusal);
        }
        let after = after.map(ListToken::local_after).transpose()?;
        let mut state = self.state();
        let mut under = state.objects.iter().filter(|(key, _)| {
            key.starts_with(name) && after.as_ref().is_none_or(|a| key.as_str() > a.as_str())
        });
        let objects: Vec<ObjectInfo> = under
            .by_ref()
            .take(self.page)
            .map(|(key, bytes)| ObjectInfo {
                key: ObjectKey::new(key.clone()).unwrap(),
                size: bytes.len() as u64,
            })
            .collect();
        let next = match (under.next(), objects.last()) {
            (Some(_), Some(last)) => Some(ListToken::after(&last.key)),
            _ => None,
        };
        self.logged(&mut state, Call::List, name, 200);
        Ok(ListPage { objects, next })
    }

    async fn read(&self, key: &ObjectKey) -> Result<Option<Bytes>, ObjectStoreError> {
        tokio::task::yield_now().await;
        let name = key.as_str();
        if let Some(refusal) = self.refused(Call::Read, name) {
            return Err(refusal);
        }
        let mut state = self.state();
        let found = state.objects.get(name).cloned();
        let status = if found.is_some() { 200 } else { 404 };
        self.logged(&mut state, Call::Read, name, status);
        Ok(found)
    }
}

/// A clock that runs with tokio's time (paused in these tests, so it moves only when every task
/// waits) from a time it starts at, and that a test can move ahead at once, as a suspend does.
pub(super) struct Virtual {
    start: tokio::time::Instant,
    base: AtomicU64,
}

impl Virtual {
    /// A clock at `now` now.
    pub(super) fn at(now: u64) -> Arc<Self> {
        Arc::new(Self {
            start: tokio::time::Instant::now(),
            base: AtomicU64::new(now),
        })
    }

    /// Moves the clock `millis` ahead at once.
    pub(super) fn jump(&self, millis: u64) {
        self.base.fetch_add(millis, Ordering::SeqCst);
    }
}

impl Clock for Virtual {
    fn now(&self) -> u64 {
        let elapsed = u64::try_from(self.start.elapsed().as_millis()).unwrap();
        self.base.load(Ordering::SeqCst) + elapsed
    }
}

/// Random numbers that count up from a start: each lock's name differs, and each wait is the
/// same but for a millisecond or so.
pub(super) struct Counter(pub AtomicU64);

impl Counter {
    pub(super) fn from(start: u64) -> Self {
        Self(AtomicU64::new(start))
    }
}

impl Dice for Counter {
    fn draw(&self) -> Option<u64> {
        Some(self.0.fetch_add(1, Ordering::SeqCst))
    }
}

/// A folder of the files `files`, each a path, a length and the byte it is made of.
pub(super) fn folder(name: &str, files: &[(&str, usize, u8)]) -> TestDir {
    let dir = TestDir::under(std::env::temp_dir(), name);
    for &(path, len, byte) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![byte; len]).unwrap();
    }
    dir
}

/// The tree of `dir`.
pub(super) fn tree_of(dir: &TestDir) -> FolderTree {
    tree_from_folder(dir.path(), &cas()).unwrap()
}

/// The keys a tree's put writes but its root: each pack and whole file, the list and the
/// manifest.
pub(super) fn tree_keys(tree: &FolderTree) -> Vec<String> {
    let mut keys: Vec<String> = tree.objects.iter().map(|o| o.key.clone()).collect();
    keys.push(format!("cas/l/{}", tree.id));
    keys.push(format!("cas/l2/{}", tree.id));
    keys.sort();
    keys
}

/// One actor of a test: a put or a collection with its own clock, random numbers and what it said
/// while it waited.
pub(super) struct Actor<'s> {
    pub store: &'s dyn TreeStore,
    pub clock: Arc<Virtual>,
    pub dice: Counter,
    pub said: Mutex<Vec<String>>,
    /// Told each time the actor says it waits.
    pub waiting: Notify,
    folder: ContentAddressed,
}

impl<'s> Actor<'s> {
    /// An actor on `store` with `clock`, whose random numbers count up from `start`.
    pub(super) fn new(store: &'s dyn TreeStore, clock: &Arc<Virtual>, start: u64) -> Self {
        Self {
            store,
            clock: Arc::clone(clock),
            dice: Counter::from(start),
            said: Mutex::default(),
            waiting: Notify::new(),
            folder: cas(),
        }
    }

    /// What the actor said while it waited.
    pub(super) fn said(&self) -> Vec<String> {
        self.said.lock().unwrap().clone()
    }

    fn requests(&self) -> Sender<'_> {
        Sender {
            store: self.store,
            clock: &*self.clock,
            sleeper: &TokioSleeper,
            folder: &self.folder,
            lock: None,
        }
    }

    fn notice(&self, said: &str) {
        self.said.lock().unwrap().push(said.to_owned());
        self.waiting.notify_one();
    }

    /// A put of `tree`, made of `root`, with `ttl`, under its lock, as the verb runs it.
    pub(super) async fn put(
        &self,
        root: &Path,
        tree: &FolderTree,
        ttl: Option<Duration>,
    ) -> Result<Done, PutError> {
        let requests = self.requests();
        let notice = |said: &str| self.notice(said);
        let holder = Holder::new(requests, &self.dice, Kind::Put, &notice);
        let sender = Sender {
            lock: Some(&holder),
            ..requests
        };
        holder
            .hold(async {
                holder.acquire().await?;
                sender.put(root, tree, ttl).await
            })
            .await
    }

    /// A put of `tree`, made of `root`, with `ttl`, with no lock, as a test sets a store up.
    pub(super) async fn put_unlocked(
        &self,
        root: &Path,
        tree: &FolderTree,
        ttl: Option<Duration>,
    ) -> Done {
        self.requests().put(root, tree, ttl).await.unwrap()
    }

    /// A collection, with `--apply` when `apply`, as the verb runs it.
    pub(super) async fn gc(&self, apply: bool) -> Result<Plan, GcError> {
        let requests = self.requests();
        let notice = |said: &str| self.notice(said);
        let holder = Holder::new(requests, &self.dice, Kind::Gc, &notice);
        let collector = Collector {
            requests,
            lock: apply.then_some(&holder),
        };
        if apply {
            holder.hold(collector.collect()).await
        } else {
            collector.collect().await
        }
    }

    /// The holder of a lock of `kind` with this actor's requests, which says nothing.
    pub(super) fn holder<'h>(&'h self, kind: Kind, notice: &'h dyn Fn(&str)) -> Holder<'h> {
        Holder::new(self.requests(), &self.dice, kind, notice)
    }

    /// The requests of this actor, with no lock.
    pub(super) fn sender(&self) -> Sender<'_> {
        self.requests()
    }
}
