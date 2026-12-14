//! The budgets of the machine's manager in a hand-over: the memory and tierstore's half of the
//! machine's table of open files are split between the two processes, so that both together stay
//! within that half; the process's own limit of descriptors, the connections and the carve-outs
//! are not; with no table read, no part of the descriptors is split.

use tierstore_limits::Resource::{Descriptors, FrontConnections, Memory, S3Connections};

use super::super::{Fixed, read};
use super::{Fake, GIB, every_user};

/// Asserts that on a Linux machine whose `fs.file-max` is lowered to 262,144 (under a soft limit of
/// 1,048,576), each of the two processes of a hand-over budgets from half of tierstore's half of
/// the table: the descriptors' budget is 129,762 alone (131,072 less the headroom of 1,310), the
/// elastic pool 104,978 once the carve-outs of 24,784 are taken, and in the overlap the budget
/// with the carve-outs is 64,881, so that the two processes together hold at most 129,762, within
/// the 131,072 of tierstore's half; and that the end of the overlap gives the whole budget back.
/// The Mac of a whole table of 491,520 and a `kern.maxfilesperproc` of 245,760 budgets 243,303
/// alone and 121,651 in the overlap: the two together stay within half of its table. Catches the
/// two processes of a hand-over each budgeting from the whole of tierstore's half, which together
/// take the machine's whole table (two processes of a Mac were each allowed 245,760 of its
/// 491,520), and a split of the carve-outs.
#[test]
fn the_two_processes_of_a_hand_over_budget_within_half_of_the_file_table() {
    let lowered = Fake {
        cap: Some(262_144),
        table: Some(262_144),
        ..Fake::linux(1_048_576)
    };
    let machine = read(&lowered, &every_user());
    assert_eq!(machine.descriptors.total, 131_072);
    assert_eq!((machine.headroom, machine.carved()), (1_310, 24_784));
    let manager = machine.manager();
    let alone = manager.row(Descriptors);
    assert_eq!((alone.budget, alone.carved), (104_978, 24_784));
    assert_eq!(alone.budget, machine.descriptors.budget);
    assert!(manager.begin_overlap().is_some());
    let split = manager.row(Descriptors);
    assert_eq!((split.budget, split.carved), (40_097, 24_784));
    assert!(2 * (split.budget + split.carved) <= 262_144 / 2);
    assert!(manager.end_overlap());
    assert_eq!(manager.row(Descriptors).budget, 104_978);

    let mac = Fake {
        per_proc: Some(245_760),
        table: Some(491_520),
        ..Fake::linux(245_760)
    };
    let manager = read(&mac, &Fixed::default()).manager();
    assert_eq!(manager.row(Descriptors).budget, 243_303);
    manager.begin_overlap();
    assert_eq!(manager.row(Descriptors).budget, 121_651);
    assert!(2 * manager.row(Descriptors).budget <= 491_520 / 2);
}

/// Asserts that a process whose own limit of descriptors (a soft limit of 65,536) is below its
/// half of a table of 4,194,304 keeps its whole budget in a hand-over (64,881, the headroom of 655
/// taken): the limit is its own, not the machine's; and that a machine whose table cannot be read
/// splits no part of the descriptors either; while the memory is halved in both (8 GiB of 16 GiB
/// RAM to 4 GiB). Catches a split of the soft limit, which would halve a process that is far from
/// the machine's table for nothing.
#[test]
fn the_process_limit_of_descriptors_is_not_split() {
    let roomy = Fake {
        table: Some(4_194_304),
        ..Fake::linux(65_536)
    };
    for os in [roomy, Fake::linux(65_536)] {
        let manager = read(&os, &Fixed::default()).manager();
        assert_eq!(manager.row(Descriptors).budget, 64_881);
        assert_eq!(manager.row(Memory).budget, 8 * GIB);
        manager.begin_overlap();
        assert_eq!(manager.row(Descriptors).budget, 64_881);
        assert_eq!(manager.row(Memory).budget, 4 * GIB);
    }
}

/// Asserts that the S3 and the front connections of a cache node keep the budgets the settings give
/// them in a hand-over (64 slots, the 8,192 of the S3 front and the 64 of the OCI front), and the
/// carve-outs of the descriptors stay whole (139,472). Catches a split of what each process has of
/// its own: its pools and listening sockets would be halved for the length of every hand-over.
#[test]
fn s3_and_front_budgets_are_not_split() {
    let manager = read(&Fake::linux(1_048_576), &every_user()).manager();
    manager.begin_overlap();
    assert_eq!(manager.row(S3Connections).budget, 64);
    assert_eq!(manager.row(FrontConnections).budget, 8192 + 64);
    assert_eq!(manager.row(Descriptors).carved, 139_472);
}
