//! What one item or one request holds: a short list of `(resource, amount)` parts, kept inline.

use crate::resource::Resource;

/// The most resources one charge names. An item holds a few resources at most (an open pack
/// entry: descriptors, memory and cache bytes), so a charge is a short inline list, not an array
/// over every resource.
pub const MAX_PARTS: usize = 4;

/// The amounts of up to [`MAX_PARTS`] resources, built as
/// `Charge::of(Resource::Descriptors, 3).and(Resource::Memory, m)`.
///
/// A charge is kept in one form, so two charges of the same amounts are equal: its parts are in
/// the order of [`Resource::ALL`], each resource at most once, and a part of 0 is not kept. All
/// arithmetic saturates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Charge {
    parts: [Option<(Resource, u64)>; MAX_PARTS],
}

impl Charge {
    /// The charge of nothing.
    pub const EMPTY: Charge = Charge {
        parts: [None; MAX_PARTS],
    };

    /// A charge of `n` of `resource`.
    pub fn of(resource: Resource, n: u64) -> Charge {
        Charge::EMPTY.and(resource, n)
    }

    /// This charge with `n` more of `resource`: added to its part if it has one, a new part if not.
    ///
    /// # Panics
    ///
    /// When `resource` would be a part beyond the [`MAX_PARTS`]th. The resources of a charge are
    /// those its call site names, so this is a mistake in the code that builds it, not a state a
    /// running process can reach.
    #[must_use]
    pub fn and(self, resource: Resource, n: u64) -> Charge {
        let total = self.get(resource).saturating_add(n);
        self.with(resource, total)
    }

    /// The amount of `resource` in this charge: 0 when it names it not.
    pub fn get(&self, resource: Resource) -> u64 {
        self.parts()
            .find(|&(r, _)| r == resource)
            .map_or(0, |(_, n)| n)
    }

    /// The parts, in the order of [`Resource::ALL`].
    pub fn parts(&self) -> impl Iterator<Item = (Resource, u64)> + '_ {
        self.parts.iter().flatten().copied()
    }

    /// Whether the charge holds nothing.
    pub fn is_empty(&self) -> bool {
        self.parts().next().is_none()
    }

    /// Whether this charge holds at least `other` of every resource `other` names.
    pub fn covers(&self, other: &Charge) -> bool {
        other.parts().all(|(r, n)| self.get(r) >= n)
    }

    /// The sum of the two charges, part by part.
    ///
    /// # Panics
    ///
    /// As [`Charge::and`], when the sum names more than [`MAX_PARTS`] resources.
    #[must_use]
    pub fn saturating_add(&self, other: &Charge) -> Charge {
        other.parts().fold(*self, |sum, (r, n)| sum.and(r, n))
    }

    /// This charge less `other`, part by part, a part going no lower than 0.
    #[must_use]
    pub fn saturating_sub(&self, other: &Charge) -> Charge {
        self.parts().fold(*self, |left, (r, n)| {
            left.with(r, n.saturating_sub(other.get(r)))
        })
    }

    /// The smaller of the two amounts of each resource of this charge.
    #[must_use]
    pub fn min(&self, other: &Charge) -> Charge {
        self.parts()
            .fold(*self, |least, (r, n)| least.with(r, n.min(other.get(r))))
    }

    /// This charge with its part of `resource` set to `n` (removed when `n` is 0).
    ///
    /// # Panics
    ///
    /// As [`Charge::and`].
    #[must_use]
    pub fn with(self, resource: Resource, n: u64) -> Charge {
        let mut out = Charge::EMPTY;
        let mut len = 0;
        // A part of 0 is not kept, so it counts as placed already.
        let mut placed = n == 0;
        for (r, m) in self.parts() {
            if r == resource {
                continue;
            }
            if !placed && resource < r {
                out.put(&mut len, (resource, n));
                placed = true;
            }
            out.put(&mut len, (r, m));
        }
        if !placed {
            out.put(&mut len, (resource, n));
        }
        out
    }

    /// Writes `part` at position `len` and moves `len` on.
    fn put(&mut self, len: &mut usize, part: (Resource, u64)) {
        match self.parts.get_mut(*len) {
            Some(slot) => *slot = Some(part),
            None => panic!("a charge names at most {MAX_PARTS} resources"),
        }
        *len += 1;
    }
}
