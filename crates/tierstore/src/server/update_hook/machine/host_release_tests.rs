//! What the verb `install-binary` asks of the host: the version directory a release link names,
//! the ids of any account, and the user the hook runs as.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use super::super::ports::{PortError, PortKind};
use super::testing::{FakeRunner, LIMIT, exit, me, scratch};
use super::{Call, DSCL_PROGRAM, SystemHost};

/// The packages of a host, as hostkeeper names them.
const PACKAGES: &str = "/var/lib/hostkeeper/packages/tierstore";

fn message(error: PortError) -> String {
    match error {
        PortError::Failed {
            kind: PortKind::Host,
            message,
        } => message,
        other => panic!("not a host failure: {other:?}"),
    }
}

/// Asserts that a link at the release path is read, whatever the form of its target: a relative
/// target is a directory beside the link, an absolute target is the host's path as it stands.
/// Catches an install of `current` that looks for the binary at the link's own `bin/` and so
/// follows whatever `current` names when it is read, or one that joins an absolute target to the
/// link's directory.
#[test]
fn a_release_link_names_the_version_directory_it_points_to() {
    let (_guard, root) = scratch("host-version-dir");
    let packages = root.join(PACKAGES.trim_start_matches('/'));
    fs::create_dir_all(&packages).unwrap();
    symlink("0.5.0", packages.join("current")).unwrap();
    symlink(
        "/var/lib/hostkeeper/packages/tierstore/0.4.0",
        packages.join("previous"),
    )
    .unwrap();
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT);
    assert_eq!(
        host.version_dir(&Path::new(PACKAGES).join("current"))
            .unwrap(),
        Path::new(PACKAGES).join("0.5.0")
    );
    assert_eq!(
        host.version_dir(&Path::new(PACKAGES).join("previous"))
            .unwrap(),
        Path::new("/var/lib/hostkeeper/packages/tierstore/0.4.0")
    );
}

/// Asserts that a release path that is a directory is its own version directory (the hook is
/// given those), and that one that is not there is an error naming it and the cause.
#[test]
fn a_release_directory_is_its_own_and_an_absent_one_is_refused() {
    let (_guard, root) = scratch("host-version-dir-plain");
    let release = root.join(PACKAGES.trim_start_matches('/')).join("0.5.0");
    fs::create_dir_all(&release).unwrap();
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT);
    let version = Path::new(PACKAGES).join("0.5.0");
    assert_eq!(host.version_dir(&version).unwrap(), version);
    let absent = Path::new(PACKAGES).join("0.6.0");
    assert_eq!(
        message(host.version_dir(&absent).unwrap_err()),
        format!(
            "the release {} cannot be read: No such file or directory (os error 2)",
            absent.display()
        )
    );
}

/// Asserts that the ids of any account are read from `etc/passwd` under the root (not only the
/// service account's), and that an account that is not there is named with the file.
#[test]
fn an_account_is_looked_up_in_the_password_file_by_name() {
    let (_guard, root) = scratch("host-account-passwd");
    fs::create_dir_all(root.join("etc")).unwrap();
    fs::write(
        root.join("etc/passwd"),
        "tierstore:x:991:992::/var/lib/tierstore:/usr/sbin/nologin\nother:x:7:8::/:/bin/sh\n",
    )
    .unwrap();
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(root.clone(), &runner, LIMIT);
    assert_eq!(host.account_ids("other").unwrap(), (7, 8));
    assert_eq!(host.account_ids("tierstore").unwrap(), (991, 992));
    assert_eq!(
        message(host.account_ids("nobody-here").unwrap_err()),
        format!(
            "{} has no account nobody-here",
            root.join("etc/passwd").display()
        )
    );
    assert!(runner.calls().is_empty());
}

/// Asserts that on a Mac the ids of the account the verb is given come from the directory
/// service, by that account's name and not the service account's.
#[test]
fn a_macs_account_is_looked_up_in_the_directory_service_by_name() {
    let (_guard, root) = scratch("host-account-dscl");
    let runner = FakeRunner::replying(vec![exit(0, "UniqueID: 301\nPrimaryGroupID: 302\n", "")]);
    let host = SystemHost::new(root, &runner, LIMIT).with_directory_service();
    assert_eq!(host.account_ids("_other").unwrap(), (301, 302));
    assert_eq!(
        runner.calls(),
        vec![Call::new(
            DSCL_PROGRAM,
            &[".", "-read", "/Users/_other", "UniqueID", "PrimaryGroupID"],
            LIMIT
        )]
    );
}

/// Asserts that the hook's user is the one the process runs as unless a test says otherwise.
#[test]
fn the_hook_user_is_the_process_user_unless_told_otherwise() {
    let runner = FakeRunner::replying(vec![]);
    let host = SystemHost::new(PathBuf::from("/"), &runner, LIMIT);
    assert_eq!(host.hook_user(), me());
    assert_eq!(host.with_hook_user(0).hook_user(), 0);
}
