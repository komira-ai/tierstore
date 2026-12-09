//! A kind of item that can be let go, and what the manager hands a kind of one of its items.

use std::any::Any;
use std::sync::{Arc, Weak};

use crate::charge::Charge;
use crate::resource::Resource;

/// One kind of item on the manager's list (open pack entries, put folders, committed names): what
/// the sweep asks of its items. The sweep calls it with no lock of the manager held, so a kind may
/// take its own lock and call the manager back.
pub trait Kind: Send + Sync {
    /// Whether `item` is in use now, so that letting it go would not free `resource` (or would
    /// take it from a holder). Asked of each item of a batch before [`Kind::let_go`].
    fn in_use(&self, item: &ItemRef, resource: Resource) -> bool;

    /// Lets go of `items` to free `resource`, under one hold of the kind's own lock, and says
    /// what became of each, in the order of `items` (an answer missing counts as
    /// [`LetGo::Kept`]). The resource matters: an open entry is let go of descriptors and memory
    /// by closing it, of cache bytes by removing it. An item let go drops its [`Lease`](crate::Lease)
    /// before this returns, so that what it held is released.
    fn let_go(&self, items: &[ItemRef], resource: Resource) -> Vec<LetGo>;

    /// What the kind's items that are in use hold of `resource` now. Run only by a sweep that is
    /// already running, for the sampled part of `in_use`.
    fn census(&self, resource: Resource) -> Charge;

    /// The most items of this kind one batch of the sweep takes (read once, when the kind is
    /// registered; 0 counts as 1).
    fn max_per_pass(&self) -> usize;
}

/// What became of one item the sweep asked a kind to let go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LetGo {
    /// The item is let go and its lease dropped.
    Gone,
    /// The kind keeps the item, not in use, at its place on the list.
    Kept,
    /// The item was taken into use after [`Kind::in_use`] answered (a race the kind lost to a
    /// holder); it stays at its place on the list.
    Busy,
}

/// The name of a kind registered with one manager, by [`Manager::register_kind`](crate::Manager::register_kind).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KindId(usize);

impl KindId {
    pub(crate) fn new(index: usize) -> KindId {
        KindId(index)
    }

    pub(crate) fn index(self) -> usize {
        self.0
    }
}

/// The name of one item on a manager's list: issued at registration, never used again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ItemId(u64);

impl ItemId {
    pub(crate) fn new(n: u64) -> ItemId {
        ItemId(n)
    }
}

/// An item as the sweep hands it to its kind: its id and the handle the kind registered it with.
///
/// The handle is weak, so neither the list nor an `ItemRef` keeps the item alive or changes its
/// `Arc::strong_count` (the count a kind may use to tell whether the item is in use).
#[derive(Clone, Debug)]
pub struct ItemRef {
    id: ItemId,
    handle: Weak<dyn Any + Send + Sync>,
}

impl ItemRef {
    pub(crate) fn new(id: ItemId, handle: Weak<dyn Any + Send + Sync>) -> ItemRef {
        ItemRef { id, handle }
    }

    /// The item's id.
    pub fn id(&self) -> ItemId {
        self.id
    }

    /// The item, when it is still alive and of type `T`.
    pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.handle
            .upgrade()
            .and_then(|item| item.downcast::<T>().ok())
    }
}
