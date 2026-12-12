# The cost of the one LRU at scale: counted, and to be timed

Retiring the guessed bounds of open entries (step 11 of `docs/design/resource-budgets.md`) makes
200,000 to 400,000 open entries normal. This page says what an open, a mount, a sweep and a drop
of a store cost at that size. The tests count the cost in operations, which the repository can
check on every pull request; the time of the same operations is a manual measurement on a node,
not a gate.

## Counted (every pull request)

Each bound is asserted by the test named beside it. The manager's tests run with 400,000 items on
one manager (`crates/tierstore-limits/src/tests/scale.rs`); the store's with 20,000 real entries,
60,000 descriptors, on Linux (`crates/tierstore-entry/src/inproc_tests/scale_tests.rs`, one test
whose steps are the functions named below). "Lock" is the manager's own lock in the first table
and the lock of the store's map of entries in the second.

| Operation, 400,000 items | Bound | Test |
|---|---|---|
| a touch | no lock | `touch_takes_no_manager_lock` |
| a release, a refund, a fixed lease's drop, a listed lease's drop, no request waiting | no lock | `release_with_no_waiters_takes_no_manager_lock` |
| one sweep at 91% | examines 4,096 items (the scan cap), at most 132 locks: 3, then 2 for each batch of 64, then 1 | `a_sweep_examines_at_most_scan_cap_items_at_400k` |
| the sweep from 91% to 80% (48,000 items let go) | 12 calls, each as above | `a_sweep_from_91_percent_reaches_80_percent_in_12_sweeps_at_400k_each_examining_at_most_scan_cap` |
| room for one item, budget full | 17 items let go (1 and the inline batch of 16), 5 locks | `make_room_for_one_item_at_400k_lets_go_of_17_and_takes_the_lock_5_times` |
| a 1,000-item admit, budget full | 1,016 items let go in 17 batches, 35 locks; then 1 lock for each item listed | `a_1000_item_admit_at_400k_takes_the_lock_35_times_and_once_per_item_listed` |

| Operation, 20,000 entries | Bound | Step |
|---|---|---|
| an open of a pack that is open | 1 lock, nothing synced | `an_open_of_an_already_open_pack_takes_the_map_lock_once` |
| a mount of 1,000 open packs (an open and an attach each) | 2,000 locks; its holder's drop on those packs: 1 | `a_1000_pack_mount_takes_the_map_lock_2000_times_and_its_drop_once` |
| one sweep at 91% (2,400 entries let go) | examines 2,400; at most 4,839 locks: 1 for the census, 1 for each batch of 64, 2 for each entry; no fold, no sync, no look at a file with the map locked | `a_sweep_from_91_percent_lets_go_of_2400_entries_examining_at_most_scan_cap_with_at_most_4839_map_locks_no_fold_no_sync` |
| room for one entry, budget full | 17 entries let go, at most 36 locks, no fold, no sync | `relief_frees_a_descriptor_with_zero_folds_and_zero_fsyncs` |
| an open of a new pack, budget full | at most 38 locks; no fold; 3 syncs, all the new entry's own | `an_open_at_a_full_budget_takes_the_map_lock_at_most_38_times_and_syncs_only_its_own_3` |
| a touch of every entry | no lock | `touch_takes_no_map_lock` |
| a drop of every unused entry (n) | no look at a file with the map locked; at most 2n + 1 locks | `drop_unused_takes_no_stat_under_the_map_lock` |

None of these grows with what else the list or the store holds, except the census of a sweep,
which reads every open entry once under the map's lock (only inside a sweep that runs), and a
sweep's whole work, which is bounded by the scan cap.

## Timed (by hand, on a node)

To run before step 11, after it, and after step 13, on one Linux node and one macOS node, with the
numbers pasted in the pull request of each step and added here:

1. the open of a pack that is open already, and of a new pack, with 200,000 entries open;
2. a mount of a tree of 1,000 packs, from the client's first request to the last pack attached;
3. the hand-over of the node with 200,000 idle entries open, from the successor's start to the
   predecessor's exit.

`fsbench` times the read path of a mount (`stat`, `open`, `read`, `close` of each file) and the
storm of the io_uring transport; it has no step that opens packs on their own, mounts a tree or
hands a node over, so these runs need such a step first. That work is
komira-ai/tierstore#905.
