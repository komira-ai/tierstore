//! The parsers of `/proc` text, and the reads of this process's own files.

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
