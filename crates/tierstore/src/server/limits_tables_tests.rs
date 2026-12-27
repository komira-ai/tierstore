//! The bounds of the tables a start derives from the process's budgets (`limits_tables.rs`): the
//! formula over a stand-in memory budget, the descriptors' bound of the put directory's
//! directories, the lines the start logs and the rows `/metricz` shows of each bound and its
//! source.

use super::super::tables::{
    ATTACHMENT_HEAP_BYTES, ATTACHMENT_LINE_BYTES, By, COMMITTED_NAME_BYTES, MEMORY_PART,
    PUT_DIR_HEAP_BYTES, PUT_DIR_KERNEL_BYTES, SPAN_BYTES, Table, derive,
};
use super::super::{Fixed, Machine, read, render};
use super::{Fake, GIB, every_user, logged};

/// The budget of the descriptors of [`Fake::linux`] of 1,048,576 with [`every_user`].
const DESCRIPTORS: u64 = 898_619;

/// The bytes of a put directory's directory, those of an attachment, and the attachments that fit
/// a sixteenth of 512 MiB: a lease is larger on macOS (`limits_tables.rs`).
pub(super) const ENTRIES: (u64, u64, u64) = if cfg!(target_os = "macos") {
    (1_696, 2_282, 14_703)
} else {
    (1_680, 2_194, 15_293)
};

/// The lines a start logs of the derived bounds of `machine`, in order.
pub(super) fn logged_bounds(machine: &Machine) -> String {
    Table::ALL
        .map(|table| {
            let bound = derive(table, machine.memory.budget, machine.descriptors.budget);
            let descriptors = bound
                .descriptors
                .map_or_else(String::new, |n| format!(" descriptors={n}"));
            format!(
                "tierstore: the budget of a resource resource=\"{}\" budget={} unit=\"{}\" \
                 source={} entry_bytes={} share={}{descriptors}\n",
                table.resource(),
                bound.most,
                table.resource().unit(),
                bound.by,
                table.entry_bytes(),
                bound.share,
            )
        })
        .concat()
}

/// The samples `/metricz` shows of the derived bounds of `machine`: their budgets and their
/// sources, each in the order of the resources.
pub(super) fn shown(machine: &Machine) -> (Vec<String>, Vec<String>) {
    let bounds =
        Table::ALL.map(|table| derive(table, machine.memory.budget, machine.descriptors.budget));
    let budgets = bounds.map(|bound| {
        format!(
            "tierstore_resource_budget{{resource=\"{}\"}} {}",
            bound.table.resource(),
            bound.most
        )
    });
    let sources = bounds.map(|bound| {
        format!(
            "tierstore_resource_budget_source{{resource=\"{}\",source=\"{}\"}} 1",
            bound.table.resource(),
            bound.by
        )
    });
    (budgets.to_vec(), sources.to_vec())
}

/// The bound and its source of `table` in `manager`.
fn bound(manager: &tierstore_limits::Manager, table: Table) -> (u64, String) {
    let row = manager.row(table.resource());
    (row.budget, row.source)
}

/// Asserts that with a stand-in memory budget of 8 GiB (a machine of 16 GiB) each table's bound in
/// the process's manager is a sixteenth of that budget divided by the measured bytes of one of its
/// entries, named `memory`, and none is the constant it was (65,536 directories, attachments and
/// spans, 262,144 committed names). The put directory's directories cost the heap's bytes and the
/// kernel's, and an attachment the heap's and its line of the file. Catches a bound left at a
/// constant, the whole memory budget taken for one table, and a cost that leaves out a part of it.
#[test]
fn each_bound_is_its_part_of_the_memory_budget_divided_by_the_bytes_of_an_entry() {
    let machine = read(&Fake::linux(1_048_576), &every_user());
    assert_eq!(machine.memory.budget, 8 * GIB);
    let manager = machine.manager();
    let share = 8 * GIB / MEMORY_PART;
    assert_eq!(share, 512 << 20);
    for (table, entry, before) in [
        (
            Table::PutDirs,
            PUT_DIR_HEAP_BYTES + PUT_DIR_KERNEL_BYTES,
            65_536,
        ),
        (Table::CommittedNames, COMMITTED_NAME_BYTES, 262_144),
        (
            Table::Attachments,
            ATTACHMENT_HEAP_BYTES + ATTACHMENT_LINE_BYTES,
            65_536,
        ),
        (Table::TreeSpans, SPAN_BYTES, 65_536),
    ] {
        assert_eq!(table.entry_bytes(), entry, "{table:?}");
        let (most, source) = bound(&manager, table);
        assert_eq!(
            (most, source.as_str()),
            (share / entry, "memory"),
            "{table:?}"
        );
        assert_ne!(most, before, "{table:?}");
    }
}

/// Asserts that on a machine of 1 TiB, whose sixteenth of the memory budget would hold more
/// directories than the process has descriptors, the bound of the put directory's directories is
/// the descriptors' budget, named `descriptors`, while the tables whose entries hold no object of
/// the kernel keep the memory's bound. Catches a kernel object bounded by the memory alone, and the
/// descriptors' bound applied to a table of the heap.
#[test]
fn the_put_directorys_directories_are_bounded_by_the_descriptors_when_they_are_fewer() {
    let large = Fake {
        ram: Ok(1 << 40),
        ..Fake::linux(1_048_576)
    };
    let machine = read(&large, &every_user());
    assert_eq!(machine.descriptors.budget, DESCRIPTORS);
    let manager = machine.manager();
    assert_eq!(
        bound(&manager, Table::PutDirs),
        (DESCRIPTORS, "descriptors".to_owned())
    );
    let share = (1 << 39) / MEMORY_PART;
    assert!(share / Table::PutDirs.entry_bytes() > DESCRIPTORS);
    for table in [Table::CommittedNames, Table::Attachments, Table::TreeSpans] {
        assert_eq!(
            bound(&manager, table),
            (share / table.entry_bytes(), "memory".to_owned()),
            "{table:?}"
        );
    }
}

/// Asserts the formula at its edges: a memory part that just holds the descriptors' count of
/// directories is bounded by the memory (a tie keeps the memory), one byte less by the same, one
/// directory more by the descriptors; a budget of nothing still bounds each table at one entry.
/// Catches an off-by-one at the crossing and a bound of zero, which would refuse every entry.
#[test]
fn the_bound_crosses_to_the_descriptors_where_they_are_fewer_and_is_never_zero() {
    let entry = Table::PutDirs.entry_bytes();
    let memory = |dirs: u64| dirs * entry * MEMORY_PART;
    let at = derive(Table::PutDirs, memory(1_000), 1_000);
    assert_eq!((at.most, at.by), (1_000, By::Memory));
    assert_eq!((at.share, at.descriptors), (1_000 * entry, Some(1_000)));
    let less = derive(Table::PutDirs, memory(1_000) - 1, 1_000);
    assert_eq!((less.most, less.by), (999, By::Memory));
    let more = derive(Table::PutDirs, memory(1_001), 1_000);
    assert_eq!((more.most, more.by), (1_000, By::Descriptors));
    for table in Table::ALL {
        let none = derive(table, 0, 0);
        assert_eq!(
            (none.most, none.by, none.share),
            (1, By::Memory, 0),
            "{table:?}"
        );
    }
    assert_eq!(derive(Table::TreeSpans, memory(1), 0).descriptors, None);
    assert_eq!(
        (By::Memory.to_string(), By::Descriptors.to_string()),
        ("memory".to_owned(), "descriptors".to_owned())
    );
}

/// Asserts that a start logs one line for each derived bound after the budgets it reads, word for
/// word: the table's resource, its bound, its unit, its source, the bytes of an entry, the bytes
/// of the memory budget the table may fill and, for the put directory's directories, the
/// descriptors' budget. Catches a bound an operator cannot see the reason of.
#[test]
fn the_start_logs_each_derived_bound_with_the_numbers_it_came_from() {
    let machine = read(&Fake::linux(2048), &Fixed::default());
    let text = logged(|| machine.log());
    let share = 8 * GIB / MEMORY_PART;
    let descriptors = machine.descriptors.budget;
    let line = |table: Table, unit: &str| {
        let entry = table.entry_bytes();
        let most = share / entry;
        let fewer = table == Table::PutDirs && descriptors < most;
        let (most, source) = if fewer {
            (descriptors, "descriptors")
        } else {
            (most, "memory")
        };
        let of_descriptors = if table == Table::PutDirs {
            format!(" descriptors={descriptors}")
        } else {
            String::new()
        };
        format!(
            "tierstore: the budget of a resource resource=\"{}\" budget={most} unit=\"{unit}\" \
             source={source} entry_bytes={entry} share={share}{of_descriptors}\n",
            table.resource()
        )
    };
    let expected = [
        line(Table::PutDirs, "directories"),
        line(Table::CommittedNames, "names"),
        line(Table::Attachments, "attachments"),
        line(Table::TreeSpans, "spans"),
    ]
    .concat();
    let lists = "resource=\"tree_lists\" budget=1073741824 unit=\"bytes\" source=memory\n";
    let (_, after) = text.split_once(lists).expect(&text);
    assert_eq!(after, expected);
    assert_eq!(logged_bounds(&machine), expected);
    // A machine of 2,048 descriptors has fewer than 8 GiB of directories: the descriptors bound
    // them.
    assert!(
        expected
            .contains("resource=\"put_dirs\" budget=1792 unit=\"directories\" source=descriptors"),
        "{expected}"
    );
}

/// Asserts that `/metricz` shows every derived bound as the budget of its resource, whatever
/// charges it, and the source of every budget it shows (`tierstore_resource_budget_source`, one
/// sample of 1 for each, labelled with the resource and its source), by exact equality of the
/// samples. Catches a derived bound an operator cannot read on the page, and a budget whose source
/// is shown nowhere but the start's log.
#[test]
fn metricz_shows_each_derived_bound_and_its_source() {
    let large = Fake {
        ram: Ok(1 << 40),
        ..Fake::linux(1_048_576)
    };
    let machine = read(&large, &every_user());
    let text = render(&machine.manager());
    let share = (1 << 39) / MEMORY_PART;
    let most = |table: Table| share / table.entry_bytes();
    let budgets: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("tierstore_resource_budget"))
        .collect();
    assert_eq!(
        budgets,
        [
            format!("tierstore_resource_budget{{resource=\"descriptors\"}} {DESCRIPTORS}"),
            format!(
                "tierstore_resource_budget{{resource=\"memory\"}} {}",
                1_u64 << 39
            ),
            format!("tierstore_resource_budget{{resource=\"put_dirs\"}} {DESCRIPTORS}"),
            format!(
                "tierstore_resource_budget{{resource=\"committed_names\"}} {}",
                most(Table::CommittedNames)
            ),
            format!(
                "tierstore_resource_budget{{resource=\"attachments\"}} {}",
                most(Table::Attachments)
            ),
            format!(
                "tierstore_resource_budget{{resource=\"tree_spans\"}} {}",
                most(Table::TreeSpans)
            ),
            "tierstore_resource_budget_source{resource=\"descriptors\",source=\"rlimit\"} 1"
                .to_owned(),
            "tierstore_resource_budget_source{resource=\"memory\",source=\"ram\"} 1".to_owned(),
            "tierstore_resource_budget_source{resource=\"put_dirs\",source=\"descriptors\"} 1"
                .to_owned(),
            "tierstore_resource_budget_source{resource=\"committed_names\",source=\"memory\"} 1"
                .to_owned(),
            "tierstore_resource_budget_source{resource=\"attachments\",source=\"memory\"} 1"
                .to_owned(),
            "tierstore_resource_budget_source{resource=\"tree_spans\",source=\"memory\"} 1"
                .to_owned(),
        ]
    );
    assert_eq!(
        text.matches("# TYPE tierstore_resource_budget_source gauge\n")
            .count(),
        1,
        "{text}"
    );
    assert!(
        !text.contains("tierstore_resource_held{resource=\"put_dirs\"}"),
        "{text}"
    );
}

/// Asserts that a source holding a quote, a backslash and a line end, as the text of why a limit
/// was not read may, is shown on `/metricz` escaped as the text format of the page asks, by exact
/// equality of its sample. Catches a source that breaks the page for every scraper.
#[test]
fn metricz_escapes_a_source_that_holds_a_quote_a_backslash_or_a_line_end() {
    let manager = tierstore_limits::Manager::builder()
        .budget(
            tierstore_limits::Resource::Descriptors,
            1_024,
            "fallback (unread: a \"b\" c\\d\ne)",
        )
        .build();
    let text = render(&manager);
    let sample = "tierstore_resource_budget_source{resource=\"descriptors\",source=\"fallback \
                  (unread: a \\\"b\\\" c\\\\d\\ne)\"} 1";
    assert!(text.lines().any(|line| line == sample), "{sample}\n{text}");
}
