//! The start line of a program the rig or the Mac check starts: the first line of its standard
//! output with a word `listen=<address>` (tierstore's `tierstore <version> listen=<address> ...`,
//! `fake-s3 listen=<address> ...`), read while every line is copied to the program's log.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::process::ChildStdout;
use std::sync::mpsc;

/// Copies `stdout` line by line to `log`, sending the first line with a `listen=` word and the
/// address it names.
pub(crate) fn copy(
    stdout: Option<ChildStdout>,
    mut log: File,
    sent: &mpsc::Sender<(String, String)>,
) {
    let mut first = true;
    let lines = stdout
        .map(BufReader::new)
        .into_iter()
        .flat_map(BufRead::lines);
    for line in lines.map_while(Result::ok) {
        let _ = writeln!(log, "{line}");
        if let Some(listen) = listen_of(&line).filter(|_| first) {
            first = false;
            let listen = listen.to_owned();
            let _ = sent.send((line, listen));
        }
    }
}

/// The address of the word `listen=<address>` of `line`.
pub(crate) fn listen_of(line: &str) -> Option<&str> {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix("listen="))
        .filter(|address| !address.is_empty())
}
