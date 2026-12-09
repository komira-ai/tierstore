//! What one item or one request holds: a short list of `(resource, amount)` parts, kept inline.

use crate::resource::Resource;

/// The most resources one charge names.
pub const MAX_PARTS: usize = 4;

/// The amounts of up to [`MAX_PARTS`] resources.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Charge {
    _parts: [Option<(Resource, u64)>; MAX_PARTS],
}

impl Charge {
    /// The charge of nothing.
    pub const EMPTY: Charge = Charge {
        _parts: [None; MAX_PARTS],
    };

    /// A charge of `n` of `resource`.
    pub fn of(_resource: Resource, _n: u64) -> Charge {
        todo!("not built yet")
    }

    /// This charge with `n` more of `resource`.
    #[must_use]
    pub fn and(self, _resource: Resource, _n: u64) -> Charge {
        todo!("not built yet")
    }

    /// The amount of `resource` in this charge.
    pub fn get(&self, _resource: Resource) -> u64 {
        todo!("not built yet")
    }

    /// The parts, in the order of [`Resource::ALL`].
    pub fn parts(&self) -> std::vec::IntoIter<(Resource, u64)> {
        todo!("not built yet")
    }

    /// Whether the charge holds nothing.
    pub fn is_empty(&self) -> bool {
        todo!("not built yet")
    }

    /// Whether this charge holds at least `other` of every resource `other` names.
    pub fn covers(&self, _other: &Charge) -> bool {
        todo!("not built yet")
    }

    /// The sum of the two charges.
    #[must_use]
    pub fn saturating_add(&self, _other: &Charge) -> Charge {
        todo!("not built yet")
    }

    /// This charge less `other`.
    #[must_use]
    pub fn saturating_sub(&self, _other: &Charge) -> Charge {
        todo!("not built yet")
    }

    /// The smaller of the two amounts of each resource.
    #[must_use]
    pub fn min(&self, _other: &Charge) -> Charge {
        todo!("not built yet")
    }

    /// This charge with its part of `resource` set to `n`.
    #[must_use]
    pub fn with(self, _resource: Resource, _n: u64) -> Charge {
        todo!("not built yet")
    }
}
