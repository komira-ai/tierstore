//! The `EntryStore` conformance suite on the in-memory store of `tierstore-fetch-api`
//! (`MemEntryStore` with `MemCounters`): every case is its own test, `run_all` covers every case,
//! the checks panic with the messages the cases rely on, a store that breaks one contract is
//! caught by the case for that contract, and a store that cannot punch is held to the refusal.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

use tierstore_fetch_api::cell::CellState;
use tierstore_fetch_api::entry::{
    CellCounts, ClaimedCell, CommitReport, Entry, EntryError, EntryFds, EntryInfo, EntrySpec,
    EntryStore, EvictStep, HolderCounters, PunchReport, Settle, StateView,
};
use tierstore_fetch_api::fake::{MemCounters, MemEntryStore};
use tierstore_fetch_api::ids::{CellRun, HolderId, PackId};
use tierstore_fetch_api::page::CounterRegion;
use tierstore_harness::conformance::check::{ensure, ensure_eq, expect_err, expect_ok};
use tierstore_harness::conformance::{
    CASES, Case, EntryStoreFixture, MountCounters, entry_store, holders, run_all, store,
};

/// The mount's side of a [`MemCounters`].
struct Mount(Arc<MemCounters>);

impl MountCounters for Mount {
    fn add(&self, offset: u64, delta: u16) {
        self.0.add(offset, delta);
    }

    fn sub(&self, offset: u64, delta: u16) {
        self.0.add(offset, delta.wrapping_neg());
    }
}

/// Fresh `MemEntryStore`s; it keeps them to reach `restore_as_recheck`.
#[derive(Default)]
struct MemFixture {
    stores: Mutex<Vec<Arc<MemEntryStore>>>,
}

impl EntryStoreFixture for MemFixture {
    fn store(&self) -> Arc<dyn EntryStore> {
        let s = Arc::new(MemEntryStore::new());
        self.stores.lock().unwrap().push(s.clone());
        s
    }

    fn holder(&self, len: u64) -> (Arc<dyn HolderCounters>, Arc<dyn MountCounters>) {
        let counters = Arc::new(MemCounters::new(len));
        (counters.clone(), Arc::new(Mount(counters)))
    }

    fn restore_as_recheck(&self, store: &dyn EntryStore, pack: &PackId, cell: u32, bytes: &[u8]) {
        let stores = self.stores.lock().unwrap();
        let mem = stores
            .iter()
            .find(|s| std::ptr::addr_eq(Arc::as_ptr(s), store))
            .expect("a store of this fixture");
        mem.mem_entry(pack)
            .expect("an open pack")
            .restore_as_recheck(cell, bytes)
            .unwrap();
    }
}

macro_rules! cases {
    ($(($module:ident, $name:ident, $doc:literal)),* $(,)?) => {
        $(
            #[doc = $doc]
            #[test]
            fn $name() {
                $module::$name(&MemFixture::default());
            }
        )*

        /// The names of the tests above.
        const TESTED: &[&str] = &[$(stringify!($name)),*];
    };
}

cases! {
    (entry_store, new_entry_is_all_absent,
        "A new entry has every cell absent, counted so, unused and unheld; an empty pack has no cell."),
    (entry_store, claim_wins_each_absent_cell_once_in_ascending_order,
        "Claim wins absent cells once, ascending, and skips every other state and range."),
    (entry_store, abandon_returns_the_cell_to_absent,
        "Abandon returns a claimed cell to absent and it is claimable again."),
    (entry_store, publish_makes_the_cell_present_and_read_cell_returns_the_bytes,
        "Publish makes a cell present and read_cell returns its bytes, the short last cell included."),
    (entry_store, publish_of_the_wrong_length_returns_the_cell_to_absent,
        "A wrong-length publish errors and returns the cell to absent."),
    (entry_store, publish_of_a_cell_that_is_not_claimed_changes_nothing,
        "A publish of an unclaimed cell is NotClaimed and changes nothing."),
    (entry_store, mark_bad_then_expire_returns_the_cell_to_absent,
        "A bad cell is unclaimable and unreadable and expires to absent once."),
    (entry_store, settle_moves_recheck_cells_and_refuses_other_states,
        "Recheck cells settle to present or absent; no settle wins from another state."),
    (entry_store, evict_steps_keep_the_durable_bit_and_refuse_wrong_states,
        "The evictor's steps keep the durable bit and refuse wrong states; claimed cells are never changed."),
    (entry_store, punch_refuses_wrong_cells_with_no_effect,
        "Punch refuses non-evicting and out-of-range cells with no effect; empty runs report zeros."),
    (entry_store, punch_releases_runs_with_one_journal_sync_per_call,
        "Punch journals one record per run, syncs once per call, and Finish then leaves absent cells."),
    (entry_store, commit_batch_makes_written_present_cells_durable_once,
        "Commit makes only the present cells written since the last commit durable, one sync."),
    (entry_store, counts_sort_cells_by_state,
        "Counts sort cells by state and used is present + claimed + recheck."),
    (entry_store, touch_records_last_use_and_group_epochs,
        "Touch records the last use and group epochs, and a group outside the pack moves last use only."),
    (entry_store, read_cell_refuses_unreadable_cells,
        "read_cell refuses absent, claimed and out-of-range cells."),
    (store, open_returns_the_one_entry_of_a_pack,
        "Open gives one entry per pack, refuses another size and an oversized pack."),
    (store, open_as_gives_the_entry_open_gives,
        "Open as a holder gives the entry open gives, and refuses as open does."),
    (store, packs_and_entries_are_in_pack_order,
        "packs and entries list in pack order with each entry's info."),
    (store, remove_refuses_a_held_entry_and_removes_an_unheld_one,
        "Remove refuses a held entry and removes an unheld one."),
    (store, holds_count_distinct_holders_with_a_refcount_each,
        "Holds are a refcount per holder and holders counts distinct holders."),
    (holders, attach_takes_a_hold_and_group_readers_sum_the_attached_counters,
        "Attach takes a hold and group_readers sums the attached holders' counters per group."),
    (holders, attach_remaps_the_counters_to_the_regions_end_before_it_returns,
        "Attach remaps the server's mapping to the region's end before it returns."),
    (holders, attach_refuses_unknown_packs_unknown_holders_and_bad_regions,
        "Attach refuses unknown packs, unknown holders and bad regions, attaching nothing."),
    (holders, attach_of_the_same_region_again_is_idempotent,
        "A second attach of the same region takes no second hold."),
    (holders, a_second_different_region_is_refused_and_changes_nothing,
        "A different region for the same pack and holder is refused and changes nothing."),
    (holders, register_holder_keeps_the_first_registration_of_a_live_holder,
        "A second registration of a live holder keeps the first counters."),
    (holders, drop_holder_forgets_counters_and_releases_holds_so_eviction_proceeds,
        "drop_holder forgets counters and regions, releases holds, and eviction proceeds."),
    (holders, drop_holder_on_releases_the_named_packs_and_forgets_the_counters,
        "drop_holder_on releases each named pack once and forgets the counters."),
    (holders, a_dropped_holder_can_register_again_with_fresh_counters,
        "A dropped holder registers again with fresh counters."),
    (holders, a_flapping_connection_keeps_counters_regions_and_holds,
        "A flapping connection keeps counters, regions and the single hold."),
    (holders, two_hundred_holders_on_one_pack_are_all_served,
        "More than 128 holders on one pack are all attached and summed."),
    (holders, a_group_is_held_once_however_many_hold_it_until_its_last_holder_ends,
        "A held group is counted once, holds its entry, and stays held until its last holder ends."),
    (holders, a_hold_of_groups_is_refused_whole_past_the_pack_or_at_another_size,
        "A hold of groups past the pack, at another size or of a too large pack holds nothing."),
    (holders, a_pack_held_by_name_gives_its_holds_to_its_entry_when_it_is_opened,
        "A pack held by name opens nothing and gives its holds to its entry when opened."),
    (holders, a_hold_taken_after_the_evictor_won_a_cell_is_seen_after_the_win,
        "A hold taken after the evictor won a cell is seen by the evictor's read after the win."),
}

/// `run_all` passes on the in-memory store, and every case of `CASES` has a test of its own here
/// (and every test here names a case), so a case added to the suite without a test is caught.
#[test]
fn run_all_runs_every_case_and_every_case_has_its_own_test() {
    run_all(&MemFixture::default());
    let names: Vec<&str> = CASES.iter().map(|(n, _)| *n).collect();
    assert_eq!(
        names, TESTED,
        "CASES and the tests here list the same cases"
    );
    let mut sorted = names.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), names.len(), "case names are unique");
}

fn message(payload: Box<dyn Any + Send>) -> String {
    match payload.downcast::<String>() {
        Ok(s) => *s,
        Err(p) => (*p.downcast::<&str>().expect("a string panic")).to_owned(),
    }
}

fn panic_of(f: impl FnOnce()) -> Option<String> {
    catch_unwind(AssertUnwindSafe(f)).err().map(message)
}

/// The checks panic with `conformance:` and what broke, and pass silently when the contract
/// holds.
#[test]
fn the_checks_panic_with_the_clause_that_broke() {
    ensure(true, "fine");
    ensure_eq(1, 1, "fine");
    assert_eq!(expect_ok(Ok(5), "fine"), 5);
    expect_err(
        Err::<(), _>(EntryError::UnknownHolder {
            holder: HolderId(3),
        }),
        |e| matches!(e, EntryError::UnknownHolder { .. }),
        "fine",
    );
    assert_eq!(
        panic_of(|| ensure(false, "the claim")).as_deref(),
        Some("conformance: the claim")
    );
    assert_eq!(
        panic_of(|| ensure_eq(1, 2, "a count")).as_deref(),
        Some("conformance: a count: got 1, want 2")
    );
    assert_eq!(
        panic_of(|| {
            expect_ok::<()>(
                Err(EntryError::UnknownHolder {
                    holder: HolderId(3),
                }),
                "an open",
            );
        })
        .as_deref(),
        Some("conformance: an open: unexpected error: holder HolderId(3) is not registered")
    );
    assert_eq!(
        panic_of(|| expect_err(Ok(5), |_| true, "a refusal")).as_deref(),
        Some("conformance: a refusal: expected an error, got a success")
    );
    let wrong = panic_of(|| {
        expect_err(
            Err::<(), _>(EntryError::UnknownHolder {
                holder: HolderId(3),
            }),
            |e| matches!(e, EntryError::UnknownPack { .. }),
            "a kind",
        );
    });
    assert_eq!(
        wrong.as_deref(),
        Some("conformance: a kind: wrong error: UnknownHolder { holder: HolderId(3) }")
    );
}

/// Counters whose `ensure_len` does nothing: a store over them cannot make the mapping reach a
/// region.
#[derive(Debug)]
struct NoRemap(Arc<dyn HolderCounters>);

impl HolderCounters for NoRemap {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn ensure_len(&self, _len: u64) -> Result<(), EntryError> {
        Ok(())
    }

    fn load(&self, offset: u64) -> Option<u16> {
        self.0.load(offset)
    }
}

/// How a [`Faulty`] store breaks its contract.
#[derive(Clone, Copy)]
enum Fault {
    /// `attach` returns without the mapping reaching the region's end.
    NoRemap,
    /// `drop_holder` forgets nothing and reports nothing.
    DropForgetsNothing,
    /// `drop_holder_on` forgets nothing and reports nothing.
    DropOnForgetsNothing,
    /// `packs` and `entries` list in reverse pack order.
    ReversedOrder,
    /// `hold_groups` refuses every hold, as a store that keeps no hold of a group.
    NoGroupHolds,
    /// `hold_groups` says every group it was given is new, held before or not.
    CountsEveryGroup,
}

/// A `MemEntryStore` with one fault.
struct Faulty {
    inner: MemEntryStore,
    fault: Fault,
}

impl EntryStore for Faulty {
    fn open(&self, spec: &EntrySpec) -> Result<Arc<dyn Entry>, EntryError> {
        self.inner.open(spec)
    }

    fn get(&self, pack: &PackId) -> Option<Arc<dyn Entry>> {
        self.inner.get(pack)
    }

    fn remove(&self, pack: &PackId) -> Result<bool, EntryError> {
        self.inner.remove(pack)
    }

    fn packs(&self) -> Vec<PackId> {
        let mut packs = self.inner.packs();
        if matches!(self.fault, Fault::ReversedOrder) {
            packs.reverse();
        }
        packs
    }

    fn entries(&self) -> Vec<EntryInfo> {
        let mut entries = self.inner.entries();
        if matches!(self.fault, Fault::ReversedOrder) {
            entries.reverse();
        }
        entries
    }

    fn register_holder(
        &self,
        holder: HolderId,
        counters: Arc<dyn HolderCounters>,
    ) -> Result<(), EntryError> {
        let counters: Arc<dyn HolderCounters> = if matches!(self.fault, Fault::NoRemap) {
            Arc::new(NoRemap(counters))
        } else {
            counters
        };
        self.inner.register_holder(holder, counters)
    }

    fn attach(
        &self,
        pack: &PackId,
        holder: HolderId,
        region: CounterRegion,
    ) -> Result<(), EntryError> {
        self.inner.attach(pack, holder, region)
    }

    fn drop_holder(&self, holder: HolderId) -> u32 {
        if matches!(self.fault, Fault::DropForgetsNothing) {
            return 0;
        }
        self.inner.drop_holder(holder)
    }

    fn hold_groups(
        &self,
        holder: HolderId,
        spec: &EntrySpec,
        groups: &[u32],
    ) -> Result<u32, EntryError> {
        match self.fault {
            Fault::NoGroupHolds => Err(EntryError::Io {
                pack: spec.pack.clone(),
                op: "hold groups",
                source: std::io::Error::from(std::io::ErrorKind::Unsupported),
            }),
            Fault::CountsEveryGroup => self
                .inner
                .hold_groups(holder, spec, groups)
                .map(|_| u32::try_from(groups.len()).unwrap()),
            _ => self.inner.hold_groups(holder, spec, groups),
        }
    }

    fn drop_holder_on(&self, holder: HolderId, packs: &[PackId]) -> u32 {
        if matches!(self.fault, Fault::DropOnForgetsNothing) {
            return 0;
        }
        self.inner.drop_holder_on(holder, packs)
    }
}

/// The fixture of the in-memory store with a fault.
struct FaultyFixture(Fault);

impl EntryStoreFixture for FaultyFixture {
    fn store(&self) -> Arc<dyn EntryStore> {
        Arc::new(Faulty {
            inner: MemEntryStore::new(),
            fault: self.0,
        })
    }

    fn holder(&self, len: u64) -> (Arc<dyn HolderCounters>, Arc<dyn MountCounters>) {
        MemFixture::default().holder(len)
    }

    fn restore_as_recheck(&self, _: &dyn EntryStore, _: &PackId, _: u32, _: &[u8]) {}
}

fn caught(fault: Fault, case: Case) -> Option<String> {
    panic_of(|| case(&FaultyFixture(fault)))
}

/// A store whose `attach` does not remap before it returns is caught by the remap case, with the
/// clause named.
#[test]
fn a_store_that_does_not_remap_before_attach_returns_is_caught() {
    assert_eq!(
        caught(
            Fault::NoRemap,
            holders::attach_remaps_the_counters_to_the_regions_end_before_it_returns
        )
        .as_deref(),
        Some("conformance: attach returned before the mapping reached the region's end")
    );
}

/// A store whose `drop_holder` forgets nothing is caught by the lifeline case: it reports no
/// released entry.
#[test]
fn a_store_whose_drop_holder_forgets_nothing_is_caught() {
    assert_eq!(
        caught(
            Fault::DropForgetsNothing,
            holders::drop_holder_forgets_counters_and_releases_holds_so_eviction_proceeds,
        )
        .as_deref(),
        Some("conformance: three entries released the holder: got 0, want 3")
    );
}

/// A store that keeps no hold of a group is caught by the case of holds of groups at its first
/// hold.
#[test]
fn a_store_that_keeps_no_holds_of_groups_is_caught() {
    let message = caught(
        Fault::NoGroupHolds,
        holders::a_group_is_held_once_however_many_hold_it_until_its_last_holder_ends,
    );
    assert!(
        message.as_deref().is_some_and(|m| m
            .starts_with("conformance: hold 0, 1: unexpected error: ")
            && m.ends_with(": hold groups: unsupported")),
        "{message:?}"
    );
}

/// A store that counts a group held already as new (so a group two holders hold would be charged
/// twice) is caught by the case of holds of groups, with the clause named.
#[test]
fn a_store_that_counts_a_held_group_again_is_caught() {
    assert_eq!(
        caught(
            Fault::CountsEveryGroup,
            holders::a_group_is_held_once_however_many_hold_it_until_its_last_holder_ends,
        )
        .as_deref(),
        Some("conformance: group 1 is held already: only group 2 is new: got 2, want 1")
    );
}

/// A store whose `drop_holder_on` forgets nothing is caught by its case: it reports no released
/// entry.
#[test]
fn a_store_whose_drop_holder_on_forgets_nothing_is_caught() {
    assert_eq!(
        caught(
            Fault::DropOnForgetsNothing,
            holders::drop_holder_on_releases_the_named_packs_and_forgets_the_counters,
        )
        .as_deref(),
        Some("conformance: two named entries released the holder: got 0, want 2")
    );
}

/// A store that lists entries out of pack order is caught by the listing case.
#[test]
fn a_store_that_lists_packs_out_of_order_is_caught() {
    let message = caught(
        Fault::ReversedOrder,
        store::packs_and_entries_are_in_pack_order,
    );
    assert!(
        message.is_some_and(|m| m.starts_with("conformance: packs in pack order: got ")),
        "the listing case names the clause"
    );
}

/// An entry of the in-memory store on a volume that cannot punch inside a file (5.6 (b)): a
/// non-empty punch is refused with an I/O error of the kind given (`Unsupported` for a store that
/// keeps the contract) before any effect; every other call is the in-memory entry's.
struct NoPunch(Arc<dyn Entry>, std::io::ErrorKind);

impl Entry for NoPunch {
    fn pack(&self) -> &PackId {
        self.0.pack()
    }

    fn size(&self) -> u64 {
        self.0.size()
    }

    fn state(&self) -> &dyn StateView {
        self.0.state()
    }

    fn claim(&self, run: CellRun) -> Vec<ClaimedCell> {
        self.0.claim(run)
    }

    fn abandon(&self, cell: ClaimedCell) {
        self.0.abandon(cell);
    }

    fn publish(&self, cell: ClaimedCell, bytes: &[u8]) -> Result<(), EntryError> {
        self.0.publish(cell, bytes)
    }

    fn mark_bad(&self, cell: ClaimedCell) {
        self.0.mark_bad(cell);
    }

    fn evict_cell_cas(&self, cell: u32, step: EvictStep) -> bool {
        self.0.evict_cell_cas(cell, step)
    }

    /// The cells are checked first, as a store that punches checks them; then a non-empty batch
    /// is refused.
    fn punch(&self, runs: &[CellRun]) -> Result<PunchReport, EntryError> {
        let pack = self.0.pack().clone();
        for cell in runs.iter().flat_map(|r| r.cells()) {
            match self.0.state().load(cell) {
                None => {
                    return Err(EntryError::CellOutOfRange {
                        pack,
                        cell,
                        cells: self.0.state().cell_count(),
                    });
                }
                Some(b) if b.state() != Some(CellState::Evicting) => {
                    return Err(EntryError::NotEvicting { pack, cell });
                }
                Some(_) => {}
            }
        }
        if runs.iter().all(|r| r.count == 0) {
            return Ok(PunchReport::default());
        }
        Err(EntryError::Io {
            pack,
            op: "punch",
            source: std::io::Error::from(self.1),
        })
    }

    fn settle(&self, cell: u32, how: Settle) -> bool {
        self.0.settle(cell, how)
    }

    fn group_readers(&self, group: u32) -> u64 {
        self.0.group_readers(group)
    }

    fn counts(&self) -> CellCounts {
        self.0.counts()
    }

    fn last_use(&self) -> u64 {
        self.0.last_use()
    }

    fn touch(&self, now_ms: u64, group: u32) {
        self.0.touch(now_ms, group);
    }

    fn touch_epoch(&self, group: u32) -> Option<u32> {
        self.0.touch_epoch(group)
    }

    fn read_cell(&self, cell: u32) -> Result<Vec<u8>, EntryError> {
        self.0.read_cell(cell)
    }

    fn fds(&self) -> Option<EntryFds<'_>> {
        self.0.fds()
    }

    fn hold(&self, holder: HolderId) {
        self.0.hold(holder);
    }

    fn release(&self, holder: HolderId) -> bool {
        self.0.release(holder)
    }

    fn holders(&self) -> u32 {
        self.0.holders()
    }

    fn group_held(&self, group: u32) -> bool {
        self.0.group_held(group)
    }

    fn commit_batch(&self) -> Result<CommitReport, EntryError> {
        self.0.commit_batch()
    }
}

/// The in-memory store whose entries cannot punch ([`NoPunch`]), refusing with the kind given.
struct NoPunchStore(Arc<MemEntryStore>, std::io::ErrorKind);

impl EntryStore for NoPunchStore {
    fn open(&self, spec: &EntrySpec) -> Result<Arc<dyn Entry>, EntryError> {
        Ok(Arc::new(NoPunch(self.0.open(spec)?, self.1)))
    }

    fn get(&self, pack: &PackId) -> Option<Arc<dyn Entry>> {
        self.0
            .get(pack)
            .map(|e| Arc::new(NoPunch(e, self.1)) as Arc<dyn Entry>)
    }

    fn remove(&self, pack: &PackId) -> Result<bool, EntryError> {
        self.0.remove(pack)
    }

    fn packs(&self) -> Vec<PackId> {
        self.0.packs()
    }

    fn entries(&self) -> Vec<EntryInfo> {
        self.0.entries()
    }

    fn register_holder(
        &self,
        holder: HolderId,
        counters: Arc<dyn HolderCounters>,
    ) -> Result<(), EntryError> {
        self.0.register_holder(holder, counters)
    }

    fn attach(
        &self,
        pack: &PackId,
        holder: HolderId,
        region: CounterRegion,
    ) -> Result<(), EntryError> {
        self.0.attach(pack, holder, region)
    }

    fn drop_holder(&self, holder: HolderId) -> u32 {
        self.0.drop_holder(holder)
    }

    fn hold_groups(
        &self,
        holder: HolderId,
        spec: &EntrySpec,
        groups: &[u32],
    ) -> Result<u32, EntryError> {
        self.0.hold_groups(holder, spec, groups)
    }
}

/// Stores that cannot punch, under a fixture that says they can (`says_punches`) or that they
/// cannot.
struct NoPunchFixture {
    says_punches: bool,
    refusal: std::io::ErrorKind,
    stores: Mutex<Vec<Arc<NoPunchStore>>>,
}

impl NoPunchFixture {
    fn new(says_punches: bool) -> Self {
        Self::refusing(says_punches, std::io::ErrorKind::Unsupported)
    }

    fn refusing(says_punches: bool, refusal: std::io::ErrorKind) -> Self {
        Self {
            says_punches,
            refusal,
            stores: Mutex::new(Vec::new()),
        }
    }
}

impl EntryStoreFixture for NoPunchFixture {
    fn store(&self) -> Arc<dyn EntryStore> {
        let s = Arc::new(NoPunchStore(Arc::new(MemEntryStore::new()), self.refusal));
        self.stores.lock().unwrap().push(s.clone());
        s
    }

    fn holder(&self, len: u64) -> (Arc<dyn HolderCounters>, Arc<dyn MountCounters>) {
        MemFixture::default().holder(len)
    }

    fn restore_as_recheck(&self, store: &dyn EntryStore, pack: &PackId, cell: u32, bytes: &[u8]) {
        let stores = self.stores.lock().unwrap();
        let s = stores
            .iter()
            .find(|s| std::ptr::addr_eq(Arc::as_ptr(s), store))
            .expect("a store of this fixture");
        s.0.mem_entry(pack)
            .expect("an open pack")
            .restore_as_recheck(cell, bytes)
            .unwrap();
    }

    fn punches(&self) -> bool {
        self.says_punches
    }
}

/// A store that cannot punch and whose fixture says so passes every case: the punch case holds
/// it to the refusal (cells left evicting with their bytes, then aborted to present).
#[test]
fn a_store_that_cannot_punch_and_says_so_passes_every_case() {
    run_all(&NoPunchFixture::new(false));
}

/// A store that refuses to punch while its fixture says it punches is caught by the punch case.
#[test]
fn a_store_that_refuses_a_punch_it_claims_to_make_is_caught() {
    let message = panic_of(|| {
        entry_store::punch_releases_runs_with_one_journal_sync_per_call(&NoPunchFixture::new(true));
    });
    assert!(
        message.is_some_and(|m| m.starts_with("conformance: punch of two runs: unexpected error")),
        "the punch case names the clause"
    );
}

/// A store that punches while its fixture says it cannot is caught by the punch case: the
/// refusal is the contract of such a store.
#[test]
fn a_store_that_punches_where_it_says_it_cannot_is_caught() {
    struct SaysNoPunch(MemFixture);

    impl EntryStoreFixture for SaysNoPunch {
        fn store(&self) -> Arc<dyn EntryStore> {
            self.0.store()
        }

        fn holder(&self, len: u64) -> (Arc<dyn HolderCounters>, Arc<dyn MountCounters>) {
            self.0.holder(len)
        }

        fn restore_as_recheck(&self, s: &dyn EntryStore, p: &PackId, c: u32, b: &[u8]) {
            self.0.restore_as_recheck(s, p, c, b);
        }

        fn punches(&self) -> bool {
            false
        }
    }

    assert_eq!(
        panic_of(|| {
            entry_store::punch_releases_runs_with_one_journal_sync_per_call(&SaysNoPunch(
                MemFixture::default(),
            ));
        })
        .as_deref(),
        Some("conformance: a punch on a store that cannot punch: expected an error, got a success")
    );
}

/// A store that cannot punch but refuses with another error than `Unsupported` is caught: the
/// evictor falls back to whole entries only on that refusal.
#[test]
fn a_store_that_refuses_a_punch_with_another_error_is_caught() {
    let message = panic_of(|| {
        entry_store::punch_releases_runs_with_one_journal_sync_per_call(&NoPunchFixture::refusing(
            false,
            std::io::ErrorKind::PermissionDenied,
        ));
    });
    assert!(
        message.is_some_and(|m| m
            .starts_with("conformance: a punch on a store that cannot punch: wrong error: Io {")),
        "the punch case names the clause"
    );
}
