//! A kind of test item that records every call the sweep makes, and the managers the sweep tests
//! use.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::Resource::Descriptors;
use crate::{Builder, Charge, ItemId, ItemRef, Kind, KindId, Lease, LetGo, Manager, Resource};

/// One test item: its lease, and whether something holds it.
pub(super) struct Item {
    pub(super) lease: Lease,
    hot: AtomicBool,
}

/// A callback a test runs inside the kind, once.
pub(super) type Hook = Arc<dyn Fn(&[ItemRef]) + Send + Sync>;

/// A kind whose items live in a map until they are let go. It answers `in_use` from each item's
/// `hot` flag and lets go of an item by taking it out of the map (which drops its lease), unless a
/// test set another answer for it.
pub(super) struct Store {
    items: Mutex<BTreeMap<ItemId, Arc<Item>>>,
    max: usize,
    asked: Mutex<Vec<(ItemId, Resource)>>,
    calls: Mutex<Vec<(Vec<ItemId>, Resource)>>,
    censuses: Mutex<Vec<Resource>>,
    answers: Mutex<BTreeMap<ItemId, LetGo>>,
    census: Mutex<Charge>,
    on_let_go: Mutex<Option<Hook>>,
    on_in_use: Mutex<Option<Hook>>,
    short: AtomicBool,
}

impl Store {
    /// A store whose kind takes at most `max` items a batch.
    pub(super) fn new(max: usize) -> Arc<Store> {
        Arc::new(Store {
            items: Mutex::new(BTreeMap::new()),
            max,
            asked: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            censuses: Mutex::new(Vec::new()),
            answers: Mutex::new(BTreeMap::new()),
            census: Mutex::new(Charge::EMPTY),
            on_let_go: Mutex::new(None),
            on_in_use: Mutex::new(None),
            short: AtomicBool::new(false),
        })
    }

    /// Registers a new item of `kind` charged `charge`, last used at `stamp`.
    pub(super) fn add(&self, m: &Manager, kind: KindId, charge: Charge, stamp: u64) -> ItemId {
        let item: Arc<Item> = Arc::new_cyclic(|weak: &Weak<Item>| Item {
            lease: m.register(kind, weak.clone(), charge, stamp),
            hot: AtomicBool::new(false),
        });
        let id = item.lease.id().unwrap();
        self.items.lock().unwrap().insert(id, item);
        id
    }

    /// Registers `n` items charged one descriptor, last used at `first`, `first + 1`, ...
    pub(super) fn fill(&self, m: &Manager, kind: KindId, n: u64, first: u64) -> Vec<ItemId> {
        (first..first + n)
            .map(|stamp| self.add(m, kind, Charge::of(Descriptors, 1), stamp))
            .collect()
    }

    /// The item `id`, while the store has it.
    pub(super) fn item(&self, id: ItemId) -> Arc<Item> {
        Arc::clone(&self.items.lock().unwrap()[&id])
    }

    /// Whether the store still has `id`.
    pub(super) fn has(&self, id: ItemId) -> bool {
        self.items.lock().unwrap().contains_key(&id)
    }

    /// Marks `id` held (in use) or not.
    pub(super) fn heat(&self, id: ItemId, hot: bool) {
        self.item(id).hot.store(hot, Ordering::SeqCst);
    }

    /// Drops the store's hold of `id` (its lease too, when nothing else holds it).
    pub(super) fn remove(&self, id: ItemId) {
        self.items.lock().unwrap().remove(&id);
    }

    /// Makes `let_go` answer `answer` for `id` and keep it, or let it go again for `None`.
    pub(super) fn answer(&self, id: ItemId, answer: Option<LetGo>) {
        let mut answers = self.answers.lock().unwrap();
        match answer {
            Some(answer) => answers.insert(id, answer),
            None => answers.remove(&id),
        };
    }

    /// Makes `let_go` answer for the first item of a call only.
    pub(super) fn answer_short(&self) {
        self.short.store(true, Ordering::SeqCst);
    }

    /// What `census` answers from now on.
    pub(super) fn set_census(&self, charge: Charge) {
        *self.census.lock().unwrap() = charge;
    }

    /// Runs `hook` at the start of the next `let_go` call.
    pub(super) fn on_let_go(&self, hook: Hook) {
        *self.on_let_go.lock().unwrap() = Some(hook);
    }

    /// Runs `hook` at the start of the next `in_use` call.
    pub(super) fn on_in_use(&self, hook: Hook) {
        *self.on_in_use.lock().unwrap() = Some(hook);
    }

    /// Every `in_use` call so far.
    pub(super) fn asked(&self) -> Vec<(ItemId, Resource)> {
        self.asked.lock().unwrap().clone()
    }

    /// Every `let_go` call so far.
    pub(super) fn calls(&self) -> Vec<(Vec<ItemId>, Resource)> {
        self.calls.lock().unwrap().clone()
    }

    /// Every `census` call so far.
    pub(super) fn censuses(&self) -> Vec<Resource> {
        self.censuses.lock().unwrap().clone()
    }
}

/// Takes the hook out of `slot` and runs it on `items`, if there is one. The hook is taken out
/// first, so that a hook that calls the manager back finds the slot unlocked.
fn run(slot: &Mutex<Option<Hook>>, items: &[ItemRef]) {
    let hook = slot.lock().unwrap().take();
    if let Some(hook) = hook {
        hook(items);
    }
}

impl Kind for Store {
    fn in_use(&self, item: &ItemRef, resource: Resource) -> bool {
        self.asked.lock().unwrap().push((item.id(), resource));
        run(&self.on_in_use, std::slice::from_ref(item));
        item.get::<Item>()
            .is_some_and(|item| item.hot.load(Ordering::SeqCst))
    }

    fn let_go(&self, items: &[ItemRef], resource: Resource) -> Vec<LetGo> {
        self.calls
            .lock()
            .unwrap()
            .push((items.iter().map(ItemRef::id).collect(), resource));
        run(&self.on_let_go, items);
        let answers = self.answers.lock().unwrap().clone();
        let mut map = self.items.lock().unwrap();
        let mut out: Vec<LetGo> = items
            .iter()
            .map(|item| match answers.get(&item.id()) {
                Some(&answer) => answer,
                None => {
                    map.remove(&item.id());
                    LetGo::Gone
                }
            })
            .collect();
        if self.short.load(Ordering::SeqCst) {
            out.truncate(1);
        }
        out
    }

    fn census(&self, resource: Resource) -> Charge {
        self.censuses.lock().unwrap().push(resource);
        *self.census.lock().unwrap()
    }

    fn max_per_pass(&self) -> usize {
        self.max
    }
}

/// A manager built by `builder` with one store of `max` items a batch registered.
pub(super) fn with(builder: Builder, max: usize) -> (Manager, Arc<Store>, KindId) {
    let m = builder.build();
    let store = Store::new(max);
    let kind = m.register_kind(store.clone());
    (m, store, kind)
}

/// A manager with a budget of `descriptors` and one store of 64 items a batch.
pub(super) fn setup(descriptors: u64) -> (Manager, Arc<Store>, KindId) {
    with(
        Manager::builder().budget(Descriptors, descriptors, "test"),
        64,
    )
}
