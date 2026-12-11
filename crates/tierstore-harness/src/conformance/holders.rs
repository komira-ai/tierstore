//! The cases of holders: registration, `open-pack`'s attach, the reader counters the evictor
//! sums, the lifeline's drop (of every entry, or of the packs the caller names), the flapping
//! connection (sections 5.1 and 7), and the holds of groups (section 5a.2 of
//! `docs/design/resource-budgets.md`).
//!
//! # Panics
//!
//! Every case panics, with a message that starts `conformance:`, when the implementation breaks
//! the contract the case checks.

use std::sync::Arc;

use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{Entry, EntryError, EntrySpec, EntryStore, EvictStep};
use tierstore_fetch_api::ids::HolderId;
use tierstore_fetch_api::page::CounterRegion;

use super::check::{ensure, ensure_eq, expect_err, expect_ok};
use super::support::{MIB, bytes, open, pack, publish, punch_as_able, run, same, state_of};
use super::{EntryStoreFixture, MountCounters};

/// The cells of the pack `p` the cases attach to: 40 cells, 3 groups.
const P_CELLS: u64 = 40;

/// The groups of `p`.
const P_GROUPS: u32 = 3;

fn region(offset: u64, groups: u32) -> CounterRegion {
    CounterRegion { offset, groups }
}

/// The byte offset of `group`'s counter in `region` (`u64::MAX` for a group outside it, which a
/// case never asks for).
fn counter(region: CounterRegion, group: u32) -> u64 {
    region.counter_offset(group).unwrap_or(u64::MAX)
}

/// A store with `p` open, and a registered holder over `len` bytes.
struct Rig {
    store: Arc<dyn EntryStore>,
    p: Arc<dyn Entry>,
    counters: Arc<dyn tierstore_fetch_api::entry::HolderCounters>,
    mount: Arc<dyn MountCounters>,
}

impl Rig {
    fn new(f: &dyn EntryStoreFixture, len: u64) -> Self {
        let store = f.store();
        let p = open(&*store, "p", P_CELLS * MIB);
        let (counters, mount) = f.holder(len);
        expect_ok(
            store.register_holder(HolderId(1), counters.clone()),
            "registration of holder 1",
        );
        Self {
            store,
            p,
            counters,
            mount,
        }
    }

    fn attach(&self, region: CounterRegion) -> Result<(), EntryError> {
        self.store.attach(&pack("p"), HolderId(1), region)
    }
}

/// `attach` takes the holder's hold, and `group_readers` sums, per group, the counters the mount
/// writes in its region: several holders add up, a group outside the pack counts 0, and a region
/// counts only the pack it was attached to.
pub fn attach_takes_a_hold_and_group_readers_sum_the_attached_counters(f: &dyn EntryStoreFixture) {
    let rig = Rig::new(f, 64);
    let p2 = open(&*rig.store, "p2", 17 * MIB);
    let r = region(8, P_GROUPS);
    expect_ok(rig.attach(r), "attach of holder 1 to p");
    ensure_eq(rig.p.holders(), 1, "an attach takes the holder's hold");
    ensure_eq(rig.p.group_readers(0), 0, "no reader yet");

    rig.mount.add(counter(r, 1), 2);
    rig.mount.add(counter(r, 2), 1);
    ensure_eq(rig.p.group_readers(1), 2, "two readers of group 1");
    ensure_eq(rig.p.group_readers(2), 1, "one reader of group 2");
    ensure_eq(rig.p.group_readers(0), 0, "group 0 is not counted");
    rig.mount.sub(counter(r, 1), 1);
    ensure_eq(rig.p.group_readers(1), 1, "a reader left group 1");
    ensure_eq(
        rig.p.group_readers(P_GROUPS),
        0,
        "a group outside the pack counts 0",
    );
    ensure_eq(
        rig.p.group_readers(u32::MAX),
        0,
        "the last group number is outside the pack",
    );

    let (second, writer) = f.holder(16);
    expect_ok(
        rig.store.register_holder(HolderId(2), second),
        "registration of holder 2",
    );
    expect_ok(
        rig.store
            .attach(&pack("p"), HolderId(2), region(0, P_GROUPS)),
        "attach of holder 2",
    );
    writer.add(counter(region(0, P_GROUPS), 1), 4);
    ensure_eq(rig.p.group_readers(1), 5, "two holders' counters add up");
    ensure_eq(rig.p.holders(), 2, "two holders");

    ensure_eq(
        p2.group_readers(1),
        0,
        "a region counts only the entry it was attached to",
    );
    ensure_eq(p2.holders(), 0, "another entry has no hold");
}

/// A mount whose counter memfd is bigger than the server's mapping: `attach` makes the mapping
/// reach the region's end before it returns, and the evictor then reads the new region's counters;
/// a region inside the mapping does not shrink it.
pub fn attach_remaps_the_counters_to_the_regions_end_before_it_returns(f: &dyn EntryStoreFixture) {
    let rig = Rig::new(f, 8);
    let r = region(4096, P_GROUPS);
    let end = r.end().unwrap_or(0);
    ensure(
        rig.counters.len() < end,
        "the server's mapping ends before the region",
    );
    expect_ok(rig.attach(r), "attach past the mapping");
    ensure(
        rig.counters.len() >= end,
        "attach returned before the mapping reached the region's end",
    );
    ensure_eq(
        rig.counters.load(counter(r, 2)),
        Some(0),
        "the new region's counters are readable",
    );
    rig.mount.add(counter(r, 2), 3);
    ensure_eq(
        rig.p.group_readers(2),
        3,
        "the evictor reads the counters of the new region",
    );

    let before = rig.counters.len();
    let inside = region(0, P_GROUPS);
    let other = open(&*rig.store, "q", P_CELLS * MIB);
    expect_ok(
        rig.store.attach(&pack("q"), HolderId(1), inside),
        "attach inside the mapping",
    );
    ensure(
        rig.counters.len() >= before,
        "an attach inside the mapping does not shrink it",
    );
    ensure_eq(
        other.group_readers(0),
        0,
        "the second region counts its own pack",
    );
}

/// `attach` errors are `UnknownPack`, `UnknownHolder` and `BadRegion` (misaligned, overflowing,
/// or not counting the pack's groups); each attaches nothing and an invalid region is refused
/// before the mapping is touched.
pub fn attach_refuses_unknown_packs_unknown_holders_and_bad_regions(f: &dyn EntryStoreFixture) {
    let rig = Rig::new(f, 64);
    let good = region(0, P_GROUPS);
    expect_err(
        rig.store.attach(&pack("none"), HolderId(1), good),
        |e| matches!(e, EntryError::UnknownPack { .. }),
        "attach to a pack with no entry",
    );
    expect_err(
        rig.store.attach(&pack("p"), HolderId(9), good),
        |e| {
            matches!(
                e,
                EntryError::UnknownHolder {
                    holder: HolderId(9)
                }
            )
        },
        "attach by a holder that never registered",
    );
    let len = rig.counters.len();
    for bad in [
        region(4, P_GROUPS),
        region(u64::MAX - 7, P_GROUPS),
        region(0, P_GROUPS - 1),
        region(0, P_GROUPS + 1),
        region(0, 0),
    ] {
        expect_err(
            rig.attach(bad),
            |e| {
                same(
                    e,
                    &EntryError::BadRegion {
                        pack: pack("p"),
                        region: bad,
                    },
                )
            },
            format_args!("attach of {bad:?}"),
        );
    }
    ensure_eq(
        rig.counters.len(),
        len,
        "a bad region does not touch the mapping",
    );
    ensure_eq(rig.p.holders(), 0, "a refused attach takes no hold");
    ensure_eq(
        rig.p.group_readers(0),
        0,
        "a refused attach adds no counters",
    );
}

/// Attaching the same region again is idempotent: no second hold (one release frees the holder)
/// and the counters keep counting.
pub fn attach_of_the_same_region_again_is_idempotent(f: &dyn EntryStoreFixture) {
    let rig = Rig::new(f, 64);
    let r = region(8, P_GROUPS);
    expect_ok(rig.attach(r), "the first attach");
    rig.mount.add(counter(r, 0), 1);
    expect_ok(rig.attach(r), "the second attach of the same region");
    ensure_eq(rig.p.holders(), 1, "a second attach takes no second hold");
    ensure_eq(rig.p.group_readers(0), 1, "the counters still count");
    ensure(rig.p.release(HolderId(1)), "one release");
    ensure(!rig.p.release(HolderId(1)), "the holder held once");
    ensure_eq(rig.p.holders(), 0, "one release frees the holder");
}

/// Another region for the same pack and holder is `BadRegion` and changes nothing: the first
/// region still counts, the second does not, and the hold is unchanged.
pub fn a_second_different_region_is_refused_and_changes_nothing(f: &dyn EntryStoreFixture) {
    let rig = Rig::new(f, 64);
    let first = region(0, P_GROUPS);
    let second = region(16, P_GROUPS);
    expect_ok(rig.attach(first), "the first attach");
    expect_err(
        rig.attach(second),
        |e| {
            same(
                e,
                &EntryError::BadRegion {
                    pack: pack("p"),
                    region: second,
                },
            )
        },
        "a second region for the same pack and holder",
    );
    rig.mount.add(counter(first, 1), 1);
    rig.mount.add(counter(second, 1), 10);
    ensure_eq(rig.p.group_readers(1), 1, "only the first region counts");
    ensure_eq(rig.p.holders(), 1, "the hold is unchanged");
}

/// A second registration of a live holder keeps the first counters: the second counters are not
/// summed, and a re-registration after an attach changes nothing.
pub fn register_holder_keeps_the_first_registration_of_a_live_holder(f: &dyn EntryStoreFixture) {
    let rig = Rig::new(f, 64);
    let (other, other_mount) = f.holder(64);
    expect_ok(
        rig.store.register_holder(HolderId(1), other),
        "a second registration",
    );
    let r = region(0, P_GROUPS);
    expect_ok(rig.attach(r), "attach");
    rig.mount.add(counter(r, 0), 1);
    other_mount.add(counter(r, 0), 100);
    ensure_eq(
        rig.p.group_readers(0),
        1,
        "the first registration's counters are the ones summed",
    );
    let (again, _) = f.holder(64);
    expect_ok(
        rig.store.register_holder(HolderId(1), again),
        "a re-registration after an attach",
    );
    ensure_eq(
        rig.p.group_readers(0),
        1,
        "a re-registration changes nothing",
    );
}

/// The lifeline's `drop_holder` forgets the holder's counters and regions and releases its holds
/// on every entry (the number of entries released is returned), so the evictor's group sum
/// drops to 0 and eviction proceeds; the holder is unknown afterwards and dropping again
/// releases nothing.
pub fn drop_holder_forgets_counters_and_releases_holds_so_eviction_proceeds(
    f: &dyn EntryStoreFixture,
) {
    let rig = Rig::new(f, 64);
    let p2 = open(&*rig.store, "p2", 17 * MIB);
    let direct = open(&*rig.store, "direct", MIB);
    let r = region(0, P_GROUPS);
    expect_ok(rig.attach(r), "attach to p");
    expect_ok(
        rig.store.attach(&pack("p2"), HolderId(1), region(8, 2)),
        "attach to p2",
    );
    direct.hold(HolderId(1));
    publish(&*rig.p, 0, 5);
    rig.mount.add(counter(r, 0), 1);

    ensure(
        rig.p.evict_cell_cas(0, EvictStep::Begin),
        "the evictor begins",
    );
    ensure_eq(rig.p.group_readers(0), 1, "a mount is reading the group");
    ensure(
        rig.p.evict_cell_cas(0, EvictStep::Abort),
        "the evictor aborts behind the reader",
    );

    ensure_eq(
        rig.store.drop_holder(HolderId(1)),
        3,
        "three entries released the holder",
    );
    ensure_eq(rig.p.holders(), 0, "p has no holder");
    ensure_eq(p2.holders(), 0, "p2 has no holder");
    ensure_eq(
        direct.holders(),
        0,
        "a hold taken on the entry directly is released too",
    );
    ensure_eq(
        rig.p.group_readers(0),
        0,
        "a dropped holder's counters are not summed",
    );
    ensure(
        rig.p.evict_cell_cas(0, EvictStep::Begin),
        "the evictor begins again",
    );
    ensure_eq(rig.p.group_readers(0), 0, "no reader is left");
    punch_as_able(f, &*rig.p, &[run(0, 1)], "punch");
    ensure(
        rig.p.evict_cell_cas(0, EvictStep::Finish),
        "eviction proceeds",
    );
    ensure_eq(
        state_of(&*rig.p, 0),
        Some(CellState::Absent),
        "the cell is evicted",
    );
    ensure_eq(
        rig.store.remove(&pack("direct")).ok(),
        Some(true),
        "an entry nobody holds is removable",
    );

    expect_err(
        rig.attach(r),
        |e| matches!(e, EntryError::UnknownHolder { .. }),
        "attach by a dropped holder",
    );
    ensure_eq(
        rig.store.drop_holder(HolderId(1)),
        0,
        "a second drop releases nothing",
    );
    ensure_eq(
        rig.store.drop_holder(HolderId(9)),
        0,
        "a holder that never registered releases nothing",
    );
}

/// `drop_holder_on` releases the holder's regions and holds on each named pack and forgets its
/// counters: the named entries are released once each (a pack named twice, or one with no entry,
/// adds nothing), their group sums drop the holder's counter, the holder is unknown afterwards,
/// and a second drop releases nothing. The holder's hold by name of a named pack that is not open
/// ends too, counted once (so no closing mount keeps such a pack's closed entry). Whether a hold on
/// an entry not named stays is the store's choice (the default drops every entry), so no case
/// looks at one.
pub fn drop_holder_on_releases_the_named_packs_and_forgets_the_counters(f: &dyn EntryStoreFixture) {
    let rig = Rig::new(f, 64);
    let p2 = open(&*rig.store, "p2", 17 * MIB);
    let r = region(0, P_GROUPS);
    expect_ok(rig.attach(r), "attach to p");
    expect_ok(
        rig.store.attach(&pack("p2"), HolderId(1), region(8, 2)),
        "attach to p2",
    );
    rig.mount.add(counter(r, 0), 1);
    ensure_eq(rig.p.group_readers(0), 1, "a mount is reading the group");

    let named = [pack("p"), pack("absent"), pack("p2"), pack("p")];
    ensure_eq(
        rig.store.drop_holder_on(HolderId(1), &named),
        2,
        "two named entries released the holder",
    );
    ensure_eq(rig.p.holders(), 0, "p has no holder");
    ensure_eq(p2.holders(), 0, "p2 has no holder");
    ensure_eq(
        rig.p.group_readers(0),
        0,
        "a dropped holder's counters are not summed",
    );
    expect_err(
        rig.attach(r),
        |e| matches!(e, EntryError::UnknownHolder { .. }),
        "attach by a holder dropped on its packs",
    );
    ensure_eq(
        rig.store.drop_holder_on(HolderId(1), &named),
        0,
        "a second drop releases nothing",
    );
    ensure_eq(
        rig.store.drop_holder_on(HolderId(9), &[]),
        0,
        "a holder that never registered, with no pack, releases nothing",
    );
    let q = spec_of("q", MIB);
    ensure_eq(
        expect_ok(
            rig.store.hold_groups(HolderId(1), &q, &[0]),
            "hold q by name",
        ),
        1,
        "q, not open, is held by name",
    );
    ensure_eq(
        rig.store
            .drop_holder_on(HolderId(1), &[pack("q"), pack("q")]),
        1,
        "the hold by name of a named pack is released once",
    );
    ensure_eq(
        expect_ok(rig.store.hold_groups(HolderId(2), &q, &[0]), "hold q again"),
        1,
        "no holder of q is left",
    );
}

/// A holder that registered and never attached is dropped with nothing to release, and it can
/// register again afterwards and attach with fresh counters.
pub fn a_dropped_holder_can_register_again_with_fresh_counters(f: &dyn EntryStoreFixture) {
    let rig = Rig::new(f, 64);
    ensure_eq(rig.store.drop_holder(HolderId(1)), 0, "no hold to release");
    let (fresh, mount) = f.holder(64);
    expect_ok(
        rig.store.register_holder(HolderId(1), fresh),
        "registration after the drop",
    );
    let r = region(0, P_GROUPS);
    expect_ok(rig.attach(r), "attach after the drop");
    rig.mount.add(counter(r, 0), 7);
    mount.add(counter(r, 0), 2);
    ensure_eq(
        rig.p.group_readers(0),
        2,
        "only the fresh counters are summed",
    );
    ensure_eq(rig.p.holders(), 1, "one hold");
}

/// A mount whose protocol connection flaps (re-sends `open-pack` and registers again, never
/// hangs up its lifeline) keeps its counters, its region and its single hold.
pub fn a_flapping_connection_keeps_counters_regions_and_holds(f: &dyn EntryStoreFixture) {
    let rig = Rig::new(f, 64);
    let r = region(8, P_GROUPS);
    expect_ok(rig.attach(r), "attach");
    rig.mount.add(counter(r, 1), 2);
    for round in 0..3 {
        expect_ok(
            rig.store.register_holder(HolderId(1), rig.counters.clone()),
            format_args!("re-registration {round}"),
        );
        expect_ok(rig.attach(r), format_args!("re-attach {round}"));
        ensure_eq(
            rig.p.group_readers(1),
            2,
            format_args!("counters after flap {round}"),
        );
        ensure_eq(rig.p.holders(), 1, format_args!("holds after flap {round}"));
    }
    rig.mount.sub(counter(r, 1), 2);
    ensure_eq(rig.p.group_readers(1), 0, "the region still counts");
    expect_err(
        rig.attach(region(24, P_GROUPS)),
        |e| matches!(e, EntryError::BadRegion { .. }),
        "the region is remembered across flaps",
    );
}

/// More than 128 holders on one pack are all attached, held and summed, and dropping half of
/// them halves the sum.
pub fn two_hundred_holders_on_one_pack_are_all_served(f: &dyn EntryStoreFixture) {
    const HOLDERS: u64 = 200;
    let store = f.store();
    let p = open(&*store, "p", P_CELLS * MIB);
    let r = region(0, P_GROUPS);
    for id in 0..HOLDERS {
        let (counters, mount) = f.holder(16);
        expect_ok(
            store.register_holder(HolderId(id), counters),
            format_args!("register {id}"),
        );
        expect_ok(
            store.attach(&pack("p"), HolderId(id), r),
            format_args!("attach {id}"),
        );
        mount.add(counter(r, 1), 1);
        // The id fits a u16: the counter of group 0 is the holder's number.
        mount.add(counter(r, 0), id as u16);
    }
    ensure_eq(p.holders(), HOLDERS as u32, "every holder holds");
    ensure_eq(
        p.group_readers(1),
        HOLDERS,
        "every holder's counter is summed",
    );
    ensure_eq(
        p.group_readers(0),
        HOLDERS * (HOLDERS - 1) / 2,
        "the counters of group 0 add up",
    );
    ensure_eq(p.group_readers(2), 0, "an untouched group counts 0");
    for id in (0..HOLDERS).step_by(2) {
        ensure_eq(
            store.drop_holder(HolderId(id)),
            1,
            format_args!("drop {id}"),
        );
    }
    ensure_eq(p.holders(), HOLDERS as u32 / 2, "half the holders are left");
    ensure_eq(
        p.group_readers(1),
        HOLDERS / 2,
        "the dropped holders are not summed",
    );
}

/// The spec of the pack `name` of `size` bytes.
fn spec_of(name: &str, size: u64) -> EntrySpec {
    EntrySpec {
        pack: pack(name),
        size,
    }
}

/// Holds of groups (section 5a.2 of `docs/design/resource-budgets.md`): a group is counted once
/// however many holders hold it (a hold says how many of its groups no holder held before), a
/// holder that holds a group already adds nothing, and a holder of a group is a holder of the
/// entry, counted once with a hold of the entry: so the entry is not removed. `drop_holder` ends
/// every hold of its holder and nothing of another's: a group another holder holds stays held, and
/// the entry is removable once no holder is left.
pub fn a_group_is_held_once_however_many_hold_it_until_its_last_holder_ends(
    f: &dyn EntryStoreFixture,
) {
    let store = f.store();
    let p = open(&*store, "p", P_CELLS * MIB);
    let spec = spec_of("p", P_CELLS * MIB);
    ensure_eq(
        expect_ok(store.hold_groups(HolderId(1), &spec, &[0, 1]), "hold 0, 1"),
        2,
        "two groups no holder held",
    );
    ensure_eq(
        (p.group_held(0), p.group_held(1), p.group_held(2)),
        (true, true, false),
        "groups 0 and 1 are held, 2 is not",
    );
    ensure(!p.group_held(P_GROUPS), "a group past the pack is not held");
    p.hold(HolderId(1));
    ensure_eq(
        p.holders(),
        1,
        "a holder of the entry and of its groups, once",
    );
    ensure_eq(
        expect_ok(store.hold_groups(HolderId(2), &spec, &[1, 2]), "hold 1, 2"),
        1,
        "group 1 is held already: only group 2 is new",
    );
    ensure_eq(
        expect_ok(store.hold_groups(HolderId(1), &spec, &[0]), "hold 0 again"),
        0,
        "a holder holds a group once",
    );
    ensure_eq(
        expect_ok(store.hold_groups(HolderId(3), &spec, &[]), "hold nothing"),
        0,
        "a hold of no group",
    );
    ensure_eq(
        p.holders(),
        2,
        "holders 1 and 2; a hold of no group is none",
    );
    ensure_eq(
        store.entries().first().map(|i| i.holders),
        Some(2),
        "the evictor reads both holders",
    );
    ensure_eq(
        store.remove(&pack("p")).ok(),
        Some(false),
        "an entry whose groups are held is not removed",
    );
    ensure(p.release(HolderId(1)), "the hold of the entry ends");
    ensure_eq(p.holders(), 2, "the holds of groups stay");

    ensure_eq(store.drop_holder(HolderId(1)), 1, "holder 1 ends on p");
    ensure_eq(
        (p.group_held(0), p.group_held(1), p.group_held(2)),
        (false, true, true),
        "group 0 is free; holder 2 still holds groups 1 and 2",
    );
    ensure_eq(p.holders(), 1, "holder 2 is left");
    ensure_eq(store.remove(&pack("p")).ok(), Some(false), "still held");
    ensure_eq(store.drop_holder(HolderId(2)), 1, "holder 2 ends on p");
    ensure_eq(
        (p.group_held(0), p.group_held(1), p.group_held(2)),
        (false, false, false),
        "no group is held",
    );
    ensure_eq(p.holders(), 0, "no holder is left");
    ensure_eq(
        store.drop_holder(HolderId(2)),
        0,
        "a second drop ends nothing",
    );
    ensure_eq(
        store.remove(&pack("p")).ok(),
        Some(true),
        "an entry nobody holds is removable",
    );
}

/// A hold of groups is all or none: a group past the pack's last ([`EntryError::CellOutOfRange`],
/// naming the group's first cell), a size other than the open entry's or than an earlier hold's
/// by name ([`EntryError::SizeMismatch`]), and a pack of more than `u32::MAX` cells
/// ([`EntryError::TooLarge`]) are refused, and nothing of the call is held. An open of a pack at a
/// size other than the one its holds by name were taken at is refused too, and opens nothing.
pub fn a_hold_of_groups_is_refused_whole_past_the_pack_or_at_another_size(
    f: &dyn EntryStoreFixture,
) {
    let store = f.store();
    let p = open(&*store, "p", P_CELLS * MIB);
    let spec = spec_of("p", P_CELLS * MIB);
    let past = EntryError::CellOutOfRange {
        pack: pack("p"),
        cell: 48,
        cells: 40,
    };
    expect_err(
        store.hold_groups(HolderId(1), &spec, &[0, P_GROUPS]),
        |e| same(e, &past),
        "a group past the pack",
    );
    ensure(!p.group_held(0), "nothing of a refused hold is held");
    ensure_eq(p.holders(), 0, "nor is the holder a holder");
    expect_err(
        store.hold_groups(HolderId(1), &spec_of("p", 41 * MIB), &[0]),
        |e| {
            same(
                e,
                &EntryError::SizeMismatch {
                    pack: pack("p"),
                    size: 41 * MIB,
                    existing: 40 * MIB,
                },
            )
        },
        "another size than the open entry's",
    );
    ensure(!p.group_held(0), "nothing held");

    let q = spec_of("q", 17 * MIB);
    expect_err(
        store.hold_groups(HolderId(1), &q, &[2]),
        |e| {
            same(
                e,
                &EntryError::CellOutOfRange {
                    pack: pack("q"),
                    cell: 32,
                    cells: 17,
                },
            )
        },
        "a group past a pack held by name",
    );
    ensure_eq(
        expect_ok(store.hold_groups(HolderId(1), &q, &[1]), "hold q by name"),
        1,
        "one group of q",
    );
    let other = EntryError::SizeMismatch {
        pack: pack("q"),
        size: 18 * MIB,
        existing: 17 * MIB,
    };
    expect_err(
        store.hold_groups(HolderId(2), &spec_of("q", 18 * MIB), &[0]),
        |e| same(e, &other),
        "another size than an earlier hold's by name",
    );
    expect_err(
        store.open(&spec_of("q", 18 * MIB)),
        |e| same(e, &other),
        "an open at another size than the holds by name",
    );
    ensure(
        store.get(&pack("q")).is_none(),
        "the refused open opened nothing",
    );
    let huge = (u64::from(u32::MAX) + 1) * MIB;
    expect_err(
        store.hold_groups(HolderId(1), &spec_of("huge", huge), &[0]),
        |e| {
            same(
                e,
                &EntryError::TooLarge {
                    pack: pack("huge"),
                    size: huge,
                },
            )
        },
        "a pack of more than u32::MAX cells",
    );
    ensure_eq(
        store.drop_holder(HolderId(2)),
        0,
        "the refused holder holds nothing",
    );
}

/// A hold of a pack that is not open is kept by name: the hold opens no entry, the group is
/// counted once by name too, and the entry the pack is opened into holds what the holders held,
/// each holder then a holder of the entry, until each ends. A holder that ends before the pack is
/// opened leaves nothing held in the entry.
pub fn a_pack_held_by_name_gives_its_holds_to_its_entry_when_it_is_opened(
    f: &dyn EntryStoreFixture,
) {
    let store = f.store();
    let q = spec_of("q", 17 * MIB);
    ensure_eq(
        expect_ok(store.hold_groups(HolderId(3), &q, &[]), "a hold of nothing"),
        0,
        "no group",
    );
    ensure_eq(
        expect_ok(
            store.hold_groups(HolderId(1), &q, &[1]),
            "holder 1 holds group 1",
        ),
        1,
        "a group no holder held",
    );
    ensure_eq(
        expect_ok(
            store.hold_groups(HolderId(2), &q, &[1, 0]),
            "holder 2 holds 0, 1",
        ),
        1,
        "group 1 is held by name already: only group 0 is new",
    );
    ensure(store.get(&pack("q")).is_none(), "a hold opens no entry");
    ensure_eq(store.packs(), Vec::new(), "nor lists one");
    let entry = expect_ok(store.open(&q), "open q");
    ensure_eq(
        (entry.group_held(0), entry.group_held(1)),
        (true, true),
        "the entry holds what was held by name",
    );
    ensure_eq(entry.holders(), 2, "holders 1 and 2 hold the entry");
    ensure_eq(
        store.remove(&pack("q")).ok(),
        Some(false),
        "a held entry is not removed",
    );
    ensure_eq(store.drop_holder(HolderId(1)), 1, "holder 1 ends");
    ensure(entry.group_held(1), "holder 2 still holds group 1");
    ensure_eq(store.drop_holder(HolderId(2)), 1, "holder 2 ends");
    ensure_eq(
        (entry.group_held(0), entry.group_held(1)),
        (false, false),
        "nothing is held",
    );
    drop(entry);
    ensure_eq(
        store.remove(&pack("q")).ok(),
        Some(true),
        "the entry is removable",
    );

    let r = spec_of("r", MIB);
    ensure_eq(
        expect_ok(store.hold_groups(HolderId(4), &r, &[0]), "hold r by name"),
        1,
        "one group of r",
    );
    ensure_eq(
        store.drop_holder(HolderId(4)),
        1,
        "a hold by name is released by its holder's end",
    );
    let entry = expect_ok(store.open(&r), "open r");
    ensure(!entry.group_held(0), "nothing is left to give the entry");
    ensure_eq(entry.holders(), 0, "no holder");
}

/// The order of a hold and the evictor's win (5a.2): the evictor wins a cell of an unheld group
/// (`present -> evicting`), a holder then holds the group, and the evictor's read of the group
/// after its win sees the hold, so it puts the cell back `present`; the cell's bytes are as they
/// were.
pub fn a_hold_taken_after_the_evictor_won_a_cell_is_seen_after_the_win(f: &dyn EntryStoreFixture) {
    let store = f.store();
    let p = open(&*store, "p", P_CELLS * MIB);
    publish(&*p, 17, 9);
    ensure(!p.group_held(1), "group 1 is not held");
    ensure(
        p.evict_cell_cas(17, EvictStep::Begin),
        "the evictor wins cell 17",
    );
    expect_ok(
        store.hold_groups(HolderId(1), &spec_of("p", P_CELLS * MIB), &[1]),
        "a holder holds group 1",
    );
    ensure(p.group_held(1), "the evictor sees the hold after its win");
    ensure(
        p.evict_cell_cas(17, EvictStep::Abort),
        "and puts the cell back",
    );
    ensure_eq(state_of(&*p, 17), Some(CellState::Present), "present");
    ensure_eq(
        expect_ok(p.read_cell(17), "read cell 17"),
        bytes(&*p, 17, 9),
        "the bytes are as they were",
    );
}
