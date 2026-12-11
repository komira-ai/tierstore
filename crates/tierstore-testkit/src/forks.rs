//! The forks of a test process, run one at a time together with the unmounts that need their
//! mount to be idle.
//!
//! From its fork until its exec, a child holds a copy of every descriptor of the process. Only
//! the exec closes the close-on-exec ones. So a file that one test of a binary has open in its
//! FUSE mount at that moment is also open in a child that another test of the same binary is
//! starting. If the first test then closes the file and unmounts (not lazily) before that child
//! has exec'd, it finds its mount busy: `umount2(2)` fails with `EBUSY`, and `fusermount3 -u`
//! exits 1.
//!
//! [`std::process::Command::spawn`] and [`std::process::Command::output`] return only once the
//! child has exec'd (or failed to). So a test binary that runs every fork through
//! [`one_at_a_time`] (every spawn, and every mount or unmount that may go through
//! `fusermount3`), and every unmount that must succeed, never has such an unmount meet a child
//! that still holds a descriptor of its mount. [`crate::reaped::spawn`] forks through it.
//!
//! The same holds for a socket: a listener a test closes stays open, and listening, in a child
//! that was forked while it was open and has not exec'd yet, so binding its port again fails
//! with "address in use". On macOS, which has no `close_range`, that child walks up to 4096
//! descriptors between its fork and its exec, which leaves a window wide enough to be hit. A
//! test that closes a listener to bind its port again closes it inside [`one_at_a_time`].

use std::sync::{Mutex, PoisonError};

/// Held while one caller of [`one_at_a_time`] runs.
static FORKS: Mutex<()> = Mutex::new(());

/// Runs `f` while no other caller of this function in this process runs, and returns what it
/// returns. A caller that panicked inside it does not block the next one.
pub fn one_at_a_time<T>(f: impl FnOnce() -> T) -> T {
    one_at_a_time_on(&FORKS, f)
}

/// [`one_at_a_time`] on `lock`: its test uses a lock of its own, since the other tests of this
/// crate take the process-wide one.
fn one_at_a_time_on<T>(lock: &Mutex<()>, f: impl FnOnce() -> T) -> T {
    let _one = lock.lock().unwrap_or_else(PoisonError::into_inner);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::TryLockError;

    /// The lock of this test alone: `reaped`'s spawns and `port`'s tests take [`FORKS`] at any
    /// moment, so it could not be asserted free.
    static LOCK: Mutex<()> = Mutex::new(());

    fn held() -> bool {
        matches!(LOCK.try_lock(), Err(TryLockError::WouldBlock))
    }

    /// One test, so no other test takes this lock between its checks.
    #[test]
    fn the_lock_is_held_while_a_caller_runs_and_a_panicked_caller_leaves_it_free() {
        assert!(!held());
        assert!(one_at_a_time_on(&LOCK, held));
        assert!(!held());
        let panicked =
            std::thread::spawn(|| one_at_a_time_on(&LOCK, || panic!("a caller that panics")))
                .join()
                .unwrap_err();
        assert_eq!(
            panicked.downcast_ref::<&str>(),
            Some(&"a caller that panics")
        );
        assert!(LOCK.is_poisoned());
        assert!(!held());
        assert_eq!(one_at_a_time_on(&LOCK, || (held(), 7)), (true, 7));
    }

    /// Catches a `one_at_a_time` that does not run its caller under the process-wide lock or
    /// does not give back its value.
    #[test]
    fn the_process_wide_lock_is_held_while_a_caller_runs() {
        let held = one_at_a_time(|| matches!(FORKS.try_lock(), Err(TryLockError::WouldBlock)));
        assert!(held);
        assert_eq!(one_at_a_time(|| 7), 7);
    }
}
