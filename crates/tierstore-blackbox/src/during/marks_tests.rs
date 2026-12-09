//! The marks read from logs written by the test: the lines tierstore writes, a line written in
//! two parts, a log that is not there yet, and the rig's own marks.

use super::*;

/// Asserts the marker of each line tierstore writes at a step of a hand-over, and that another
/// line has none.
#[test]
fn each_line_of_a_hand_over_has_its_marker() {
    let lines = [
        (
            "tierstore: start: asking the running instance for its mount and sockets took 12 ms",
            Some(Marker::Ack),
        ),
        (
            "tierstore: start: the running instance's quiesce of its mount took 950 ms",
            Some(Marker::Quiesced),
        ),
        (
            "tierstore fs: a successor serves the mount; S3 and OCI are served until it takes them",
            Some(Marker::Bye),
        ),
        (
            "tierstore: took the write role in 3 ms",
            Some(Marker::WriteRole),
        ),
        (
            "tierstore: the mount provider is at /run/p.sock",
            Some(Marker::Provider),
        ),
        ("tierstore: listening", None),
    ];
    for (line, marker) in lines {
        assert_eq!(marker_of(line), marker, "{line}");
    }
}

/// Asserts that a log is read from its end at the start (what was there before is no mark), that
/// a line is read once it is whole, that a log made after the start is read from its start, and
/// that a log that cannot be opened has no marks.
#[test]
fn a_tail_reads_whole_lines_written_since_its_start() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "blackbox-marks-tail");
    let log = dir.path().join("a.err");
    std::fs::write(&log, "tierstore fs: a successor serves the mount\n").unwrap();
    let mut tail = Tail::new('a', log.clone());
    assert_eq!(tail.read(), Vec::new());
    let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    std::io::Write::write_all(&mut file, b"tierstore fs: a successor ").unwrap();
    assert_eq!(tail.read(), Vec::new());
    std::io::Write::write_all(
        &mut file,
        b"serves the mount\nother\ntierstore: took the write",
    )
    .unwrap();
    assert_eq!(tail.read(), vec![Marker::Bye]);
    std::io::Write::write_all(&mut file, b" role in 1 ms\n").unwrap();
    assert_eq!(tail.read(), vec![Marker::WriteRole]);

    let later = dir.path().join("b.err");
    let mut fresh = Tail::new('b', later.clone());
    assert_eq!(fresh.read(), Vec::new());
    std::fs::write(&later, "tierstore: the mount provider is at /p\n").unwrap();
    assert_eq!(fresh.read(), vec![Marker::Provider]);
}

/// Asserts that a watch stamps the marks of each unit's log with its unit, with the rig's own
/// marks among them in the order of their times, until it is dropped.
#[test]
fn a_watch_stamps_each_units_marks() {
    let dir = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "blackbox-marks-watch");
    let (a, b) = (dir.path().join("a.err"), dir.path().join("b.err"));
    let watch = Watch::start(vec![('a', a.clone()), ('b', b.clone())], Stopwatch::start());
    watch.push('a', Marker::Killed);
    std::fs::write(
        &b,
        "tierstore: start: asking the running instance for its mount and sockets took 1 ms\n",
    )
    .unwrap();
    while watch.marks().len() < 2 {
        std::thread::sleep(WATCH_EVERY);
    }
    let marks = watch.marks();
    let seen: Vec<(char, Marker)> = marks.iter().map(|mark| (mark.unit, mark.marker)).collect();
    assert_eq!(seen, vec![('a', Marker::Killed), ('b', Marker::Ack)]);
    assert!(marks[0].at <= marks[1].at);
    drop(watch);
}
