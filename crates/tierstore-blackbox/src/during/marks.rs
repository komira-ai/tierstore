//! The marks of a switch in the instances' logs, read as they are written: a thread reads the end
//! of each instance's standard error every [`WATCH_EVERY`] and stamps each line it knows
//! ([`MARKERS`]) with the rig's clock, so that a mark is late by at most that.
//!
//! The lines are tierstore's own (one line per event, with no time of its own): the new instance's
//! two steps of its start that end with the old instance's `ack` and `done`, the old instance's
//! line when it has said `bye`, the new instance's write role, and the provider's socket.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::calls::{Mark, Marker};
use crate::clock::Stopwatch;

/// How often the logs are read.
pub const WATCH_EVERY: Duration = Duration::from_millis(20);

/// The text of each line a mark is read from, and the mark.
pub const MARKERS: [(&str, Marker); 5] = [
    (
        "start: asking the running instance for its mount and sockets took",
        Marker::Ack,
    ),
    (
        "start: the running instance's quiesce of its mount took",
        Marker::Quiesced,
    ),
    ("fs: a successor serves the mount", Marker::Bye),
    ("took the write role in", Marker::WriteRole),
    ("the mount provider is at", Marker::Provider),
];

/// The marker of `line`, if it is one of [`MARKERS`].
#[must_use]
pub fn marker_of(line: &str) -> Option<Marker> {
    MARKERS
        .iter()
        .find(|(text, _)| line.contains(text))
        .map(|(_, marker)| *marker)
}

/// The end of one log.
#[derive(Debug)]
struct Tail {
    unit: char,
    path: PathBuf,
    offset: u64,
    partial: String,
}

impl Tail {
    /// The log of `unit` at `path`, read from its end now (from its start when it is not there).
    fn new(unit: char, path: PathBuf) -> Self {
        let offset = std::fs::metadata(&path).map_or(0, |meta| meta.len());
        Self {
            unit,
            path,
            offset,
            partial: String::new(),
        }
    }

    /// The markers of the whole lines written since the last read.
    fn read(&mut self) -> Vec<Marker> {
        let mut bytes = Vec::new();
        let read = std::fs::File::open(&self.path).and_then(|mut file| {
            file.seek(SeekFrom::Start(self.offset))?;
            file.read_to_end(&mut bytes)
        });
        let Ok(read) = read else {
            return Vec::new();
        };
        self.offset += read as u64;
        self.partial.push_str(&String::from_utf8_lossy(&bytes));
        let Some(last) = self.partial.rfind('\n') else {
            return Vec::new();
        };
        let whole: String = self.partial.drain(..=last).collect();
        whole.lines().filter_map(marker_of).collect()
    }
}

/// What the thread and the watch share.
#[derive(Debug, Default)]
struct Shared {
    stop: AtomicBool,
    marks: Mutex<Vec<Mark>>,
}

fn locked(marks: &Mutex<Vec<Mark>>) -> MutexGuard<'_, Vec<Mark>> {
    marks.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The reading of the logs (module docs), until it is dropped.
#[derive(Debug)]
pub struct Watch {
    shared: Arc<Shared>,
    clock: Stopwatch,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    /// Reads the logs `logs` (each of its unit) from their ends now, stamping on `clock`.
    #[must_use]
    pub(crate) fn start(logs: Vec<(char, PathBuf)>, clock: Stopwatch) -> Self {
        let shared = Arc::new(Shared::default());
        let mut tails: Vec<Tail> = logs
            .into_iter()
            .map(|(unit, path)| Tail::new(unit, path))
            .collect();
        let thread = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || {
                while !shared.stop.load(Ordering::SeqCst) {
                    for tail in &mut tails {
                        let at = clock.elapsed();
                        let unit = tail.unit;
                        let marks = tail
                            .read()
                            .into_iter()
                            .map(|marker| Mark { at, unit, marker });
                        locked(&shared.marks).extend(marks);
                    }
                    std::thread::sleep(WATCH_EVERY);
                }
            })
        };
        Self {
            shared,
            clock,
            thread: Some(thread),
        }
    }

    /// Adds a mark of the rig's own, of `unit`, now.
    pub fn push(&self, unit: char, marker: Marker) {
        let at = self.clock.elapsed();
        locked(&self.shared.marks).push(Mark { at, unit, marker });
    }

    /// The marks so far, in the order of their times.
    #[must_use]
    pub fn marks(&self) -> Vec<Mark> {
        let mut marks = locked(&self.shared.marks).clone();
        marks.sort_by_key(|mark| mark.at);
        marks
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
#[path = "marks_tests.rs"]
mod tests;
