//! What `launchctl print` and `print-disabled` say, as the check reads them.

use super::*;
use crate::mac::update::model::Model;
use crate::mac::update::{FS_LABEL, LABEL};

/// Asserts that the process, the exit status (with or without its name) and the signal of a job
/// are read from what `launchctl print` shows, that a job with a process is not done, and that a
/// job with an exit status or a signal and no process is.
#[test]
fn a_job_is_read_from_what_launchctl_prints() {
    let running =
        "system/x = {\n\tstate = running\n\tpid = 412\n\tlast exit code = (never exited)\n}\n";
    assert_eq!(
        job(running),
        Job {
            pid: Some(412),
            exit: None,
            signal: None
        }
    );
    assert!(!job(running).done());
    let exited = job("system/x = {\n\tlast exit code = 78: EX_CONFIG\n}\n");
    assert_eq!(
        exited,
        Job {
            pid: None,
            exit: Some(78),
            signal: None
        }
    );
    assert!(exited.done());
    let signalled = job("system/x = {\n\tlast terminating signal = Killed: 9\n}\n");
    assert_eq!(
        signalled,
        Job {
            pid: None,
            exit: None,
            signal: Some("Killed: 9".to_owned())
        }
    );
    assert!(signalled.done());
    let waiting = job("system/x = {\n\tstate = waiting\n}\n");
    assert_eq!(waiting, Job::default());
    assert!(!waiting.done());
    assert_eq!(job("\tpid = soon\n").pid, None);
    let both = Job {
        pid: Some(1),
        exit: Some(0),
        signal: None,
    };
    assert!(!both.done());
}

/// Asserts that a label that is not loaded is no error, by the status 113 of `launchctl print` and
/// by its words alone; that a loaded job shows its process; and that any other failure is named
/// with the command, the status and the error, or, when the program cannot be run, with that.
#[test]
fn a_label_that_is_not_loaded_is_not_an_error() {
    let mut model = Model::fixed();
    assert_eq!(print(&mut model, LABEL).unwrap(), Printed::NotLoaded);
    model.fail(
        "/bin/launchctl print",
        "Could not find service \"tierstore\" in domain for system\n",
    );
    assert_eq!(print(&mut model, LABEL).unwrap(), Printed::NotLoaded);

    let mut model = Model::fixed();
    model.boot();
    let pid = model.node_pid().unwrap();
    assert_eq!(
        print(&mut model, LABEL).unwrap(),
        Printed::Loaded(Job {
            pid: Some(pid),
            exit: None,
            signal: None
        })
    );

    let mut model = Model::fixed();
    model.fail("/bin/launchctl print", "launchctl: boom\n");
    assert_eq!(
        print(&mut model, LABEL).unwrap_err(),
        "/bin/launchctl print system/tierstore exited Some(1): launchctl: boom"
    );
    let mut model = Model::fixed();
    model.unstartable.push(LAUNCHCTL.to_owned());
    assert_eq!(
        print(&mut model, LABEL).unwrap_err(),
        "/bin/launchctl could not be started"
    );
}

/// Asserts that a job that exited 2 and has no process is found, and that a job with a process, a
/// label that is not loaded, and a failed `launchctl` are not found or are named.
#[test]
fn a_job_that_exited_2_with_no_process_is_found() {
    let mut model = Model::fixed();
    model.boot();
    assert!(!exited_2(&mut model, LABEL).unwrap());
    assert!(!exited_2(&mut model, FS_LABEL).unwrap());
    let mut model = Model::fixed();
    model.refuses_from = 0;
    model.boot();
    assert!(exited_2(&mut model, LABEL).unwrap());
    model.fail("/bin/launchctl print", "boom\n");
    assert_eq!(
        exited_2(&mut model, LABEL).unwrap_err(),
        "/bin/launchctl print system/tierstore exited Some(1): boom"
    );
}

/// Asserts that the labels loaded are the third column of the lines of `launchctl list` after its
/// header, and that a `launchctl list` that fails is named.
#[test]
fn the_labels_loaded_are_read_from_launchctl_list() {
    let mut model = Model::fixed();
    model.boot();
    model.leave_loaded("com.example.other");
    assert_eq!(
        labels(&mut model).unwrap(),
        ["com.example.other", "tierstore"]
    );
    assert_eq!(labels(&mut Model::fixed()).unwrap(), Vec::<String>::new());

    let mut model = Model::fixed();
    model.fail("/bin/launchctl list", "boom\n");
    assert_eq!(
        labels(&mut model).unwrap_err(),
        "/bin/launchctl list exited Some(1): boom"
    );
}

/// Asserts that a label is disabled when `print-disabled` lists it so, in either of the words
/// macOS has used, that an enabled label and a label not listed are not, and that a failed
/// `launchctl` is named.
#[test]
fn a_disabled_label_is_read_from_print_disabled() {
    let mut model = Model::fixed();
    assert!(!disabled(&mut model, FS_LABEL).unwrap());
    model
        .run(LAUNCHCTL, &["disable", "system/tierstore-fs"])
        .unwrap();
    assert!(disabled(&mut model, FS_LABEL).unwrap());
    assert!(!disabled(&mut model, LABEL).unwrap());
    model.old_print_disabled = true;
    assert!(disabled(&mut model, FS_LABEL).unwrap());
    model.fail("/bin/launchctl print-disabled", "no\n");
    assert_eq!(
        disabled(&mut model, FS_LABEL).unwrap_err(),
        "/bin/launchctl print-disabled system exited Some(1): no"
    );
}
