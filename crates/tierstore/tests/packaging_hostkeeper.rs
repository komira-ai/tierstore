//! The files hostkeeper's package of tierstore installs (`packaging/hostkeeper/units`) against
//! the binary and the update hook: the systemd template `tierstore@.service` serves with the copy
//! of the release's binary that every start puts in place (`SERVICE_BINARY`, outside hostkeeper's
//! package directories, which only root may enter; the one `+` line of the unit, the first
//! `ExecStartPre=`, which runs the install step as root), with flags the binary parses, checks the
//! file before it serves, has no start condition, is enabled at boot, waits for the drain and
//! restarts a failed start with a growing wait and no start limit; the launchd plist
//! `tierstore.plist` puts the same copy in place as root and executes it as `_tierstore`, is
//! installed under the name the hook bootstraps (`LAUNCHD_PLIST`), and lets launchd wait for the
//! drain. The template the deb and rpm packages install (`packaging/tierstore@.service`) is held
//! to this one but for the binary, which is the package's, at the path the hook finds in a staged
//! release of the package, for the install step, which it has none of, and for its order on the
//! cache volume's unit and before the job agent ([`PACKAGE_ONLY_LINES`]), which this package has
//! no unit for.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test: a failed unwrap or expect is the failure it reports"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Parser;
use tierstore::server::cli::Args;
#[path = "packaging/example.rs"]
mod example;
#[path = "packaging/unit_checks.rs"]
mod unit_checks;

use example::{defaults, example_file_in};
use unit_checks::{
    INSTALL_BINARY_LINE, MOUNT_NAMESPACE_OPTIONS, grants_cap_sys_admin_alone,
    mount_namespace_options, values, with_service_line,
};

use tierstore::server::update_hook::{
    LAUNCHD_PLIST, PACKAGE_RELEASE_BINARY, POLL_INTERVAL, PROBE_ATTEMPTS, READY_ATTEMPTS,
    SERVICE_BINARY,
};

/// The words in the name of a flag that say it holds a secret.
const SECRET_WORDS: [&str; 5] = ["key", "secret", "credential", "token", "password"];

/// The directory hostkeeper keeps its packages in, which only root may enter: no unit serves with
/// a program under it, since every unit serves as an account of its own.
const PACKAGES: &str = "/var/lib/hostkeeper/packages/";

/// The link hostkeeper keeps to the release in use: the one place under [`PACKAGES`] that a unit
/// names (hostkeeper's placed-path lint refuses any other).
const CURRENT: &str = "/var/lib/hostkeeper/packages/tierstore/current";

/// The drain of a process that is not on macOS and is given no part of it: the defaults of
/// `server.drain_lb_wait` and `server.drain_deadline`, which the xtask test of the package holds
/// the template's `TimeoutStopSec=` to (`LINUX_DRAIN_SECS` there).
#[cfg(not(target_os = "macos"))]
const LINUX_DRAIN: (Duration, Duration) = (Duration::from_secs(10), Duration::from_secs(15 * 60));

/// The drain of a process on macOS that is given no part of it, which the plist's `ExitTimeOut` is
/// above (`MACOS_DRAIN_SECS` in the xtask test of the package).
const MACOS_DRAIN: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(60));

/// The systemd template.
const TEMPLATE: &str = "tierstore@.service";

/// The lines of the deb and rpm packages' template that the archive's has not: the order on the
/// cache volume's unit, which only those packages install, and before the job agent of a build
/// node. The archive package is left as it is.
const PACKAGE_ONLY_LINES: [&str; 3] = [
    "Requires=tierstore-cache-volume.service",
    "After=tierstore-cache-volume.service",
    "Before=js-agent-crun.service",
];

/// The directory of the files of the package.
fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/hostkeeper/units")
}

/// The text of a file of the directory.
fn read(file: &str) -> String {
    std::fs::read_to_string(dir().join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

/// The value of the one `key=` line of a unit.
fn value(unit: &str, key: &str) -> String {
    let mut found = values(unit, key);
    assert_eq!(found.len(), 1, "{key} appears once: {found:?}");
    found.remove(0)
}

/// The words of the template's `ExecStart=`.
fn exec_start(unit: &str) -> Vec<String> {
    value(unit, "ExecStart")
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// The words of each `ExecStartPre=` of the template, in order, the prefix of the command kept on
/// its first word.
fn exec_start_pre(unit: &str) -> Vec<Vec<String>> {
    values(unit, "ExecStartPre")
        .iter()
        .map(|line| line.split_whitespace().map(str::to_owned).collect())
        .collect()
}

/// The words of a command that serves under the template's flags and runs the file check: those
/// of `ExecStart=` and `--check-config`.
fn checked(serving: &[String]) -> Vec<String> {
    let mut words = serving.to_vec();
    words.push("--check-config".to_owned());
    words
}

/// A value of a property list.
#[derive(Clone, Debug, PartialEq)]
enum Plist {
    Text(String),
    Integer(i64),
    Bool(bool),
    Array(Vec<Plist>),
    Dict(BTreeMap<String, Plist>),
}

/// The value an XML element of a property list stands for.
fn plist_value(node: roxmltree::Node<'_, '_>) -> Plist {
    let text = || node.text().unwrap_or_default().to_owned();
    match node.tag_name().name() {
        "string" => Plist::Text(text()),
        "integer" => Plist::Integer(text().parse().expect("an integer")),
        "true" => Plist::Bool(true),
        "false" => Plist::Bool(false),
        "array" => Plist::Array(
            node.children()
                .filter(|n| n.is_element())
                .map(plist_value)
                .collect(),
        ),
        "dict" => {
            let items: Vec<_> = node.children().filter(|n| n.is_element()).collect();
            let mut dict = BTreeMap::new();
            for pair in items.chunks(2) {
                assert_eq!(pair[0].tag_name().name(), "key", "{pair:?}");
                let key = pair[0].text().unwrap_or_default().to_owned();
                assert!(
                    dict.insert(key.clone(), plist_value(pair[1])).is_none(),
                    "{key} twice"
                );
            }
            Plist::Dict(dict)
        }
        other => panic!("<{other}> is not a value of a property list"),
    }
}

/// The plist's top-level dictionary.
fn plist() -> BTreeMap<String, Plist> {
    plist_of("tierstore.plist")
}

/// The top-level dictionary of the plist `file`.
fn plist_of(file: &str) -> BTreeMap<String, Plist> {
    let text = read(file);
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..roxmltree::ParsingOptions::default()
    };
    let doc = roxmltree::Document::parse_with_options(&text, options).expect("XML");
    let root = doc.root_element();
    assert_eq!(root.tag_name().name(), "plist");
    let mut top = root.children().filter(|n| n.is_element());
    let Some(Plist::Dict(dict)) = top.next().map(plist_value) else {
        panic!("the plist holds one dictionary");
    };
    assert!(top.next().is_none());
    dict
}

/// The string the plist gives `key`.
fn text<'a>(dict: &'a BTreeMap<String, Plist>, key: &str) -> &'a str {
    match dict.get(key) {
        Some(Plist::Text(text)) => text,
        other => panic!("{key} is {other:?}"),
    }
}

/// The plist's whole `ProgramArguments`: the install step, `--`, and the command that serves.
fn arguments() -> Vec<String> {
    match plist().get("ProgramArguments") {
        Some(Plist::Array(words)) => words
            .iter()
            .map(|word| match word {
                Plist::Text(text) => text.clone(),
                other => panic!("an argument is {other:?}"),
            })
            .collect(),
        other => panic!("ProgramArguments is {other:?}"),
    }
}

/// The command the plist serves with: the words of `ProgramArguments` after `--`, the program
/// first.
fn serving_words() -> Vec<String> {
    let words = arguments();
    let at = words.iter().position(|word| word == "--").expect("a `--`");
    words[at + 1..].to_vec()
}

/// Asserts that the template runs the copy the hook puts at `SERVICE_BINARY` (not the binary
/// inside hostkeeper's package, which its account `tierstore` cannot reach), and that the flags
/// parse as the binary parses them: `--config` is a file under `/etc/tierstore`, and the two flags
/// of the drain are given. It would catch a template that runs a binary its account cannot run,
/// or a flag the binary refuses, either of which would leave the instance failing at every start.
#[test]
fn the_template_runs_the_installed_binary_with_flags_the_binary_parses() {
    let unit = read(TEMPLATE);
    let words = exec_start(&unit);
    assert_eq!(words[0], SERVICE_BINARY);
    assert_eq!(value(&unit, "User"), "tierstore");
    let args = Args::try_parse_from(&words).expect("the template's flags");
    assert_eq!(
        args.config.as_deref(),
        Some(Path::new("/etc/tierstore/config.toml"))
    );
    assert_eq!(args.drain_lb_wait, None);
    assert_eq!(args.drain_deadline, None);
}

/// Asserts that the binary itself takes the command line of both templates (hostkeeper's and the
/// deb and rpm packages') and the example file: run with the words of `ExecStart=` after the
/// program, the file `--config` names replaced by a copy of `packaging/config.toml` with its key
/// files, cache directory and account ([`example_file_in`]), and `--check-config` (which reads the
/// file and the key files, looks the account up, and binds nothing), it exits 0 and says nothing:
/// the example, a cache node with its `s3`, `fs` and `mount-provider` interfaces, loads. And that a word of the command line the binary does not take fails
/// the same run (status 2, naming it). It would catch a flag or a file the binary refuses, with
/// which every start of an instance fails at the file check of its `ExecStartPre=`.
#[test]
fn the_binary_accepts_the_units_command_line_and_the_example_file() {
    let scratch = tierstore_testkit::dir::TestDir::under(std::env::temp_dir(), "unit-check");
    let file = example_file_in(scratch.path());
    let check = |words: &[String]| {
        let args: Vec<String> = words[1..]
            .iter()
            .map(|word| match word.as_str() {
                "/etc/tierstore/config.toml" => file.display().to_string(),
                other => other.to_owned(),
            })
            .chain(["--check-config".to_owned()])
            .collect();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_tierstore"))
            .args(&args)
            .output()
            .expect("the binary runs");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    for (name, unit) in [(TEMPLATE, read(TEMPLATE)), ("package", package_template())] {
        let words = exec_start(&unit);
        assert!(
            words.contains(&"/etc/tierstore/config.toml".to_owned()),
            "{name}"
        );
        assert_eq!(
            check(&words),
            (Some(0), String::new(), String::new()),
            "{name}"
        );
    }
    let mut wrong = exec_start(&read(TEMPLATE));
    wrong.push("--no-such-flag".to_owned());
    let (code, stdout, stderr) = check(&wrong);
    assert_eq!((code, stdout), (Some(2), String::new()));
    assert!(stderr.contains("--no-such-flag"), "{stderr}");
}

/// Asserts that a process on Linux (or anywhere but macOS) with no drain key waits 10 s for the
/// load balancers and 15 min for the requests in flight, which is the drain the template's
/// `TimeoutStopSec=` is sized for. It would catch a default raised past the stop timeout, which
/// would let systemd kill a drain in progress.
#[cfg(not(target_os = "macos"))]
#[test]
fn the_units_stop_timeouts_cover_the_drain_the_defaults_make() {
    let cli = defaults();
    assert_eq!((cli.drain_lb_wait, cli.drain_deadline), LINUX_DRAIN);
}

/// Asserts that a process on macOS with no drain key waits 1 s and 60 s, the drain the plist's
/// `ExitTimeOut` is sized for (a loopback service has no load balancer to wait for). It would
/// catch a macOS default raised past `ExitTimeOut`.
#[cfg(target_os = "macos")]
#[test]
fn the_macos_defaults_are_the_drain_the_plist_waits_for() {
    let cli = defaults();
    assert_eq!((cli.drain_lb_wait, cli.drain_deadline), MACOS_DRAIN);
}

/// Asserts that no marker or other condition decides whether an instance starts: neither
/// template has a `Condition*=` or `Assert*=` line or names the hook's markers (`run-<letter>`),
/// so both instances start at boot, after a crash and at a force of hostkeeper, whatever the hook
/// wrote. It would catch a start condition put back, with which a restart that no hook step
/// drives (a force, a reboot after a rollback to an older release) would leave the service
/// without an instance.
#[test]
fn neither_template_has_a_start_condition_or_names_the_hooks_markers() {
    for (name, unit) in [("archive", read(TEMPLATE)), ("package", package_template())] {
        let lines = settings_of(&unit);
        let conditions: Vec<&String> = lines
            .iter()
            .filter(|line| line.starts_with("Condition") || line.starts_with("Assert"))
            .collect();
        assert_eq!(conditions, Vec::<&String>::new(), "{name}");
        let markers: Vec<&String> = lines.iter().filter(|line| line.contains("/run-")).collect();
        assert_eq!(markers, Vec::<&String>::new(), "{name}");
        assert_eq!(values(&unit, "ConditionPathExists"), Vec::<String>::new());
    }
}

/// Asserts the start steps of hostkeeper's template, exactly and in this order, both before
/// `ExecStart=`: the install step run as root (`+`, through `current`, the line of
/// `INSTALL_BINARY_LINE`), then the file check, the copy with the flags of `ExecStart=` and
/// `--check-config`. It would catch an install step that is missing (a start the hook does not
/// drive would then serve with the copy of an earlier release), one that runs after the check or
/// after the process, and a check that names another file than the process serves.
#[test]
fn the_template_installs_the_binary_and_checks_the_file_before_it_serves() {
    let unit = read(TEMPLATE);
    let lines = settings_of(&unit);
    let at = |prefix: &str| {
        lines
            .iter()
            .position(|line| line.starts_with(prefix))
            .unwrap_or_else(|| panic!("no {prefix}"))
    };
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("ExecStartPre="))
            .count(),
        2
    );
    assert_eq!(lines[at("ExecStartPre=")], INSTALL_BINARY_LINE);
    assert_eq!(
        INSTALL_BINARY_LINE,
        format!("ExecStartPre=+{CURRENT}/bin/tierstore update-hook install-binary")
    );
    assert!(at("ExecStartPre=+") < at("ExecStartPre=/"));
    assert!(at("ExecStartPre=/") < at("ExecStart="));
    let pre = exec_start_pre(&unit);
    assert_eq!(
        pre[0],
        [
            format!("+{CURRENT}/bin/tierstore"),
            "update-hook".to_owned(),
            "install-binary".to_owned()
        ]
    );
    assert_eq!(pre[1], checked(&exec_start(&unit)));
    assert_eq!(pre[1][0], SERVICE_BINARY);
}

/// Asserts that the template is enabled at boot (`WantedBy=multi-user.target`, the only
/// `[Install]` key), that the state directory it makes is `tierstore`, private to the account, and
/// that the unit runs as an account that is not root. The marker and the hand-over socket live in
/// that directory.
#[test]
fn the_template_is_enabled_at_boot_with_a_private_state_directory() {
    let unit = read(TEMPLATE);
    assert_eq!(value(&unit, "WantedBy"), "multi-user.target");
    for key in ["RequiredBy", "Alias"] {
        assert_eq!(values(&unit, key), Vec::<String>::new(), "{key}");
    }
    assert_eq!(value(&unit, "StateDirectory"), "tierstore");
    assert_eq!(value(&unit, "StateDirectoryMode"), "0700");
    assert_eq!(value(&unit, "UMask"), "0077");
    assert_ne!(value(&unit, "User"), "root");
}

/// Asserts that systemd stops an instance with SIGTERM after a timeout no shorter than the wait of
/// the load balancers plus the deadline of the drain plus the 5 s the reconciler's lease release
/// may take; that a failed start is tried again after 2 s, with a wait that grows in ten steps to
/// 60 s, and never given up (no start limit); that the exit statuses 3 and 4, which a restart
/// cannot mend, are not restarted and 2, a file that may be mended, is; and that an exit 0, the
/// end of a drain after a hand-over, is not a failure (`Restart=on-failure`). It would catch a
/// SIGKILL of a drain in progress, a drained instance that systemd starts again, a unit left
/// failed for good by a start limit, and the S3 unit's 30 s and 5 in an hour left in the one
/// unit.
#[test]
fn the_template_waits_for_the_drain_and_does_not_restart_a_clean_exit() {
    let unit = read(TEMPLATE);
    let cli = defaults();
    assert_eq!(value(&unit, "KillSignal"), "SIGTERM");
    let seconds: u64 = value(&unit, "TimeoutStopSec").parse().expect("seconds");
    let drain = cli.drain_lb_wait + cli.drain_deadline + Duration::from_secs(5);
    let timeout = Duration::from_secs(seconds);
    assert!(timeout >= drain, "{timeout:?} is less than {drain:?}");
    assert_eq!(value(&unit, "Restart"), "on-failure");
    assert_eq!(value(&unit, "RestartPreventExitStatus"), "3 4");
    assert_eq!(value(&unit, "RestartSec"), "2");
    assert_eq!(value(&unit, "RestartSteps"), "10");
    assert_eq!(value(&unit, "RestartMaxDelaySec"), "60");
    assert_eq!(value(&unit, "StartLimitIntervalSec"), "0");
    assert_eq!(values(&unit, "StartLimitBurst"), Vec::<String>::new());
}

/// Asserts that no secret is on the command line of the template or in its environment: no flag's
/// name speaks of a key, a secret, a credential, a token or a password, and the unit sets no
/// environment variable and reads no environment file.
#[test]
fn no_secret_is_on_the_templates_command_line_or_in_its_environment() {
    let unit = read(TEMPLATE);
    for flag in exec_start(&unit)
        .iter()
        .filter(|word| word.starts_with("--"))
    {
        assert!(
            !SECRET_WORDS.iter().any(|secret| flag.contains(secret)),
            "{flag}"
        );
    }
    let environment = unit.lines().filter(|line| line.starts_with("Environment"));
    assert_eq!(environment.count(), 0);
}

/// Asserts the hardening the template keeps without a mount namespace (docs/design/one-service.md
/// section 2.2): no new privileges, a device filter that allows the standard pseudo devices and
/// `/dev/fuse` alone, no namespace the process may make, the network families of its fronts, no
/// real-time scheduling, no change of personality, no writable and executable memory, the native
/// system calls of a service and of a mount alone, and a umask that keeps its files its own.
#[test]
fn the_template_is_hardened() {
    let unit = read(TEMPLATE);
    let wanted = [
        ("NoNewPrivileges", "yes"),
        ("DevicePolicy", "closed"),
        ("DeviceAllow", "/dev/fuse rw"),
        ("RestrictNamespaces", "yes"),
        ("RestrictAddressFamilies", "AF_UNIX AF_INET AF_INET6"),
        ("RestrictRealtime", "yes"),
        ("LockPersonality", "yes"),
        ("MemoryDenyWriteExecute", "yes"),
        ("SystemCallArchitectures", "native"),
        (
            "SystemCallFilter",
            "@system-service @mount pidfd_open pidfd_getfd",
        ),
        ("UMask", "0077"),
    ];
    for (key, want) in wanted {
        assert_eq!(value(&unit, key), want, "{key}");
    }
}

/// Asserts that the plist is a LaunchDaemon of the one job the hook boots out and bootstraps: it
/// is a file named as the hook's `LAUNCHD_PLIST` names it, its program puts the copy at
/// `SERVICE_BINARY` in place from the release `current` names and executes it as `_tierstore`
/// (`ProgramArguments` exactly the install step, `--run-as _tierstore`, `--`, and the copy with
/// the node's file), the serving command's flags parse as the binary parses them, the job has no
/// `UserName` or `GroupName` (it would run the install step as an account that cannot enter the
/// package directories), and launchd starts it at load and keeps it alive. It would catch a plist
/// the hook cannot find by name, one that runs a binary `_tierstore` cannot reach, one that
/// serves as root, and one that launchd does not restart.
#[test]
fn the_plist_installs_the_binary_and_serves_it_as_the_service_account_kept_alive() {
    let installed = Path::new(LAUNCHD_PLIST).file_name().unwrap();
    assert_eq!(installed, "tierstore.plist");
    assert!(dir().join(installed).is_file());
    let dict = plist();
    assert_eq!(text(&dict, "Label"), "tierstore");
    for key in ["UserName", "GroupName"] {
        assert_eq!(dict.get(key), None, "{key}");
    }
    assert_eq!(dict.get("RunAtLoad"), Some(&Plist::Bool(true)));
    assert_eq!(dict.get("KeepAlive"), Some(&Plist::Bool(true)));
    assert_eq!(
        arguments(),
        [
            format!("{CURRENT}/bin/tierstore").as_str(),
            "update-hook",
            "install-binary",
            "--release",
            CURRENT,
            "--run-as",
            "_tierstore",
            "--",
            SERVICE_BINARY,
            "--config",
            "/usr/local/tierstore/etc/tierstore.toml",
        ]
    );
    let words = serving_words();
    assert_eq!(words[0], SERVICE_BINARY);
    let args = Args::try_parse_from(&words).expect("the plist's flags");
    assert!(args.config.is_some_and(|file| file.is_absolute()));
    for key in dict.keys() {
        assert!(!key.contains("Environment"), "{key}");
    }
}

/// Asserts that launchd lets the drain finish before it kills the process: `ExitTimeOut` is at
/// least the plist's `--drain-lb-wait` plus `--drain-deadline`. It would catch a SIGKILL of a
/// drain in progress.
#[test]
fn launchd_waits_for_the_drain() {
    let args = Args::try_parse_from(serving_words()).expect("the plist's flags");
    assert_eq!(args.drain_lb_wait, None, "the drain is the file's keys");
    assert_eq!(args.drain_deadline, None, "the drain is the file's keys");
    let Some(Plist::Integer(seconds)) = plist().get("ExitTimeOut").cloned() else {
        panic!("ExitTimeOut is an integer");
    };
    let exit = Duration::from_secs(seconds.try_into().unwrap());
    let drain = MACOS_DRAIN.0 + MACOS_DRAIN.1;
    assert!(exit >= drain, "{exit:?} is less than {drain:?}");
}

/// Every systemd unit that makes or will make the node's FUSE mount: the template of hostkeeper's
/// package and the template of the deb and rpm packages.
fn mounting_units() -> [(&'static str, String); 2] {
    [
        (TEMPLATE, read(TEMPLATE)),
        ("packaging/tierstore@.service", package_template()),
    ]
}

/// Asserts that no unit that makes the mount sets an option that gives the service a mount
/// namespace of its own (docs/design/one-service.md section 2.2: the table's options and the path
/// options), with any value: the template of hostkeeper's package, the template of the deb and rpm
/// packages set none. And that the check finds each of them: a copy
/// of the template with `ProtectSystem=strict` added fails it, as does a copy with any other of
/// the options. It would catch an option put back in the template, with which the mount the
/// process makes stays in the service's own namespace and the job runtime and the next instance
/// never see it.
#[test]
fn the_unit_sets_no_option_that_makes_a_mount_namespace() {
    for (name, unit) in mounting_units() {
        assert_eq!(
            mount_namespace_options(&unit),
            Vec::<String>::new(),
            "{name}"
        );
    }
    let template = read(TEMPLATE);
    assert_eq!(
        mount_namespace_options(&with_service_line(&template, "ProtectSystem=strict")),
        ["ProtectSystem"]
    );
    for option in MOUNT_NAMESPACE_OPTIONS {
        let copy = with_service_line(&template, &format!("{option}=yes"));
        assert_eq!(mount_namespace_options(&copy), [option], "{option}");
    }
    let commented = with_service_line(&template, "#ProtectSystem=strict");
    assert_eq!(mount_namespace_options(&commented), Vec::<String>::new());
    // The cache volume's unit mounts the volume into the host's namespace too.
    let volume =
        std::fs::read_to_string(dir().join("../../tierstore-cache-volume.service")).unwrap();
    assert_eq!(mount_namespace_options(&volume), Vec::<String>::new());
}

/// Asserts that every unit that makes the mount grants `CAP_SYS_ADMIN`, the capability of the
/// mount (docs/design/one-service.md section 2.1), and no other: the bounding and the ambient set
/// are that one capability, as an account that is not root that gains no privilege by `execve`.
/// And that the check finds each way to grant more: a second capability on the line, a second
/// line that adds one, a bounding set of every capability but some, an ambient set left empty or
/// left out, a service run as root or that may gain privileges, and a command run with raised
/// privileges (`+`, `!`, `!!`, alone or after other prefixes), but not a `+` in an argument. The
/// one command that runs with raised privileges is the install step of the archive template,
/// `INSTALL_BINARY_LINE`, exactly: the same line with another word, another prefix, another key or
/// another program after the `+` fails, and the package's template has no such line at all. It
/// would catch a capability added to the template beyond the one the mount needs, and the
/// capability dropped, with which the process cannot mount, and a second command run as root.
#[test]
fn the_unit_grants_cap_sys_admin_and_no_other() {
    for (name, unit) in mounting_units() {
        assert_eq!(grants_cap_sys_admin_alone(&unit), Ok(()), "{name}");
    }
    let template = read(TEMPLATE);
    let bounding = "CapabilityBoundingSet=CAP_SYS_ADMIN\n";
    let ambient = "AmbientCapabilities=CAP_SYS_ADMIN\n";
    let defects = [
        (
            template.replace(
                bounding,
                "CapabilityBoundingSet=CAP_SYS_ADMIN CAP_NET_ADMIN\n",
            ),
            "CapabilityBoundingSet is {\"CAP_NET_ADMIN\", \"CAP_SYS_ADMIN\"}",
        ),
        (
            with_service_line(&template, "AmbientCapabilities=CAP_NET_RAW"),
            "AmbientCapabilities is {\"CAP_NET_RAW\", \"CAP_SYS_ADMIN\"}",
        ),
        (
            template.replace(bounding, "CapabilityBoundingSet=~CAP_SYS_MODULE\n"),
            "CapabilityBoundingSet=~CAP_SYS_MODULE keeps every capability but those",
        ),
        (
            template.replace(ambient, "AmbientCapabilities=\n"),
            "AmbientCapabilities is {}",
        ),
        (template.replace(ambient, ""), "AmbientCapabilities is {}"),
        (
            template.replace("User=tierstore\n", "User=root\n"),
            "User is [\"root\"]",
        ),
        (
            template.replace("NoNewPrivileges=yes\n", ""),
            "NoNewPrivileges is not yes",
        ),
        (
            with_service_line(&template, "ExecStartPre=+/usr/bin/true"),
            "ExecStartPre=+/usr/bin/true runs with raised privileges",
        ),
        (
            with_service_line(&template, "ExecStartPost=!!/usr/bin/true"),
            "ExecStartPost=!!/usr/bin/true runs with raised privileges",
        ),
        (
            with_service_line(&template, "ExecStartPre=-+/usr/bin/true"),
            "ExecStartPre=-+/usr/bin/true runs with raised privileges",
        ),
        (
            with_service_line(&template, "ExecStopPost= :!/usr/bin/true"),
            "ExecStopPost= :!/usr/bin/true runs with raised privileges",
        ),
    ];
    let install = INSTALL_BINARY_LINE;
    let install_defects = [
        format!("{install} --release /tmp"),
        install.replace("ExecStartPre=+", "ExecStartPre=-+"),
        install.replace("ExecStartPre=", "ExecStartPost="),
        install.replace("install-binary", "cutover"),
        install.replace("/current/bin/", "/0.4.0/bin/"),
        install.replace("ExecStartPre=+", "ExecStartPre=!!"),
    ];
    for defect in install_defects {
        let copy = with_service_line(&template, &defect);
        assert_eq!(
            grants_cap_sys_admin_alone(&copy),
            Err(format!("{defect} runs with raised privileges")),
            "{defect}"
        );
    }
    assert_eq!(values(&package_template(), "ExecStartPre").len(), 1);
    assert!(
        settings_of(&package_template())
            .iter()
            .all(|line| !line.contains("=+") && !line.contains("=!")),
        "the package's template runs nothing as root"
    );
    assert_eq!(
        settings_of(&template)
            .iter()
            .filter(|line| line.contains("=+") || line.contains("=!"))
            .collect::<Vec<_>>(),
        [install],
        "the one line that runs as root"
    );
    for (unit, why) in defects {
        assert_ne!(unit, template);
        assert_eq!(grants_cap_sys_admin_alone(&unit), Err(why.to_owned()));
    }
    // A `+` or `!` in an argument is not a prefix: the command runs as the unit's user.
    let argument = with_service_line(&template, "ExecStartPre=-/usr/bin/test +x != y");
    assert_eq!(grants_cap_sys_admin_alone(&argument), Ok(()));
}

/// Asserts that the template has what the process needs to make and keep the node's FUSE mount
/// (docs/design/one-service.md section 1.4), each with its value: the device and the system calls
/// of the mount, the descriptor store that keeps it across a restart, the restart wait (2 s,
/// growing to 60 s) and no start limit, so that a mount without a server comes back fast, the
/// runtime directories of the file system's state and of the mount point's parent, the account,
/// privilege, memory, umask and file limits, and a start that is done once the process says
/// `READY=1` (`Type=notify`, heard from the main process alone, with no bound that kills a slow
/// open of the cache). It would catch one of them dropped or changed, with which the one process
/// cannot make the mount or loses it at a restart, or a unit ordered after an instance starts
/// before its mount is there.
#[test]
fn the_template_has_what_the_one_process_needs_to_make_and_keep_the_mount() {
    let template = read(TEMPLATE);
    for (key, want) in [
        ("DeviceAllow", "/dev/fuse rw"),
        ("CapabilityBoundingSet", "CAP_SYS_ADMIN"),
        ("AmbientCapabilities", "CAP_SYS_ADMIN"),
        (
            "SystemCallFilter",
            "@system-service @mount pidfd_open pidfd_getfd",
        ),
        ("FileDescriptorStoreMax", "1"),
        ("FileDescriptorStorePreserve", "restart"),
        ("StartLimitIntervalSec", "0"),
        ("RestartSec", "2"),
        ("RestartSteps", "10"),
        ("RestartMaxDelaySec", "60"),
        ("RuntimeDirectory", "tierstore-fs tierstore"),
        ("RuntimeDirectoryPreserve", "yes"),
        ("User", "tierstore"),
        ("NoNewPrivileges", "yes"),
        ("MemoryDenyWriteExecute", "yes"),
        ("UMask", "0077"),
        ("Restart", "on-failure"),
        ("RestartPreventExitStatus", "3 4"),
        ("KillSignal", "SIGTERM"),
        ("SystemCallArchitectures", "native"),
        ("LockPersonality", "yes"),
        ("RestrictRealtime", "yes"),
        ("LimitNOFILE", "1048576"),
        ("Type", "notify"),
        ("NotifyAccess", "main"),
        ("TimeoutStartSec", "infinity"),
    ] {
        assert_eq!(value(&template, key), want, "{key}");
    }
}

/// Asserts that the unit of the one process sets `LimitNOFILE` to exactly 1048576, and that the
/// launchd job sets the soft and the hard `NumberOfFiles` to the same. It would catch either file
/// going back to a smaller limit, with which a build's open files run the process out of
/// descriptors and every open after them fails.
#[test]
fn every_unit_and_job_allows_1048576_open_files() {
    assert_eq!(value(&read(TEMPLATE), "LimitNOFILE"), "1048576");
    let job = plist();
    for limits in ["SoftResourceLimits", "HardResourceLimits"] {
        let Some(Plist::Dict(limit)) = job.get(limits) else {
            panic!("tierstore.plist: {limits} is a dictionary");
        };
        assert_eq!(
            limit.get("NumberOfFiles"),
            Some(&Plist::Integer(1_048_576)),
            "tierstore.plist: {limits}"
        );
    }
}

/// The `CPUWeight=` and `IOWeight=` systemd gives a unit that sets neither (`man systemd.resource-control`).
const SYSTEMD_DEFAULT_WEIGHT: u32 = 100;

/// Asserts that both templates, hostkeeper's and the deb and rpm packages', set `CPUWeight=` and
/// `IOWeight=` once each to 1000 (inside the 1 to 10000 systemd takes), ten times the weight of a
/// unit at systemd's default, which is what the job agent's unit, and the jobs inside it, have. It
/// would catch either line dropped or set back to the default, with which a node's jobs take the
/// CPU and the disk from their own mounts and reads on a busy host.
#[test]
fn both_templates_weigh_the_process_ten_times_a_default_unit() {
    for (name, unit) in [("archive", read(TEMPLATE)), ("package", package_template())] {
        for key in ["CPUWeight", "IOWeight"] {
            let weight: u32 = value(&unit, key).parse().expect("a weight");
            assert_eq!(weight, 10 * SYSTEMD_DEFAULT_WEIGHT, "{name}: {key}");
        }
    }
}

/// The template the deb and rpm packages install.
fn package_template() -> String {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/tierstore@.service");
    std::fs::read_to_string(file).expect("the package's template")
}

/// The lines of a unit that systemd reads: no comment, no blank line.
fn settings_of(unit: &str) -> Vec<String> {
    unit.lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

/// Asserts that the template of the deb and rpm packages says what the archive's template says,
/// line for line, but for the binary of `ExecStart=` and `ExecStartPre=`, the install step and the
/// lines of [`PACKAGE_ONLY_LINES`], each of which the package's template has once and the archive's
/// not at all:
/// the same state directory, account, file check, drain, restarts, hardening and `[Install]`, and
/// no start condition in either. The package's binary is the package manager's to replace, so its
/// template has no step that puts one in place. It would catch a package template that drifts from
/// the one the update hook was written against (a restart wait that differs, a state directory
/// without the hand-over socket, a hardening the hook's hand-over cannot run under).
#[test]
fn the_package_template_is_the_archive_template_but_for_the_binary_and_its_install_step() {
    let archive = settings_of(&read(TEMPLATE));
    let package = settings_of(&package_template());
    let package_binary = format!("/{}", PACKAGE_RELEASE_BINARY.trim_start_matches("tree/"));
    for line in PACKAGE_ONLY_LINES {
        let count = |unit: &[String]| unit.iter().filter(|l| l.as_str() == line).count();
        assert_eq!((count(&package), count(&archive)), (1, 0), "{line}");
    }
    let as_archive: Vec<String> = package
        .iter()
        .filter(|line| !PACKAGE_ONLY_LINES.contains(&line.as_str()))
        .map(|line| line.replace(&package_binary, SERVICE_BINARY))
        .collect();
    let archive_without_install: Vec<String> = archive
        .iter()
        .filter(|line| line.as_str() != INSTALL_BINARY_LINE)
        .cloned()
        .collect();
    assert_eq!(archive.len(), archive_without_install.len() + 1);
    assert_eq!(as_archive, archive_without_install);
    assert_ne!(
        package, archive,
        "the package's template runs its own binary"
    );
}

/// Asserts that both templates want the nft guard unit and start after it, besides the network
/// ordering they already have, and that neither requires it or is stopped with it: the guard is
/// its own unit, so the stop of the old instance in a hand-over leaves it under the new one, and a
/// host without `guard.nft` (whose guard unit is skipped) still starts its instances. And that the
/// package's template, alone, requires the cache volume's unit and starts after it and before the
/// job agent, which would catch an instance that starts with its cache volume not mounted.
#[test]
fn both_templates_want_the_guard_and_start_after_it_without_requiring_it() {
    let volume = "tierstore-cache-volume.service";
    for (unit, extra) in [(read(TEMPLATE), None), (package_template(), Some(volume))] {
        assert_eq!(
            values(&unit, "Wants"),
            ["network-online.target", "tierstore-guard.service"]
        );
        let after: Vec<&str> = ["network-online.target", "tierstore-guard.service"]
            .into_iter()
            .chain(extra)
            .collect();
        assert_eq!(values(&unit, "After"), after);
        assert_eq!(
            values(&unit, "Requires"),
            extra.into_iter().collect::<Vec<_>>()
        );
        let before = extra.map(|_| "js-agent-crun.service");
        assert_eq!(
            values(&unit, "Before"),
            before.into_iter().collect::<Vec<_>>()
        );
        for key in ["BindsTo", "PartOf"] {
            assert_eq!(values(&unit, key), Vec::<String>::new(), "{key}");
        }
    }
}

/// Asserts that the template of the packages runs the binary the hook asks in a staged release of
/// the package (`PACKAGE_RELEASE_BINARY` below the version's `tree/`, which is the root of the
/// package's files), on the host's `/etc/tierstore/config.toml`, with flags the binary parses, and
/// checks the file with that binary before it serves (`ExecStartPre=` of the same words and
/// `--check-config`). It would catch a template that runs another binary than the one the hook
/// checked the configuration with, that reads the example, or whose check runs another binary
/// than the process.
#[test]
fn the_package_template_runs_the_binary_the_hook_finds_in_a_release_of_the_package() {
    let unit = package_template();
    let words = exec_start(&unit);
    let in_tree = PACKAGE_RELEASE_BINARY
        .strip_prefix("tree")
        .expect("the binary is under the tree");
    assert_eq!(words[0], in_tree);
    let args = Args::try_parse_from(&words).expect("the template's flags");
    assert_eq!(
        args.config.as_deref(),
        Some(Path::new("/etc/tierstore/config.toml"))
    );
    assert_eq!(exec_start_pre(&unit), [checked(&words)]);
}

/// The `[hook.timeout_secs]` table of the package's manifest (`packaging/hostkeeper/manifest.toml.in`,
/// whose other tables have placeholders that are not TOML), in seconds by step.
fn step_bounds() -> BTreeMap<String, u64> {
    let file =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/hostkeeper/manifest.toml.in");
    let text = std::fs::read_to_string(file).expect("the manifest");
    let (_, rest) = text
        .split_once("[hook.timeout_secs]\n")
        .expect("a [hook.timeout_secs] table");
    let table = rest.split("\n[").next().expect("its lines");
    let table: toml::Table = table.parse().expect("the table is TOML");
    table
        .into_iter()
        .map(|(step, secs)| {
            (
                step,
                u64::try_from(secs.as_integer().expect("seconds")).expect("not negative"),
            )
        })
        .collect()
}

/// Whether a step bound of `secs` is above the looks of a step that starts a release and waits
/// for it: up to `READY_ATTEMPTS` looks for it to serve and `PROBE_ATTEMPTS` of the probe, a
/// `POLL_INTERVAL` apart; the rest of the bound is the start itself and the time of the requests.
fn above_the_looks(secs: u64) -> bool {
    let looks = POLL_INTERVAL * (READY_ATTEMPTS + PROBE_ATTEMPTS);
    Duration::from_secs(secs) > looks
}

/// Asserts that the manifest's bounds of the steps that start a release and wait for it to serve
/// (`cutover` and `rollback`) and of the one that confirms it again (`cleanup`) are above the
/// hook's looks, and that the `cutover` bound of 300 s that the manifest had before the wait
/// covered a slow open of the cache is not. It would catch a wait raised without its bound, after
/// which hostkeeper would kill a step that was still within its looks.
#[test]
fn the_manifests_step_bounds_are_above_the_hooks_looks() {
    let bounds = step_bounds();
    for step in ["cutover", "rollback", "cleanup"] {
        let secs = bounds[step];
        assert!(above_the_looks(secs), "{step} = {secs} s");
    }
    assert!(!above_the_looks(300));
}

/// The `ExitTimeOut` of the launchd job of `file`, in hostkeeper's package.
fn exit_timeout(file: &str) -> Duration {
    let Some(Plist::Integer(seconds)) = plist_of(file).get("ExitTimeOut").cloned() else {
        panic!("{file}: ExitTimeOut is an integer");
    };
    Duration::from_secs(seconds.try_into().expect("not negative"))
}

/// Asserts that the manifest's bounds of `cutover` and `rollback`, the same on both systems, cover
/// what those steps wait for on a Mac at the longest, a restart (`mode = "restart"`, the one
/// process of a Mac whose release cannot hand over): the bootout of the one job (its `ExitTimeOut`,
/// 210 s) and the hook's looks for the release to serve and its probe. It would catch an
/// `ExitTimeOut` raised past what the bound leaves room for, after which hostkeeper would kill a
/// step that launchd and the hook were still within.
#[test]
fn the_manifests_cutover_and_rollback_cover_the_bootout_and_the_looks() {
    let looks = POLL_INTERVAL * (READY_ATTEMPTS + PROBE_ATTEMPTS);
    let longest = exit_timeout("tierstore.plist") + looks;
    let bounds = step_bounds();
    for step in ["cutover", "rollback"] {
        let bound = Duration::from_secs(bounds[step]);
        assert!(
            bound > longest,
            "{step}: {bound:?} is not above {longest:?}"
        );
    }
    assert_eq!(exit_timeout("tierstore.plist"), Duration::from_secs(210));
}

/// The words of `command` that name a path inside hostkeeper's package directories.
fn package_words(command: &[String]) -> Vec<&str> {
    command
        .iter()
        .flat_map(|word| {
            word.trim_start_matches(['+', '-', '@', '!', ':'])
                .split('=')
        })
        .filter(|word| word.starts_with(PACKAGES))
        .collect()
}

/// Asserts that no unit and no launchd job of hostkeeper's package serves with a program inside
/// hostkeeper's package directories, which `tierstore` and `_tierstore` cannot enter: the program
/// the unit serves with (`ExecStart=`, and the check before it) and the program after the plist's
/// `--` are the copy at `SERVICE_BINARY`, as an account that is not root. The only words that name
/// the package directories are the install step's own, which runs from the release `current`
/// names (the `+` line of the unit, and the first words of the plist), and every one goes through
/// `current`, as hostkeeper's placed-path lint requires. It would catch a unit or a job that
/// serves with the binary through the release link or a version directory, which its account
/// cannot reach, and an install step through a version directory, which the lint refuses.
#[test]
fn only_the_install_step_runs_a_program_inside_the_package_directories() {
    let unit = read(TEMPLATE);
    assert_eq!(exec_start(&unit)[0], SERVICE_BINARY);
    assert_eq!(value(&unit, "User"), "tierstore");
    let pre = exec_start_pre(&unit);
    assert_eq!(pre[1][0], SERVICE_BINARY);
    assert_eq!(
        package_words(&pre[0]),
        [format!("{CURRENT}/bin/tierstore").as_str()]
    );
    let named: Vec<String> = settings_of(&unit)
        .into_iter()
        .filter(|line| line.contains(PACKAGES))
        .collect();
    assert_eq!(named, [INSTALL_BINARY_LINE]);
    let through_current = |word: &str| word == CURRENT || word.starts_with(&format!("{CURRENT}/"));
    assert!(package_words(&pre[0]).into_iter().all(through_current));
    let job = plist();
    let Some(Plist::Array(words)) = job.get("ProgramArguments") else {
        panic!("tierstore.plist: ProgramArguments is an array");
    };
    assert_eq!(
        words.first(),
        Some(&Plist::Text(format!("{CURRENT}/bin/tierstore"))),
        "tierstore.plist"
    );
    let serving = serving_words();
    assert_eq!(serving[0], SERVICE_BINARY);
    assert_eq!(package_words(&serving), Vec::<&str>::new());
    let all = arguments();
    let named = package_words(&all);
    assert_eq!(
        named,
        [format!("{CURRENT}/bin/tierstore").as_str(), CURRENT]
    );
    assert!(named.into_iter().all(through_current));
}
