//! The marks [`Pages`] keeps of the files of the mount, and the notifications it writes.

use std::sync::{Arc, Condvar, Mutex};

use tsfuse::ReplyDevice;

use super::{MOST_PER_SHARD, Pages, SHARDS};

/// A descriptor of the connection that records the notifications written to it, each as the inode
/// and the offset it drops from (negative: the attributes alone), and that holds every write while
/// it is shut.
#[derive(Default)]
struct Told {
    told: Mutex<Vec<(u64, i64)>>,
    shut: Mutex<bool>,
    opened: Condvar,
}

impl ReplyDevice for Told {
    fn send(&self, parts: &[&[u8]]) -> std::io::Result<()> {
        let mut shut = self.shut.lock().unwrap();
        while *shut {
            shut = self.opened.wait(shut).unwrap();
        }
        let message = parts.concat();
        let word = |at: usize| u64::from_le_bytes(message[at..at + 8].try_into().unwrap());
        // `fuse_out_header` (the length, the notification's code where a reply has its error, and
        // unique 0), then `fuse_notify_inval_inode_out`, to the end of the file.
        assert_eq!(message.len(), 40);
        assert_eq!(message[..8], [40, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!((word(8), word(32)), (0, 0));
        self.told.lock().unwrap().push((word(16), word(24) as i64));
        Ok(())
    }
}

impl Told {
    /// The notifications written so far, taken.
    fn take(&self) -> Vec<(u64, i64)> {
        std::mem::take(&mut *self.told.lock().unwrap())
    }

    /// Holds (`true`) or lets go of (`false`) the writes.
    fn shut(&self, shut: bool) {
        *self.shut.lock().unwrap() = shut;
        self.opened.notify_all();
    }
}

/// Marks that tell through a [`Told`].
fn telling() -> (Pages, Arc<Told>) {
    let pages = Pages::default();
    let told = Arc::new(Told::default());
    let device: Arc<dyn ReplyDevice> = told.clone();
    pages.notify_through(device).unwrap();
    (pages, told)
}

/// Asserts that a file is kept only once vouched for: not before (a process starts vouching for
/// none), and that dropping its attributes is written at once, inline, as a notification of the
/// attributes alone, and is no mark.
#[test]
fn a_file_is_kept_once_vouched_for_and_its_attributes_are_dropped_inline() {
    let (pages, told) = telling();
    assert!(!pages.keeps(9));
    pages.drop_attrs(9);
    assert_eq!(told.take(), [(9, -1)]);
    assert!(!pages.keeps(9));
    pages.vouch(9);
    assert!(pages.keeps(9));
    assert!(!pages.keeps(10));
}

/// Asserts that a file vouched for is no longer once the answer it was vouched for is not taken,
/// that a doubt since is kept (a second doubt is not a first), and that a file with no mark keeps
/// none.
#[test]
fn a_file_is_vouched_for_no_longer_when_its_answer_is_not_taken_and_a_doubt_stays() {
    let (pages, told) = telling();
    pages.vouch(6);
    pages.unvouch(6);
    assert!(!pages.keeps(6));
    pages.vouch(6);
    assert!(pages.doubt(6));
    pages.unvouch(6);
    assert!(!pages.doubt(6));
    pages.unvouch(7);
    assert!(!pages.keeps(7));
    assert!(pages.doubt(7));
    pages.settled();
    assert_eq!(told.take(), [(6, 0), (7, 0)]);
}

/// Asserts that the first doubt of a file has the kernel drop its pages and attributes (from
/// offset 0, to its end) and answers true, that a second doubt answers false and tells nothing,
/// that a doubted file is not kept, and that once vouched for again the next doubt is a first
/// again. A file never vouched for is doubted first once.
#[test]
fn the_first_doubt_since_a_file_was_vouched_for_drops_its_pages_once() {
    let (pages, told) = telling();
    assert!(pages.doubt(5));
    assert!(!pages.doubt(5));
    pages.settled();
    assert_eq!(told.take(), [(5, 0)]);
    pages.vouch(5);
    assert!(pages.doubt(5));
    assert!(!pages.keeps(5));
    pages.settled();
    assert_eq!(told.take(), [(5, 0)]);
}

/// Asserts that a file read through a handle of the process before has the kernel drop its pages
/// unless this process vouches for it, each time, and leaves its mark as it was.
#[test]
fn a_file_read_through_an_earlier_handle_is_dropped_unless_vouched_for() {
    let (pages, told) = telling();
    pages.distrust(3);
    pages.distrust(3);
    pages.vouch(4);
    pages.distrust(4);
    pages.settled();
    assert_eq!(told.take(), [(3, 0), (3, 0)]);
    assert!(!pages.keeps(3));
    assert!(pages.keeps(4));
}

/// Asserts that the pages are dropped from a thread of their own, not the caller's: a doubt
/// returns while the connection holds every write, and waiting for the notifications to be
/// written returns only once they are.
#[test]
fn a_doubt_does_not_wait_for_its_notification_to_be_written() {
    let (pages, told) = telling();
    told.shut(true);
    assert!(pages.doubt(8));
    assert_eq!(told.take(), []);
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            pages.settled();
            told.take()
        });
        told.shut(false);
        assert_eq!(waiting.join().unwrap(), [(8, 0)]);
    });
}

/// Asserts that a full map of marks is emptied before it takes another inode: of the inodes of
/// one map, each of the most it holds stays vouched for until one more is marked, after which
/// only that one is; that an inode it holds already is marked again without emptying it; and
/// that the other maps are kept.
#[test]
fn a_full_map_of_marks_is_emptied_for_a_new_inode() {
    let pages = Pages::default();
    pages.vouch(1);
    let inodes = |count: usize| (0..count as u64).map(|k| k * SHARDS as u64);
    for ino in inodes(MOST_PER_SHARD) {
        pages.vouch(ino);
    }
    pages.vouch(0);
    assert!(inodes(MOST_PER_SHARD).all(|ino| pages.keeps(ino)));
    let more = (MOST_PER_SHARD * SHARDS) as u64;
    pages.vouch(more);
    assert!(pages.keeps(more));
    assert!(!pages.keeps(0));
    assert!(pages.keeps(1));
}

/// Asserts that with no connection to tell, the marks are kept and nothing is waited for.
#[test]
fn with_no_connection_the_marks_are_kept_and_nothing_is_told() {
    let pages = Pages::default();
    pages.drop_attrs(1);
    assert!(pages.doubt(1));
    pages.distrust(1);
    pages.settled();
    assert!(!pages.keeps(1));
    assert_eq!(format!("{pages:?}"), "Pages { .. }");
}
