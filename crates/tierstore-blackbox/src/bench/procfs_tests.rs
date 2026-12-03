//! The parsers of `/proc` text, and the reads of this process's own files.

use tierstore_testkit::dir::TestDir;

use super::*;

/// Asserts that a thread's CPU is its user and system ticks (the 14th and 15th fields), whatever
/// its name holds: spaces and parentheses.
#[test]
fn a_thread_stat_gives_its_name_and_cpu_ticks() {
    let plain = "42 (tokio-rt) S 1 42 42 0 -1 4194368 100 0 0 0 7 5 0 0 20 0 8 0 1000 1 2 3";
    assert_eq!(parse_stat(plain), Some(("tokio-rt".to_owned(), 12)));
    let odd = "42 (a) b (c)) R 1 42 42 0 -1 4194368 100 0 0 0 100 1 0 0 20 0 8 0 1000";
    assert_eq!(parse_stat(odd), Some(("a) b (c)".to_owned(), 101)));
    for bad in [
        "",
        "42 tokio S 1",
        "42 )x( S 1",
        "42 (x) S 1 2",
        "42 (x) S 1 42 42 0 -1 4194368 100 0 0 0 u 5",
        "42 (x) S 1 42 42 0 -1 4194368 100 0 0 0 7 s",
    ] {
        assert_eq!(parse_stat(bad), None, "{bad:?}");
    }
}

/// Asserts that the bytes of a process's disk are `read_bytes` and `write_bytes`, and that a text
/// that lacks either gives none.
#[test]
fn a_process_io_text_gives_its_disk_bytes() {
    let text = "rchar: 10\nwchar: 20\nsyscr: 1\nsyscw: 2\nread_bytes: 4096\nwrite_bytes: 8192\ncancelled_write_bytes: 0\n";
    assert_eq!(parse_io(text), Some((4096, 8192)));
    assert_eq!(parse_io("read_bytes: 1\n"), None);
    assert_eq!(parse_io("write_bytes: 1\n"), None);
    assert_eq!(parse_io("read_bytes: x\nwrite_bytes: 1\n"), None);
}

/// Asserts the counters of one device of `/proc/diskstats` by its numbers, and none for a device
/// that is not listed, a line of too few words or one that is no number.
#[test]
fn the_diskstats_of_a_device_are_found_by_its_numbers() {
    let text = "   8       0 sda 100 5 2000 300 50 6 900 400 0 1234 700\n   8       1 sda1 1 2 3 4 5 6 7 8 9 10 11\n 259 0 nvme0n1 1 2 3 4 5 6 7 8 9 10 11\nshort line\n  8 2 sda2 1 2 x 4 5 6 7 8 9 10 11\n";
    assert_eq!(
        parse_diskstats(text, 8, 0),
        Some(Disk {
            sectors_read: 2000,
            sectors_written: 900,
            io_ms: 1234
        })
    );
    assert_eq!(parse_diskstats(text, 259, 0).unwrap().io_ms, 10);
    assert_eq!(parse_diskstats(text, 8, 2), None);
    assert_eq!(parse_diskstats(text, 8, 9), None);
    assert_eq!(parse_diskstats("8 0 sda 1 2\n", 8, 0), None);
}

const STATUS: &str = "Name:\ttierstore\nVmPeak:\t  900000 kB\nVmHWM:\t  300000 kB\nVmRSS:\t  250000 kB\nRssAnon:\t  200000 kB\nRssFile:\t   50000 kB\nThreads:\t642\n";

/// Asserts the memory and threads of a status text: `RssAnon`, `VmRSS` and `VmHWM` in KiB and
/// `Threads`; and none for a text that lacks any of the four lines, for a number that is no number
/// and for a size in another unit than kB.
#[test]
fn a_status_text_gives_its_memory_and_threads() {
    assert_eq!(
        parse_status(STATUS),
        Some(Status {
            rss_anon_kib: 200_000,
            vm_rss_kib: 250_000,
            vm_hwm_kib: 300_000,
            threads: 642,
        })
    );
    for name in ["RssAnon:", "VmRSS:", "VmHWM:", "Threads:"] {
        let without: String = STATUS
            .lines()
            .filter(|line| !line.starts_with(name))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(parse_status(&without), None, "{name}");
    }
    for bad in [
        STATUS.replace("200000 kB", "many kB"),
        STATUS.replace("200000 kB", "200000 MB"),
        STATUS.replace("200000 kB", "200000"),
        STATUS.replace("642", "lots"),
        STATUS.replace("642", ""),
        String::new(),
    ] {
        assert_eq!(parse_status(&bad), None, "{bad:?}");
    }
}

/// Asserts `MemTotal` in KiB, and none for a text without it or with another unit's garbage.
#[test]
fn the_memory_total_is_read_in_kib() {
    assert_eq!(
        parse_mem_total("MemTotal:       16384 kB\nMemFree: 1 kB\n"),
        Some(16384)
    );
    assert_eq!(parse_mem_total("MemFree: 1 kB\n"), None);
    assert_eq!(parse_mem_total("MemTotal: lots kB\n"), None);
}

/// Asserts that this process's own threads, I/O counters, device and free space can be read, and
/// that a process that is not there, a device that is not listed and a path that is not there are
/// each an error naming what was read.
#[test]
fn the_files_of_this_process_are_read() {
    let me = std::process::id();
    let cpu = read_cpu(me).unwrap();
    assert!(cpu.threads.contains_key(&me));
    assert!(read_io(me).is_ok());
    assert!(
        read_cpu(u32::MAX)
            .unwrap_err()
            .starts_with("/proc/4294967295/stat: ")
    );
    assert!(
        read_io(u32::MAX)
            .unwrap_err()
            .starts_with("/proc/4294967295/io: ")
    );
    assert!(
        read_disk(u32::MAX, u32::MAX)
            .unwrap_err()
            .contains("has no device")
    );
    let here = std::env::temp_dir();
    assert!(device_of(&here).is_ok());
    assert!(free_bytes(&here).is_ok());
    assert!(
        device_of(&here.join("no-such-dir"))
            .unwrap_err()
            .contains("no-such-dir")
    );
    assert!(
        free_bytes(&here.join("no-such-dir"))
            .unwrap_err()
            .starts_with("statvfs of ")
    );
    let facts = machine();
    assert!(facts.starts_with("available_parallelism="), "{facts}");
    assert!(
        facts.contains(" kernel=") && facts.contains(" mem_total_kib="),
        "{facts}"
    );
}

const MAIN_STAT: &str = "7 (main) S 1 7 7 0 -1 4194368 100 0 0 0 7 5 0 0 20 0 3 0 1000";
const WORKER_STAT: &str = "100 (worker) S 1 7 7 0 -1 4194368 100 0 0 0 2 1 0 0 20 0 3 0 1000";
const NO_SUCH: &str = "No such file or directory (os error 2)";

/// Writes `text` to `path` under `root`, with the directories above it.
fn put(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// Asserts that the threads of a process are those of its task directory that are numbered and
/// have a stat that parses: an entry whose name is no number, a thread without a stat and a
/// thread whose stat is not a stat are left out, and the total is the process's own.
#[test]
fn the_threads_of_a_process_are_those_of_its_task_directory_that_can_be_read() {
    let dir = TestDir::under(std::env::temp_dir(), "procfs-threads");
    let proc = dir.path();
    put(proc, "7/stat", MAIN_STAT);
    put(proc, "7/task/100/stat", WORKER_STAT);
    put(proc, "7/task/101/stat", "garbage");
    std::fs::create_dir_all(proc.join("7/task/102")).unwrap();
    put(proc, "7/task/not-a-thread/stat", WORKER_STAT);
    let cpu = read_cpu_in(proc, 7).unwrap();
    assert_eq!(cpu.total, 12);
    assert_eq!(
        cpu.threads,
        Threads::from([(100, ("worker".to_owned(), 3))])
    );
}

/// Asserts that a process whose stat is missing or has no CPU times, or that has no task
/// directory, is an error naming the file read, in full.
#[test]
fn a_process_whose_cpu_cannot_be_read_is_an_error_naming_the_file() {
    let dir = TestDir::under(std::env::temp_dir(), "procfs-cpu-errors");
    let proc = dir.path();
    let shown = proc.display();
    assert_eq!(
        read_cpu_in(proc, 7).unwrap_err(),
        format!("{shown}/7/stat: {NO_SUCH}")
    );
    put(proc, "7/stat", "7 (main) S 1");
    assert_eq!(
        read_cpu_in(proc, 7).unwrap_err(),
        format!("{shown}/7/stat has no CPU times")
    );
    put(proc, "7/stat", MAIN_STAT);
    assert_eq!(
        read_cpu_in(proc, 7).unwrap_err(),
        format!("{shown}/7/task: {NO_SUCH}")
    );
}

/// Asserts that the disk bytes of a process are read from its `io` file, and that a missing file
/// or one without the counters is an error naming the file, in full.
#[test]
fn the_disk_bytes_of_a_process_are_read_from_its_io_file() {
    let dir = TestDir::under(std::env::temp_dir(), "procfs-io");
    let proc = dir.path();
    let shown = proc.display();
    assert_eq!(
        read_io_in(proc, 7).unwrap_err(),
        format!("{shown}/7/io: {NO_SUCH}")
    );
    put(proc, "7/io", "rchar: 1\n");
    assert_eq!(
        read_io_in(proc, 7).unwrap_err(),
        format!("{shown}/7/io has no read_bytes and write_bytes")
    );
    put(proc, "7/io", "read_bytes: 4096\nwrite_bytes: 8192\n");
    assert_eq!(read_io_in(proc, 7), Ok((4096, 8192)));
}

/// Asserts that the memory of a process is read from its status file, and that a missing file, an
/// unreadable one (a directory) and one without the lines are each an error naming the file, in
/// full; and that this process's own status can be read.
#[test]
fn the_memory_of_a_process_is_read_from_its_status_file() {
    let dir = TestDir::under(std::env::temp_dir(), "procfs-status");
    let proc = dir.path();
    let shown = proc.display();
    assert_eq!(
        read_status_in(proc, 7).unwrap_err(),
        format!("{shown}/7/status: {NO_SUCH}")
    );
    put(proc, "7/status", "Name:\ttierstore\n");
    assert_eq!(
        read_status_in(proc, 7).unwrap_err(),
        format!("{shown}/7/status has no RssAnon, VmRSS, VmHWM and Threads")
    );
    put(proc, "7/status", STATUS);
    assert_eq!(read_status_in(proc, 7).unwrap().threads, 642);
    std::fs::create_dir_all(proc.join("8/status")).unwrap();
    assert!(
        read_status_in(proc, 8)
            .unwrap_err()
            .starts_with(&format!("{shown}/8/status: "))
    );
    assert!(read_status(std::process::id()).unwrap().threads >= 1);
    assert!(
        read_status(u32::MAX)
            .unwrap_err()
            .starts_with("/proc/4294967295/status: ")
    );
}

/// Asserts that the counters of a device are read from the diskstats file, and that a file that
/// cannot be read and a device that is not in it are each an error naming the file, in full.
#[test]
fn the_counters_of_a_device_are_read_from_the_diskstats_file() {
    let dir = TestDir::under(std::env::temp_dir(), "procfs-diskstats");
    let stats = dir.path().join("diskstats");
    let shown = stats.display();
    assert_eq!(
        read_disk_in(&stats, 8, 0).unwrap_err(),
        format!("{shown}: {NO_SUCH}")
    );
    put(
        dir.path(),
        "diskstats",
        "   8       0 sda 100 5 2000 300 50 6 900 400 0 1234 700\n",
    );
    assert_eq!(
        read_disk_in(&stats, 8, 0),
        Ok(Disk {
            sectors_read: 2000,
            sectors_written: 900,
            io_ms: 1234
        })
    );
    assert_eq!(
        read_disk_in(&stats, 9, 1).unwrap_err(),
        format!("{shown} has no device 9:1")
    );
}

/// Asserts that the facts of a machine are its kernel and its memory as the files give them, and
/// `unknown` for each file that is not there.
#[test]
fn the_machine_facts_are_read_from_the_files_and_unknown_without_them() {
    let dir = TestDir::under(std::env::temp_dir(), "procfs-machine");
    let proc = dir.path();
    let bare = machine_in(proc);
    assert!(
        bare.ends_with(" kernel=unknown mem_total_kib=unknown"),
        "{bare}"
    );
    put(proc, "sys/kernel/osrelease", "6.1.0-test\n");
    put(proc, "meminfo", "MemTotal:       2048 kB\n");
    let facts = machine_in(proc);
    assert!(
        facts.ends_with(" kernel=6.1.0-test mem_total_kib=2048"),
        "{facts}"
    );
}
