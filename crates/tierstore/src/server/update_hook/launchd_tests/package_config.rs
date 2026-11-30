//! A config update of a Mac that runs the macOS installer package and the Mac's own file
//! (`packaging/macos/tierstore.toml`, one process with an `fs` interface), run through the config
//! hook's steps over the machine's own host as `config-hook` builds it for launchd: `SystemHost`
//! with the installed binary as the one that serves and the staged package root's alone (its copy
//! of the file goes to the check on standard input), `LaunchctlJobs`, and the config hook's record
//! in `StateFiles`, all under a scratch root ([`Mac`] of `package.rs`). The config package is
//! staged as hostkeeper's `macos-pkg` installer stages a version (`tree/` under a version
//! directory root's alone) and installed as its `activate` installs it. The job's process reads the
//! node's file from the disk when launchd starts it and when it executes the next image, and its
//! `/metricz` names the digest of what it read, as the server renders it.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::fake::{assert_failed, assert_ok};
use super::package::{
    CONFIG_FILE, CURRENT, LABEL, MOUNT, Mac, NODE_FILE, install_copy, package_binary, set_mode,
    stage_copy,
};
use crate::server::update_hook::config_hook::{Common, Running, launchd_step};
use crate::server::update_hook::machine::testing::me;
use crate::server::update_hook::machine::{
    CONFIG_STATE_FILE, LAUNCHCTL_PROGRAM, LaunchctlJobs, LaunchdTimes, StateFiles,
};
use crate::server::update_hook::system::{
    BOOTOUT_TIMEOUT, GONE_ATTEMPTS, LAUNCHCTL_TIMEOUT, SYSTEMCTL_PROGRAM, SystemConfig, host_for,
};
use crate::server::update_hook::{
    Class, Done, LAUNCHD_PLIST, LaunchdPorts, Mode, Params, Reason, Record, STATE_DIR, StateDir,
    Step,
};

/// Where hostkeeper keeps the versions of the Macs' config package.
const CONFIG_PACKAGES: &str = "/var/lib/hostkeeper/packages/tierstore-config-mac-build";

/// The version directory of the config package `version`.
fn config_release(version: &str) -> String {
    format!("{CONFIG_PACKAGES}/{version}")
}

/// A Mac whose job serves 0.3.202 of the installer package on the Mac's own file, with nothing in
/// flight.
fn serving_mac(name: &str) -> Mac {
    let mac = Mac::new(name);
    mac.stage(CURRENT);
    mac.activate(CURRENT);
    let booted = mac.launchctl(&["bootstrap", "system", LAUNCHD_PLIST]);
    assert_eq!(booted.expect("bootstrap").code, Some(0));
    assert_eq!(mac.read_by_job().as_deref(), Some(NODE_FILE));
    let service = mac.at(CONFIG_PACKAGES);
    fs::create_dir_all(&service).expect("config packages");
    set_mode(&service, 0o711);
    mac
}

/// Stages the config package `version`, whose file is `text`, as hostkeeper's installer stages it.
fn stage_config(mac: &Mac, version: &str, text: &str) {
    let payload = mac.at(&format!("/../work/{version}.config"));
    let file = payload.join(CONFIG_FILE.trim_start_matches('/'));
    let mut dir = payload.clone();
    for part in Path::new(CONFIG_FILE)
        .parent()
        .expect("etc")
        .components()
        .skip(1)
    {
        dir.push(part);
        fs::create_dir_all(&dir).expect("payload directory");
        set_mode(&dir, 0o755);
    }
    fs::write(&file, text).expect("payload file");
    set_mode(&file, 0o644);
    set_mode(&payload, 0o755);
    let at = mac.at(&config_release(version));
    fs::create_dir(&at).expect("version directory");
    stage_copy(&payload, &at.join("tree"));
    set_mode(&at, 0o700);
}

/// hostkeeper's `activate` of the config package `version` (and of the kept one, in a rollback).
fn activate_config(mac: &Mac, version: &str) {
    install_copy(&mac.at(&config_release(version)).join("tree"), &mac.at("/"));
}

/// The params hostkeeper writes for the config package `version`, after `previous`: the keys the
/// Macs' config package names, and the updater's.
fn config_params(version: &str, previous: &str) -> Params {
    Params::parse(&format!(
        "config_file = \"{CONFIG_FILE}\"\nservice_manager = \"launchd\"\n\
         launchd_label = \"{LABEL}\"\n\
         \"updater.staged_release\" = \"{}\"\n\"updater.target_version\" = \"{version}\"\n\
         \"updater.previous_release\" = \"{}\"\n\"updater.previous_version\" = \"{previous}\"\n",
        config_release(version),
        config_release(previous),
    ))
    .expect("params")
}

/// Runs `step` of the config hook as `config-hook` runs it on a Mac (root): the installed binary
/// of the package is the one that serves, and the config hook's record is its own.
fn config_step(mac: &Mac, step: Step, params: &Params) -> Done {
    let root = mac.at("/");
    let config = SystemConfig {
        root: root.clone(),
        owner: me(),
        release_owner: me(),
        hook_uid: 0,
        systemctl: SYSTEMCTL_PROGRAM,
        launchctl: LAUNCHCTL_PROGRAM,
        poll: Duration::from_millis(1),
        runner: mac,
    };
    let host = host_for(&config, &params.service_manager)
        .with_binary(PathBuf::from(package_binary()))
        .with_root_only(params.staged_release.clone());
    let release = Path::new("/");
    let running = Running {
        host: &host,
        release,
    };
    let times = LaunchdTimes {
        call: LAUNCHCTL_TIMEOUT,
        bootout: BOOTOUT_TIMEOUT,
        gone_attempts: GONE_ATTEMPTS,
        poll: Duration::from_secs(1),
    };
    let launchd = LaunchctlJobs::new(mac, mac, times);
    let state = StateFiles::new(mac.at(STATE_DIR), me()).with_record(CONFIG_STATE_FILE);
    let service = mac.state();
    let ports = LaunchdPorts {
        launchd: &launchd,
        instances: mac,
        host: &running,
        provider: &mac.provider,
        clock: mac,
        state: &state,
    };
    let common = Common {
        service: &service,
        release,
        build: CURRENT,
    };
    launchd_step(step, params, LABEL, &ports, &common)
}

/// The config hook's record.
fn config_record(mac: &Mac) -> Record {
    let state = StateFiles::new(mac.at(STATE_DIR), me()).with_record(CONFIG_STATE_FILE);
    Record::decode(&state.load().expect("load").expect("a record")).expect("decode")
}

/// The `launchctl` subcommands that act on the job (every one but `print`).
fn acts(mac: &Mac) -> Vec<String> {
    mac.launchctl_verbs()
        .into_iter()
        .filter(|verb| verb != "print")
        .collect()
}

/// One config update of `mac` to the package `version` whose file is `text`, as hostkeeper runs
/// it: `prepare` records the hand-over and stops nothing, `activate` installs the file, `cutover`
/// hands the same process over to the next image on the new file, and `verify` and `cleanup`
/// commit.
fn config_update(mac: &Mac, version: &str, previous: &str, text: &str) {
    let (pid, _) = mac.serving().expect("the job serves");
    stage_config(mac, version, text);
    let params = config_params(version, previous);
    let prepared = config_step(mac, Step::Prepare, &params);
    assert_ok(&prepared);
    assert!(
        prepared
            .report
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("hands over to the next image")),
        "{prepared:?}"
    );
    assert_eq!(config_record(mac).mode, Some(Mode::Handover));
    activate_config(mac, version);
    assert_ok(&config_step(mac, Step::Cutover, &params));
    assert_eq!(
        mac.serving(),
        Some((pid, CURRENT.to_owned())),
        "the same process"
    );
    assert_eq!(mac.read_by_job().as_deref(), Some(text), "the new file");
    assert_ok(&config_step(mac, Step::Verify, &params));
    assert_ok(&config_step(mac, Step::Cleanup, &params));
    let record = config_record(mac);
    assert!(record.committed() && !record.updating, "{record:?}");
    assert_eq!(record.mode, None);
}

/// The Mac's own file with another cache budget.
fn budget(size: &str) -> String {
    let from = "budget           = \"200GiB\"";
    assert_eq!(NODE_FILE.matches(from).count(), 1);
    NODE_FILE.replace(from, &format!("budget           = \"{size}\""))
}

/// Asserts that a Mac of the installer package, serving the Mac's own file, takes a config update
/// and a second one right after it each by one `SIGUSR2` and no boot-out or bootstrap: the same
/// process (same pid) serves on the new file after each, the volume is verified, the mount is
/// listed throughout, and the release's record is not touched. Catches the refusal of every config
/// update of a Mac that serves (`mode_unsupported`), a config update that restarts the job (which
/// unmounts under the jobs), and one the machine's own host cannot run (the check of the staged
/// copy that the account cannot reach, or a digest of a file other than the one installed).
#[test]
fn a_mac_of_the_package_takes_two_config_updates_by_handing_over() {
    let mac = serving_mac("mac-config-handover");
    config_update(&mac, "0.1904.0", "0.1897.0", &budget("300GiB"));
    assert_eq!(acts(&mac), ["kill"]);
    config_update(&mac, "0.1905.0", "0.1904.0", &budget("400GiB"));
    assert_eq!(acts(&mac), ["kill", "kill"]);
    assert!(mac.at(MOUNT).join("trees").is_dir());
    assert!(
        !mac.at(STATE_DIR).join("state.json").exists(),
        "the release's record"
    );
}

/// Asserts that a config package whose file the binary that serves refuses fails `prepare` with
/// config_refused, blamed on the release (`class` release), before anything is recorded or
/// signalled, with the job's process still on the file before. Catches a bad file handed to the
/// next image, which would exit on it, and launchd would start the job again, unmounted.
#[test]
fn a_mac_of_the_package_refuses_a_bad_config_package_with_the_old_process_serving() {
    let mac = serving_mac("mac-config-refused");
    stage_config(&mac, "0.1904.0", "not = = toml\n");
    let params = config_params("0.1904.0", "0.1897.0");
    let done = config_step(&mac, Step::Prepare, &params);
    assert_failed(&done, Reason::ConfigRefused);
    assert_eq!(done.report.class, Class::Release);
    assert!(
        done.report
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("not a TOML file")),
        "{done:?}"
    );
    assert!(acts(&mac).is_empty());
    assert_eq!(mac.read_by_job().as_deref(), Some(NODE_FILE));
    let state = StateFiles::new(mac.at(STATE_DIR), me()).with_record(CONFIG_STATE_FILE);
    assert!(state.load().expect("load").is_none_or(|bytes| {
        Record::decode(&bytes).is_ok_and(|record| record == Record::idle(None))
    }));
}
