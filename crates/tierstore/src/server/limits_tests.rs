//! The budgets a start reads (`limits.rs`): the formulas over a fake operating system, the files
//! of `/proc` and `/sys/fs/cgroup` read under a scratch root, the carve-outs each role of the
//! configuration file has, the lines a start logs and the rows `/metricz` shows.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::io;

use tierstore_limits::{Charge, HELD, Resource};
use tierstore_testkit::dir::TestDir;
use tracing::Level;
use tracing::subscriber::with_default;

use super::{
    BUDGET, CARVED, FALLBACK_DESCRIPTORS, FALLBACK_RAM, Fixed, Machine, Os, Read, RealOs, Source,
    cgroup_limit, file_cap, number, ram_of, read, render,
};
use crate::server::build_info::stderr_log::LineLog;
use crate::server::config::settings_from_text;
use crate::server::config_testing::{DEFAULTS, GOLDEN, MINIMAL, oci_interface};
use crate::server::testing::Rig;

const GIB: u64 = 1 << 30;

/// An operating system whose every answer the test sets. A soft limit it is set to is what it
/// then answers, unless it refuses the set; every set asked for is kept, in order.
struct Fake {
    soft: Result<u64, &'static str>,
    hard: Result<u64, &'static str>,
    refuse_set: Option<&'static str>,
    set: Cell<Option<u64>>,
    asked: RefCell<Vec<u64>>,
    per_proc: Option<u64>,
    cap: Option<u64>,
    table: Option<u64>,
    ram: Result<u64, &'static str>,
    cgroup: Option<u64>,
}

impl Fake {
    /// A Linux machine with `soft` descriptors, a hard limit of the same, no lower cap, 16 GiB of
    /// RAM and no cgroup limit.
    fn linux(soft: u64) -> Fake {
        Fake {
            soft: Ok(soft),
            hard: Ok(soft),
            refuse_set: None,
            set: Cell::new(None),
            asked: RefCell::new(Vec::new()),
            per_proc: None,
            cap: None,
            table: None,
            ram: Ok(16 * GIB),
            cgroup: None,
        }
    }
}

impl Os for Fake {
    fn nofile_soft(&self) -> io::Result<u64> {
        match self.set.get() {
            Some(set) => Ok(set),
            None => self.soft.map_err(io::Error::other),
        }
    }
    fn nofile_hard(&self) -> io::Result<u64> {
        self.hard.map_err(io::Error::other)
    }
    fn set_nofile_soft(&self, soft: u64) -> io::Result<()> {
        self.asked.borrow_mut().push(soft);
        match self.refuse_set {
            Some(why) => Err(io::Error::other(why)),
            None => {
                self.set.set(Some(soft));
                Ok(())
            }
        }
    }
    fn max_files_per_proc(&self) -> Option<u64> {
        self.per_proc
    }
    fn system_file_cap(&self) -> Option<u64> {
        self.cap
    }
    fn file_table(&self) -> Option<u64> {
        self.table
    }
    fn ram_bytes(&self) -> io::Result<u64> {
        self.ram.map_err(io::Error::other)
    }
    fn memory_cgroup_limit(&self) -> Option<u64> {
        self.cgroup
    }
}

/// A cache node of the farm's Linux shape: one S3 upstream (64 slots), the S3 front's 8,192
/// connections, an OCI front of 64, a hand-off and a put directory.
fn every_user() -> Fixed {
    Fixed {
        s3_slots: 64,
        front: 8192,
        oci_front: 64,
        handoff: true,
        staged: true,
    }
}

/// The lines `emit` logs at info and above.
fn logged(emit: impl FnOnce()) -> String {
    #[derive(Clone, Default)]
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl io::Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let sink = Sink::default();
    with_default(LineLog::new(sink.clone(), Level::INFO), emit);
    String::from_utf8(sink.0.lock().unwrap().clone()).unwrap()
}

/// Asserts that on a Linux machine of 1,048,576 descriptors every fixed user is carved out by
/// name and amount, the headroom is 1% (10,485) and the budget is what is left: 1,048,576 less
/// 139,472 less 10,485. Catches a carve-out left out of the sum, the S3 slots counted once
/// instead of twice, and the staged files carved past their bound of 131,072.
#[test]
fn descriptor_budget_is_total_less_carveouts_and_headroom() {
    let machine = read(&Fake::linux(1_048_576), &every_user());
    assert_eq!(
        machine.carves,
        [
            ("s3", 128),
            ("front", 8192),
            ("oci_front", 64),
            ("handoff", 16),
            ("staged_files", 131_072),
        ]
    );
    assert_eq!(machine.carved(), 139_472);
    assert_eq!(machine.headroom, 10_485);
    assert_eq!(
        machine.descriptors,
        Read {
            total: 1_048_576,
            budget: 1_048_576 - 139_472 - 10_485,
            source: Source::Rlimit,
        }
    );
}

/// Asserts that the total of a Mac is the lower of the soft limit and `kern.maxfilesperproc`,
/// either way round, with the source of the lower, and that the staged files are carved as an
/// eighth of that total. Catches a total that takes the soft limit alone, and a source that names
/// the higher of the two.
#[test]
fn macos_total_is_the_lower_of_rlimit_and_maxfilesperproc() {
    let mac = |soft, per_proc| Fake {
        per_proc: Some(per_proc),
        ..Fake::linux(soft)
    };
    let staged = Fixed {
        staged: true,
        ..Fixed::default()
    };
    let capped = read(&mac(245_760, 10_240), &staged);
    assert_eq!(capped.descriptors.total, 10_240);
    assert_eq!(capped.descriptors.source, Source::MaxFilesPerProc);
    assert_eq!(capped.carves, [("staged_files", 1280)]);
    let soft = read(&mac(10_240, 245_760), &staged);
    assert_eq!(soft.descriptors.total, 10_240);
    assert_eq!(soft.descriptors.source, Source::Rlimit);
    let tie = read(&mac(10_240, 10_240), &staged);
    assert_eq!(tie.descriptors.source, Source::Rlimit);
}

/// Asserts that the system's cap (`fs.file-max`, `fs.nr_open`) lowers the total only when it is
/// below the soft limit, and is then named as the source; equal or above, the soft limit stays.
/// Catches a cap taken whatever its value, and a cap that is never applied.
#[test]
fn system_cap_lowers_the_total_when_below_the_rlimit() {
    let with_cap = |cap| Fake {
        cap: Some(cap),
        ..Fake::linux(1_048_576)
    };
    let none = Fixed::default();
    let lower = read(&with_cap(65_536), &none);
    assert_eq!(
        (lower.descriptors.total, lower.descriptors.source),
        (65_536, Source::FileMax)
    );
    for cap in [1_048_576, 9_223_372_036_854_775_807] {
        let above = read(&with_cap(cap), &none);
        assert_eq!(
            (above.descriptors.total, above.descriptors.source),
            (1_048_576, Source::Rlimit)
        );
    }
    let both = Fake {
        per_proc: Some(4096),
        cap: Some(2048),
        ..Fake::linux(10_240)
    };
    assert_eq!(read(&both, &none).descriptors.source, Source::FileMax);
}

/// Asserts that a Mac whose `kern.maxfilesperproc` is 245,760 and whose whole table of open files
/// (`kern.maxfiles`) is 491,520 budgets alone from the lower of its own limit and tierstore's half
/// of the table (both 245,760, so the source stays `rlimit`), and that the line of the descriptors
/// logs the table and that half, word for word; that a table whose half is below the soft limit
/// lowers the total to it, named `table-share`; and that a table whose half is above the other
/// bounds (Linux's `fs.file-max` of 2^63 - 1) changes nothing, nor does a tie. The split of that
/// half between the two processes of a hand-over is asserted in `limits_overlap_tests.rs`. Catches
/// a total of `kern.maxfilesperproc` alone where the table is smaller, and a half of the table
/// taken whatever the other bounds.
#[test]
fn the_total_is_at_most_the_process_share_of_the_file_table() {
    let mac = Fake {
        per_proc: Some(245_760),
        table: Some(491_520),
        ..Fake::linux(245_760)
    };
    let machine = read(&mac, &Fixed::default());
    assert_eq!(
        (
            machine.descriptors.total,
            machine.descriptors.source.clone()
        ),
        (245_760, Source::Rlimit)
    );
    assert_eq!(
        logged(|| machine.log()).lines().next(),
        Some(
            "tierstore: the budget of a resource resource=\"descriptors\" budget=243303 \
             unit=\"descriptors\" source=rlimit total=245760 headroom=2457 \
             soft_was=245760 soft=245760 soft_stop=hard file_table=491520 share=245760"
        )
    );
    let small = Fake {
        per_proc: Some(245_760),
        table: Some(262_144),
        ..Fake::linux(245_760)
    };
    let machine = read(&small, &Fixed::default());
    assert_eq!(
        (machine.descriptors.total, machine.descriptors.source),
        (131_072, Source::TableShare)
    );
    let linux = Fake {
        table: Some(9_223_372_036_854_775_807),
        ..Fake::linux(1_048_576)
    };
    let machine = read(&linux, &Fixed::default());
    assert_eq!(
        (machine.descriptors.total, machine.descriptors.source),
        (1_048_576, Source::Rlimit)
    );
    let tie = Fake {
        table: Some(2 * 1_048_576),
        ..Fake::linux(1_048_576)
    };
    assert_eq!(
        read(&tie, &Fixed::default()).descriptors.source,
        Source::Rlimit
    );
}

/// Asserts that a small limit keeps a headroom of 256, not 1% of it, and that from 25,600 up the
/// headroom is 1%. Catches a headroom of 1% alone, which leaves 20 of 2,048 for what is not
/// modelled.
#[test]
fn headroom_floor_of_256_on_a_small_limit() {
    let small = read(&Fake::linux(2048), &Fixed::default());
    assert_eq!((small.headroom, small.descriptors.budget), (256, 1792));
    assert_eq!(read(&Fake::linux(25_600), &Fixed::default()).headroom, 256);
    assert_eq!(read(&Fake::linux(25_700), &Fixed::default()).headroom, 257);
}

/// Asserts that carve-outs over half of the descriptors log a warning, word for word, and that
/// carve-outs of exactly half do not. Catches a warning that is never given and one given at
/// every start.
#[test]
fn carveouts_over_half_log_a_warning() {
    let front = |n| Fixed {
        front: n,
        ..Fixed::default()
    };
    let over = read(&Fake::linux(10_240), &front(5121));
    let text = logged(|| over.log());
    let warning = "tierstore: the carve-outs take more than half of the descriptors \
                   carved=5121 total=10240\n";
    assert!(text.ends_with(warning), "{text}");
    let half = read(&Fake::linux(10_240), &front(5120));
    assert!(!logged(|| half.log()).contains("more than half"));
}

/// Asserts that carve-outs larger than the whole total leave a budget of 64, not 0 and not a
/// wrapped number, and that the manager's budget is then 64 with the carve-outs still exported.
/// Catches a subtraction that wraps and a budget that is floored before the headroom.
#[test]
fn budget_floor_of_64() {
    let machine = read(&Fake::linux(1024), &every_user());
    assert_eq!(machine.descriptors.budget, 64);
    let just_over = read(
        &Fake::linux(1024),
        &Fixed {
            front: 1024 - 256 - 64 + 1,
            ..Fixed::default()
        },
    );
    assert_eq!(just_over.descriptors.budget, 64);
    let just_at = read(
        &Fake::linux(1024),
        &Fixed {
            front: 1024 - 256 - 65,
            ..Fixed::default()
        },
    );
    assert_eq!(just_at.descriptors.budget, 65);
    let manager = machine.manager();
    assert_eq!(manager.row(Resource::Descriptors).budget, 64);
    assert_eq!(manager.row(Resource::Descriptors).carved, machine.carved());
}

/// Asserts that the memory budget is half the lower of the RAM and the cgroup's limit, named by
/// the source of the lower: a lower cgroup, no cgroup, a higher one. Catches a budget of the RAM
/// whatever the cgroup, and the whole memory taken instead of half.
#[test]
fn memory_is_half_of_the_lower_of_ram_and_cgroup() {
    let cgroup = |limit| Fake {
        cgroup: limit,
        ..Fake::linux(1024)
    };
    let none = Fixed::default();
    let lower = read(&cgroup(Some(4 * GIB)), &none).memory;
    assert_eq!(
        lower,
        Read {
            total: 4 * GIB,
            budget: 2 * GIB,
            source: Source::Cgroup,
        }
    );
    let unlimited = read(&cgroup(None), &none).memory;
    assert_eq!((unlimited.budget, unlimited.source), (8 * GIB, Source::Ram));
    let higher = read(&cgroup(Some(64 * GIB)), &none).memory;
    assert_eq!((higher.budget, higher.source), (8 * GIB, Source::Ram));
    let odd = read(
        &Fake {
            ram: Ok(u64::MAX),
            ..Fake::linux(1024)
        },
        &none,
    );
    assert_eq!(odd.memory.budget, u64::MAX / 2);
}

/// Asserts that the budget of the tree lists the mount provider's preparations hold is an eighth
/// of the memory budget, named by its source, and never under the largest list a preparation
/// reads, so that any list it may read can be admitted. Catches a budget left unbounded, and one
/// under the largest list, which would hold such a list back forever.
#[test]
fn tree_lists_are_an_eighth_of_the_memory_budget_and_never_under_the_largest_list() {
    let none = Fixed::default();
    let row = read(&Fake::linux(1024), &none)
        .manager()
        .row(Resource::TreeLists);
    assert_eq!((row.budget, row.source.as_str()), (GIB, "memory"));
    let small = Fake {
        cgroup: Some(2 * GIB),
        ..Fake::linux(1024)
    };
    let row = read(&small, &none).manager().row(Resource::TreeLists);
    assert_eq!(
        (row.budget, row.source.as_str()),
        (crate::MAX_TREE_LIST_BYTES as u64, "the largest tree list")
    );
}

/// Asserts that a soft limit and a RAM that cannot be read fall back to 1,024 descriptors and
/// 1 GiB, and that the log lines say so with the error, word for word, the bounds of the tables
/// derived from the fallbacks (the put directory's directories by the 768 descriptors, fewer than
/// the memory's 19,972, 19,784 on macOS). Catches a fallback that is silent, and one that drops
/// the cause.
#[test]
fn unreadable_value_falls_back_and_logs_unread() {
    let os = Fake {
        soft: Err("denied"),
        ram: Err("no sysinfo"),
        ..Fake::linux(0)
    };
    let machine = read(&os, &Fixed::default());
    assert_eq!(machine.raise, None);
    assert!(os.asked.borrow().is_empty());
    assert_eq!(machine.descriptors.total, FALLBACK_DESCRIPTORS);
    assert_eq!(
        machine.descriptors.source,
        Source::Fallback("getrlimit: denied".to_owned())
    );
    assert_eq!(machine.memory.total, FALLBACK_RAM);
    assert_eq!(machine.memory.budget, FALLBACK_RAM / 2);
    let (put_dir, attachment, attachments) = tables_tests::ENTRIES;
    assert_eq!(
        logged(|| machine.log()),
        format!(
            "tierstore: the budget of a resource resource=\"descriptors\" budget=768 \
         unit=\"descriptors\" source=fallback (unread: getrlimit: denied) total=1024 \
         headroom=256\n\
         tierstore: the budget of a resource resource=\"memory\" budget=536870912 \
         unit=\"bytes\" source=fallback (unread: RAM: no sysinfo) total=1073741824\n\
         tierstore: the budget of a resource resource=\"tree_lists\" budget=268435456 \
         unit=\"bytes\" source=the largest tree list\n\
         tierstore: the budget of a resource resource=\"put_dirs\" budget=768 \
         unit=\"directories\" source=descriptors entry_bytes={put_dir} share=33554432 \
         descriptors=768\n\
         tierstore: the budget of a resource resource=\"committed_names\" budget=57456 \
         unit=\"names\" source=memory entry_bytes=584 share=33554432\n\
         tierstore: the budget of a resource resource=\"attachments\" budget={attachments} \
         unit=\"attachments\" source=memory entry_bytes={attachment} share=33554432\n\
         tierstore: the budget of a resource resource=\"tree_spans\" budget=322638 \
         unit=\"spans\" source=memory entry_bytes=104 share=33554432\n"
        )
    );
    let capped = Fake {
        cap: Some(512),
        ..os
    };
    assert_eq!(
        read(&capped, &Fixed::default()).descriptors.source,
        Source::FileMax
    );
}

/// Asserts that a start logs one line for each of the three budgets and one for each carve-out, in
/// that order and word for word, and no warning when the carve-outs are under half. Catches a
/// budget logged without its source or unit, and a carve-out not logged.
#[test]
fn start_logs_one_line_per_resource_and_per_carveout() {
    let machine = read(&Fake::linux(1_048_576), &every_user());
    let text = logged(|| machine.log());
    let budget = |rest: &str| format!("tierstore: the budget of a resource {rest}\n");
    let carve = |user: &str, n: u64| {
        format!(
            "tierstore: a carve-out of a budget resource=\"descriptors\" user=\"{user}\" \
             carved={n}\n"
        )
    };
    let expected = [
        budget(
            "resource=\"descriptors\" budget=898619 unit=\"descriptors\" source=rlimit \
             total=1048576 headroom=10485 soft_was=1048576 soft=1048576 soft_stop=hard",
        ),
        budget(
            "resource=\"memory\" budget=8589934592 unit=\"bytes\" source=ram \
             total=17179869184",
        ),
        budget("resource=\"tree_lists\" budget=1073741824 unit=\"bytes\" source=memory"),
        tables_tests::logged_bounds(&machine),
        carve("s3", 128),
        carve("front", 8192),
        carve("oci_front", 64),
        carve("handoff", 16),
        carve("staged_files", 131_072),
    ]
    .concat();
    assert_eq!(text, expected);
}

/// Asserts that `/metricz` of a server given the manager shows the budgets of the descriptors and
/// the memory and each carve-out, and no `held` row of the descriptors or the memory, since
/// nothing charges them yet; that the `held` rows are those the server reports, the front
/// connections, the detached slots and the bytes of the reads (none taken); and that a server given none shows none of these families. Catches a manager that
/// is not rendered, and rows of `held 0` for an account nothing charges, which would read as an
/// idle process.
#[tokio::test]
async fn metricz_has_budget_and_carved_rows_and_no_held_rows_of_what_nothing_charges() {
    let machine = read(&Fake::linux(1_048_576), &every_user());
    let manager = machine.manager();
    let rig = Rig::with(1 << 20, |config| config.limits = Some(manager)).await;
    let text = rig.server.metrics_probe();
    for line in [
        "tierstore_resource_budget{resource=\"descriptors\"} 898619\n",
        "tierstore_resource_budget{resource=\"memory\"} 8589934592\n",
        "tierstore_resource_carved{resource=\"descriptors\",user=\"front\"} 8192\n",
        "tierstore_resource_carved{resource=\"descriptors\",user=\"handoff\"} 16\n",
        "tierstore_resource_carved{resource=\"descriptors\",user=\"oci_front\"} 64\n",
        "tierstore_resource_carved{resource=\"descriptors\",user=\"s3\"} 128\n",
        "tierstore_resource_carved{resource=\"descriptors\",user=\"staged_files\"} 131072\n",
    ] {
        assert!(text.contains(line), "{line}\n{text}");
    }
    let held: Vec<&str> = text.lines().filter(|l| l.starts_with(HELD)).collect();
    assert_eq!(
        held,
        [
            "tierstore_resource_held{resource=\"front_connections\"} 0",
            "tierstore_resource_held{resource=\"detached_slots\"} 0",
            "tierstore_resource_held{resource=\"concurrent_read_bytes\"} 0",
        ],
        "{text}"
    );
    let bare = Rig::with(1 << 20, |_| {}).await;
    let none = bare.server.metrics_probe();
    assert!(!none.contains("tierstore_resource_"), "{none}");
}

/// Asserts that the rendered families of a machine with no carve-out have the budgets alone, the
/// descriptors', the memory's and the derived bounds of the tables, and the source of each, and no
/// carve-out family at all. Catches a `# TYPE` line of a family with no sample.
#[test]
fn render_without_carveouts_has_the_budgets_alone() {
    let machine = read(&Fake::linux(2048), &Fixed::default());
    let text = render(&machine.manager());
    assert!(!text.contains(CARVED), "{text}");
    let samples: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    let (budgets, sources) = tables_tests::shown(&machine);
    let expected = [
        vec![
            "tierstore_resource_budget{resource=\"descriptors\"} 1792".to_owned(),
            "tierstore_resource_budget{resource=\"memory\"} 8589934592".to_owned(),
        ],
        budgets,
        vec![
            "tierstore_resource_budget_source{resource=\"descriptors\",source=\"rlimit\"} 1"
                .to_owned(),
            "tierstore_resource_budget_source{resource=\"memory\",source=\"ram\"} 1".to_owned(),
        ],
        sources,
    ]
    .concat();
    assert_eq!(samples, expected);
}

/// Asserts that a resource an adopter charges (the placements here) is shown whole beside the
/// budgets of the descriptors, the memory and the derived bounds of the tables: its budget among
/// theirs in the order of the resources, under one `# TYPE` line, with no source of its own,
/// and every other family of its account, held, in use, unused, the peak, the waits, the
/// refusals and the sweep's back-off, by exact equality of the samples. Catches a charged account
/// that `/metricz` leaves out, or a second budget family.
#[test]
fn render_shows_the_charged_accounts_whole_beside_the_budgets() {
    let machine = read(&Fake::linux(2048), &Fixed::default());
    let manager = machine.manager();
    manager.set_budget(Resource::Placements, 4);
    manager.adopt(Resource::Placements);
    let _held = manager.fixed(Charge::of(Resource::Placements, 3));
    let refused = manager.try_reserve(&Charge::of(Resource::Placements, 2));
    assert!(refused.is_err());
    let text = render(&manager);
    assert_eq!(
        text.matches(&format!("# TYPE {BUDGET} ")).count(),
        1,
        "{text}"
    );
    let samples: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
    let (budgets, sources) = tables_tests::shown(&machine);
    let expected = [
        vec![
            "tierstore_resource_budget{resource=\"descriptors\"} 1792".to_owned(),
            "tierstore_resource_budget{resource=\"memory\"} 8589934592".to_owned(),
        ],
        budgets[..2].to_vec(),
        vec!["tierstore_resource_budget{resource=\"placements\"} 4".to_owned()],
        budgets[2..].to_vec(),
        vec![
            "tierstore_resource_budget_source{resource=\"descriptors\",source=\"rlimit\"} 1"
                .to_owned(),
            "tierstore_resource_budget_source{resource=\"memory\",source=\"ram\"} 1".to_owned(),
        ],
        sources,
    ]
    .concat();
    let (head, tail) = samples.split_at(expected.len().min(samples.len()));
    assert_eq!(head, expected);
    assert_eq!(
        tail,
        [
            "tierstore_resource_held{resource=\"placements\"} 3",
            "tierstore_resource_in_use{resource=\"placements\"} 3",
            "tierstore_resource_unused{resource=\"placements\"} 0",
            "tierstore_resource_in_use_peak{resource=\"placements\"} 3",
            "tierstore_resource_waits_total{resource=\"placements\"} 0",
            "tierstore_resource_refusals_total{resource=\"placements\"} 1",
            "tierstore_resource_sweep_stuck{resource=\"placements\"} 0",
        ]
    );
}

/// Asserts the text of each source as the start logs it and the export names it. Catches a
/// source label that differs from the one the docs list.
#[test]
fn each_source_has_its_documented_name() {
    let names: Vec<String> = [
        Source::Rlimit,
        Source::Unraised("why".to_owned()),
        Source::MaxFilesPerProc,
        Source::FileMax,
        Source::TableShare,
        Source::Cgroup,
        Source::Ram,
        Source::Fallback("why".to_owned()),
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    assert_eq!(
        names,
        [
            "rlimit",
            "rlimit (not raised: why)",
            "maxfilesperproc",
            "file-max",
            "table-share",
            "cgroup",
            "ram",
            "fallback (unread: why)"
        ]
    );
}

/// A reader of the files in `files`, by path under the root.
fn files(files: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
    let files: BTreeMap<String, String> = files
        .iter()
        .map(|(path, text)| ((*path).to_owned(), (*text).to_owned()))
        .collect();
    move |path| files.get(path).cloned()
}

/// Asserts that the cgroup v2 limit is the lowest `memory.max` from the root down to the
/// process's own cgroup, `max` read as no limit, and none when no level sets one. Catches a limit
/// read at the leaf alone (a parent slice's limit missed) and `max` taken as an error.
#[test]
fn cgroup_v2_limit_is_the_lowest_on_the_way_to_the_root() {
    let table = ("proc/self/cgroup", "0::/system.slice/tierstore.service\n");
    let read = files(&[
        table,
        ("sys/fs/cgroup/system.slice/memory.max", "8589934592\n"),
        (
            "sys/fs/cgroup/system.slice/tierstore.service/memory.max",
            "max\n",
        ),
    ]);
    assert_eq!(cgroup_limit(&read), Some(8 * GIB));
    let leaf = files(&[
        table,
        ("sys/fs/cgroup/system.slice/memory.max", "max\n"),
        (
            "sys/fs/cgroup/system.slice/tierstore.service/memory.max",
            "1073741824\n",
        ),
    ]);
    assert_eq!(cgroup_limit(&leaf), Some(GIB));
    let root = files(&[
        ("proc/self/cgroup", "0::/\n"),
        ("sys/fs/cgroup/memory.max", "2048\n"),
    ]);
    assert_eq!(cgroup_limit(&root), Some(2048));
    let unlimited = files(&[table, ("sys/fs/cgroup/system.slice/memory.max", "max\n")]);
    assert_eq!(cgroup_limit(&unlimited), None);
}

/// Asserts that a cgroup v1 limit is read from the memory controller's hierarchy, that v1's
/// value for no limit is none, that a hybrid host's v1 memory hierarchy is taken over its v2 line,
/// and that a table with neither a v2 line nor a memory controller,
/// malformed lines, or no table at all give none. Catches the v1 "unlimited" value taken as a
/// real limit of 8 EiB, and a malformed line that stops the search.
#[test]
fn cgroup_v1_limit_and_no_limit() {
    let v1 = "12:cpu,cpuacct:/a\n11:memory:/a\n";
    let set = files(&[
        ("proc/self/cgroup", v1),
        (
            "sys/fs/cgroup/memory/a/memory.limit_in_bytes",
            "4294967296\n",
        ),
    ]);
    assert_eq!(cgroup_limit(&set), Some(4 * GIB));
    let unset = files(&[
        ("proc/self/cgroup", v1),
        (
            "sys/fs/cgroup/memory/a/memory.limit_in_bytes",
            "9223372036854771712\n",
        ),
    ]);
    assert_eq!(cgroup_limit(&unset), None);
    let malformed = files(&[
        (
            "proc/self/cgroup",
            "garbage\n1:name\n2:cpu:/\n11:memory:/\n",
        ),
        ("sys/fs/cgroup/memory/memory.limit_in_bytes", "1024\n"),
    ]);
    assert_eq!(cgroup_limit(&malformed), Some(1024));
    let hybrid = files(&[
        ("proc/self/cgroup", "0::/b\n11:memory:/a\n"),
        ("sys/fs/cgroup/b/memory.max", "1024\n"),
        ("sys/fs/cgroup/memory/a/memory.limit_in_bytes", "2048\n"),
    ]);
    assert_eq!(cgroup_limit(&hybrid), Some(2048));
    let neither = files(&[("proc/self/cgroup", "2:cpu:/\n")]);
    assert_eq!(cgroup_limit(&neither), None);
    assert_eq!(cgroup_limit(&files(&[])), None);
}

/// Asserts that the system's cap is the lower of `fs.file-max` and `fs.nr_open`, whichever is
/// lower, either alone when the other is unreadable, and none when neither is a number. Catches a
/// cap of `fs.file-max` alone.
#[test]
fn file_cap_is_the_lower_of_file_max_and_nr_open() {
    let both = |max: &'static str, open: &'static str| {
        file_cap(&files(&[
            ("proc/sys/fs/file-max", max),
            ("proc/sys/fs/nr_open", open),
        ]))
    };
    assert_eq!(both("9223372036854775807\n", "1048576\n"), Some(1_048_576));
    assert_eq!(both("65536\n", "1048576\n"), Some(65_536));
    assert_eq!(both("x", "1048576\n"), Some(1_048_576));
    assert_eq!(
        file_cap(&files(&[("proc/sys/fs/file-max", "4096")])),
        Some(4096)
    );
    assert_eq!(file_cap(&files(&[])), None);
    assert_eq!(number(" 12\n"), Some(12));
    assert_eq!(number("max\n"), None);
}

/// Asserts that the RAM of `sysinfo(2)` is its units times their size, a unit of 0 read as 1
/// byte, and an error naming both numbers when the product overflows. Catches a product that
/// wraps to a small RAM.
#[test]
fn ram_of_sysinfo_multiplies_and_refuses_an_overflow() {
    assert_eq!(ram_of(4_000_000, 4096).unwrap(), 16_384_000_000);
    assert_eq!(ram_of(16 * GIB, 0).unwrap(), 16 * GIB);
    let why = ram_of(u64::MAX, 2).unwrap_err().to_string();
    assert_eq!(
        why,
        "sysinfo: 18446744073709551615 units of 2 bytes overflow"
    );
}

/// Asserts that the operating system's reader finds the files of `/proc` and `/sys/fs/cgroup`
/// under its root (here a scratch directory), and that the calls of this process give a soft
/// limit and a RAM that are not zero. Catches a reader of paths that does not join them to its
/// root.
#[test]
fn the_real_os_reads_its_files_under_its_root_and_its_calls_answer() {
    let dir = TestDir::under(std::env::temp_dir(), "limits-real-os");
    let root = dir.path();
    for (path, text) in [
        ("proc/sys/fs/file-max", "65536\n"),
        ("proc/sys/fs/nr_open", "1048576\n"),
        ("proc/self/cgroup", "0::/a\n"),
        ("sys/fs/cgroup/a/memory.max", "1073741824\n"),
    ] {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    let os = RealOs::at(root.to_path_buf());
    assert_eq!(os.system_file_cap(), Some(65_536));
    #[cfg(not(target_os = "macos"))]
    assert_eq!(os.file_table(), Some(65_536));
    assert_eq!(os.memory_cgroup_limit(), Some(GIB));
    assert_eq!(RealOs::at(root.join("none")).memory_cgroup_limit(), None);
    let host = RealOs::host();
    let soft = host.nofile_soft().unwrap();
    assert!(soft > 0);
    assert!(host.nofile_hard().unwrap() >= soft);
    // A set to the soft limit the process has: it is taken, and leaves the limit as it was.
    host.set_nofile_soft(soft).unwrap();
    assert_eq!(host.nofile_soft().unwrap(), soft);
    assert!(host.ram_bytes().unwrap() > 0);
    #[cfg(not(target_os = "macos"))]
    assert_eq!(host.max_files_per_proc(), None);
    #[cfg(target_os = "macos")]
    assert!(host.max_files_per_proc().unwrap() > 0);
    #[cfg(target_os = "macos")]
    assert!(host.file_table().unwrap() > 0);
}

/// The fixed users of the role `text` starts.
fn fixed_of(text: &str) -> Fixed {
    Fixed::of(&settings_from_text(text, DEFAULTS).unwrap())
}

/// Asserts the fixed users of a storage node: its hot, marks and cold S3 stores each a pool of 64
/// slots for their one endpoint, the S3 front's default 8,192 connections, its OCI front's 16,
/// and no hand-off and no put directory; and of a node over memory tiers with an OCI front that
/// does not set its bound, no S3 slots and the OCI front's default of 64. Catches the marks pool
/// left out, a memory tier counted as S3, and an OCI front without a bound counted as none.
#[test]
fn a_storage_node_carves_its_s3_pools_and_its_fronts() {
    assert_eq!(
        fixed_of(GOLDEN),
        Fixed {
            s3_slots: 3 * 64,
            front: 8192,
            oci_front: 16,
            handoff: false,
            staged: false,
        }
    );
    let oci = format!("{MINIMAL}{}", oci_interface("127.0.0.1:0", ""));
    assert_eq!(
        fixed_of(&oci),
        Fixed {
            front: 8192,
            oci_front: 64,
            ..Fixed::default()
        }
    );
    assert_eq!(
        fixed_of(MINIMAL),
        Fixed {
            front: 8192,
            ..Fixed::default()
        }
    );
}

/// The `[server]` table of the role tests, with the S3 front's bound at 100.
const SERVER: &str = "[[interface]]\ntype = \"s3\"\nparams = { addresses = [\"127.0.0.1:0\"] }\n\n\
     [server]\nproxy_id = \"n1\"\nbucket = \"tier-bucket\"\naccess_key_file = \"key\"\n\
     max_connections = 100\n";
const HOT: &str = "\n[hot_store]\nkind = \"memory\"\nbudget = 1000\n";
const COLD_MEMORY: &str = "\n[cold_store]\nkind = \"memory\"\n";
const COLD_S3: &str = "\n[cold_store]\nkind = \"s3\"\nbucket = \"c\"\ncredentials_file = \"c\"\n\
     endpoints = [\"http://127.0.0.1:1\", \"http://127.0.0.1:2\"]\n";
const CACHE: &str = "\n[local_cache]\npath = \"/c\"\nbudget = 1000\n\n[[policy]]\nprefix = \"cas/\"\ncache = true\n";

/// Asserts the fixed users of a cache node, a node over the cold tier alone and a storage node
/// with a cache, each with an S3 upstream of two endpoints (128 slots) or a memory one (none),
/// and the S3 front's bound the file sets. Catches a role whose upstream or front is not counted
/// and an upstream of two endpoints counted as one.
#[test]
fn each_role_carves_its_upstream_and_its_front() {
    let s3 = |front| Fixed {
        s3_slots: 128,
        front,
        ..Fixed::default()
    };
    let shapes = [
        (format!("{SERVER}{CACHE}{COLD_S3}"), s3(100)),
        (
            format!("{SERVER}{CACHE}{COLD_MEMORY}"),
            s3(100).with_slots(0),
        ),
        (format!("{SERVER}{COLD_S3}"), s3(100)),
        (format!("{SERVER}{COLD_MEMORY}"), s3(100).with_slots(0)),
        (format!("{SERVER}{HOT}{COLD_S3}{CACHE}"), s3(100)),
    ];
    let mut kinds = Vec::new();
    for (text, fixed) in shapes {
        let settings = settings_from_text(&text, DEFAULTS).unwrap();
        assert_eq!(Fixed::of(&settings), fixed, "{text}");
        kinds.push(std::mem::discriminant(&settings));
    }
    kinds.sort_by_key(|kind| format!("{kind:?}"));
    kinds.dedup();
    assert_eq!(
        kinds.len(),
        3,
        "a cache node, a cold node and a combined node"
    );
}

impl Fixed {
    fn with_slots(self, s3_slots: u64) -> Fixed {
        Fixed { s3_slots, ..self }
    }
}

/// Asserts that the farm's Linux cache node carves its hand-off and its put directory's staged
/// files beside its one S3 upstream and its front. Catches a role whose hand-off or put directory
/// is not carved.
#[cfg(target_os = "linux")]
#[test]
fn the_linux_cache_node_carves_its_handoff_and_staged_files() {
    use crate::server::config::PerRun;
    use crate::server::config_testing::live_configs::{self, HOST};
    let dir = TestDir::under(std::env::temp_dir(), "limits-linux");
    live_configs::write_keys(dir.path(), &live_configs::LINUX_KEYS);
    let run = PerRun {
        host: HOST,
        ..DEFAULTS
    };
    let text = live_configs::linux_on(dir.path());
    let settings = settings_from_text(&text, run).unwrap();
    assert_eq!(
        Fixed::of(&settings),
        Fixed {
            s3_slots: 64,
            front: 8192,
            oci_front: 0,
            handoff: true,
            staged: true,
        }
    );
}

/// Asserts that the manager a machine makes has the budget of the elastic pool once its
/// carve-outs are taken, the memory's half, and the source each budget was read from. Catches
/// carve-outs taken twice (once by the formula, once by the manager).
#[test]
fn the_manager_has_the_budgets_after_its_carveouts() {
    let machine: Machine = read(&Fake::linux(1_048_576), &every_user());
    let manager = machine.manager();
    let descriptors = manager.row(Resource::Descriptors);
    assert_eq!(descriptors.budget, machine.descriptors.budget);
    assert_eq!(descriptors.carved, 139_472);
    assert_eq!(descriptors.source, "rlimit");
    let memory = manager.row(Resource::Memory);
    assert_eq!((memory.budget, memory.source.as_str()), (8 * GIB, "ram"));
    let detached = |fixed: &Fixed| {
        let manager = read(&Fake::linux(1_048_576), fixed).manager();
        manager.row(Resource::DetachedSlots).budget
    };
    let no_oci = Fixed {
        oci_front: 0,
        ..every_user()
    };
    assert_eq!((detached(&every_user()), detached(&no_oci)), (2048, 1024));
}

/// Asserts that the two family names this module spells out are those of `tierstore-limits`, so
/// the rows of `/metricz` and the crate's own export never name a family two ways. Catches a
/// rename in one place and not the other.
#[test]
fn the_family_names_are_those_of_the_limits_crate() {
    assert_eq!(
        (BUDGET, CARVED),
        (tierstore_limits::BUDGET, tierstore_limits::CARVED)
    );
}

/// What the machine carves out of the descriptors for `user`; 0 for a user it does not have.
fn carved_for(machine: &Machine, user: &str) -> u64 {
    machine
        .carves
        .iter()
        .find(|(u, _)| *u == user)
        .map_or(0, |(_, n)| *n)
}

/// Asserts that the budgets of the S3 and the front connections are what the role's settings bound
/// them to, and that the carve-outs of their descriptors follow them: two per S3 slot, one per
/// front connection, the OCI front's included. A storage node (three pools of 64, the S3 front's
/// 8,192 and an OCI front of 16), a cache node with two upstream endpoints and a front of 100, the
/// same node with its front raised to 300, and a node over memory tiers with an OCI front of 64. Catches a bound raised in
/// the settings without the carve-out following, or the other way round, since both come from
/// the same settings.
#[test]
fn carve_out_matches_the_connection_settings() {
    let cache = format!("{SERVER}{CACHE}{COLD_S3}");
    let raised = cache.replace("max_connections = 100", "max_connections = 300");
    let oci = format!("{MINIMAL}{}", oci_interface("127.0.0.1:0", ""));
    for (text, slots, front) in [
        (GOLDEN.to_owned(), 3 * 64, 8192 + 16),
        (cache, 128, 100),
        (raised, 128, 300),
        (oci, 0, 8192 + 64),
    ] {
        let machine = read(&Fake::linux(1_048_576), &fixed_of(&text));
        let manager = machine.manager();
        let s3 = manager.row(Resource::S3Connections);
        let fronts = manager.row(Resource::FrontConnections);
        assert_eq!((s3.budget, fronts.budget), (slots, front), "{text}");
        assert_eq!(carved_for(&machine, "s3"), 2 * s3.budget, "{text}");
        assert_eq!(
            carved_for(&machine, "front") + carved_for(&machine, "oci_front"),
            fronts.budget,
            "{text}"
        );
        assert_eq!(
            (s3.source.as_str(), fronts.source.as_str()),
            ("settings", "settings")
        );
    }
}

/// The split of the budgets in a hand-over.
#[path = "limits_overlap_tests.rs"]
mod overlap_tests;

/// The raise of the soft limit of descriptors at start.
#[path = "limits_raise_tests.rs"]
mod raise_tests;

/// The bounds of the tables derived from the budgets.
#[path = "limits_tables_tests.rs"]
mod tables_tests;
