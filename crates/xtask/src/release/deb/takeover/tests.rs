use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;
use crate::fetch::Sha256;
use crate::release::deb::postinst;
use crate::release::script_host::{Host, RELOAD_CALL, SYSUSERS_CALL};

/// The guard unit's values on a host whose guard is the package's default.
const NFT: &str = "/usr/sbin/nft";

/// The stand-in of `systemctl` for these tests: it records itself, and then every file and link
/// below the root's `etc/systemd` at the time of the call, each as `present <path below the
/// root>`, sorted, so a test sees what the reload read.
const SYSTEMCTL_LISTING: &str = "#!/bin/sh
printf '%s\\n' \"${0##*/} $*\" >> \"$STUB_LOG\"
cd \"$DPKG_ROOT\" && find etc/systemd \\( -type f -o -type l \\) 2>/dev/null | sort | sed 's|^|present /|' >> \"$STUB_LOG\"
";

/// The text of `file` on a host whose guard is the package's default.
fn known(file: &HandFile) -> String {
    match file.known {
        Known::Text(text) => text.to_owned(),
        Known::GuardUnit => guard_unit_text(NFT, "inet", "tierstore_guard"),
    }
}

/// A host with systemd, the group and its `/etc/tierstore`, so that a `configure` makes only the
/// calls of the account and the reload, whose stand-in lists what is below `etc/systemd`.
fn host(name: &str) -> Host {
    let host = Host::new(name, true, true);
    std::fs::create_dir_all(host.root().join("etc/tierstore")).expect("the host's directory");
    host.stub("systemctl", SYSTEMCTL_LISTING);
    host
}

/// Where `path` (absolute on the host) is below the root of `host`.
fn at(host: &Host, path: &str) -> PathBuf {
    host.root().join(path.trim_start_matches('/'))
}

/// Puts `bytes` at `path` (absolute on the host) below the root of `host`.
fn place(host: &Host, path: &str, bytes: &[u8]) -> PathBuf {
    let file = at(host, path);
    std::fs::create_dir_all(file.parent().expect("a directory")).expect("its directory");
    std::fs::write(&file, bytes).expect("the hand-placed file");
    file
}

/// Every file and link below the root's `etc`, with its bytes (a link: its target).
fn tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.join("etc")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("a directory") {
            let path = entry.expect("an entry").path();
            let kind = path.symlink_metadata().expect("metadata").file_type();
            if kind.is_symlink() {
                let target = std::fs::read_link(&path).expect("a link");
                out.insert(path, target.into_os_string().into_encoded_bytes());
            } else if kind.is_dir() {
                out.insert(path.clone(), Vec::new());
                dirs.push(path);
            } else {
                out.insert(path.clone(), std::fs::read(&path).expect("a file"));
            }
        }
    }
    out
}

/// The line the postinst prints for a file it removed.
fn removed(path: &str) -> String {
    format!("tierstore: removed {path}, which held the text an earlier hand-placed file held")
}

/// The line the postinst prints for a file of other bytes that it left.
fn left_other(path: &str, bytes: &[u8]) -> String {
    format!(
        "tierstore: left {path} in place: it holds other bytes than the known text, sha256 {}",
        Sha256::of(bytes)
    )
}

/// The calls of a `configure` on [`host`] whose reload found the files `present` (absolute on the
/// host).
fn calls_with(present: &[&str]) -> Vec<String> {
    let mut calls = vec![SYSUSERS_CALL.to_owned(), RELOAD_CALL.to_owned()];
    let mut present: Vec<String> = present.iter().map(|p| format!("present {p}")).collect();
    present.sort();
    calls.extend(present);
    calls
}

/// The lines `printed`, each without its end.
fn lines(printed: &str) -> Vec<&str> {
    printed.lines().collect()
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "the Debian postinst runs on Linux alone, with its tools (sha256sum, cmp); another system's tools are not the ones it runs with"
)]
fn each_known_text_is_removed_before_the_reload() {
    // Catches: an entry whose text the script does not hold byte for byte (its file would stay),
    // a removal after the reload (systemd would read the units with the file), a removal that
    // reads the host's own /etc and not the one below $DPKG_ROOT, and a removal that fails the
    // install or leaves its directory gone.
    for (n, file) in HAND_FILES.iter().enumerate() {
        let host = host(&format!("takeover-known-{n}"));
        let placed = place(&host, file.path, known(file).as_bytes());
        let (ok, calls, printed) = host.run_output(&postinst(), &["configure", ""]);
        assert!(ok, "{}: {printed}", file.path);
        assert!(!placed.exists(), "{} is still there", file.path);
        assert!(placed.parent().expect("a directory").is_dir());
        assert_eq!(calls, calls_with(&[]), "{}", file.path);
        assert_eq!(lines(&printed), [removed(file.path)]);
    }
    let host = host("takeover-known-all");
    for file in HAND_FILES {
        place(&host, file.path, known(file).as_bytes());
    }
    place(&host, "/etc/systemd/system/other.service", b"[Unit]\n");
    let (ok, calls, printed) = host.run_output(&postinst(), &["configure", "0.4.0"]);
    assert!(ok, "{printed}");
    assert_eq!(calls, calls_with(&["/etc/systemd/system/other.service"]));
    let expected: Vec<String> = HAND_FILES.iter().map(|f| removed(f.path)).collect();
    assert_eq!(lines(&printed), expected);
}

#[test]
fn each_known_text_is_the_bytes_the_hand_placed_file_held() {
    // Catches: a known text edited by a byte (a stray space, a lost backslash of an escaped unit
    // name, a line rewrapped), which would leave every such file in place on every host.
    let digests: Vec<(&str, String)> = HAND_FILES
        .iter()
        .map(|f| (f.path, Sha256::of(known(f).as_bytes()).to_string()))
        .collect();
    assert_eq!(
        digests,
        [
            (
                "/etc/systemd/system/system-tierstore.slice.d/storage-reservation.conf",
                "56c1cf73708ee30fffcff062d4f9cef8a4e6dd9164674ded48357641d79cec71".to_owned()
            ),
            (
                "/etc/systemd/system/tierstore-cache-dio.service",
                "506aa76f48555a776dc1fb3278b4a2eed125dd0eff3f709b3d9357e05dd772b7".to_owned()
            ),
            (
                "/etc/systemd/system/tierstore-guard.service",
                "8c59d18d8dc323bafb4fe9a1684784052373a46a2ebf9f68fbdd159a88468a0c".to_owned()
            ),
            (
                "/etc/systemd/system/tierstore@.service.d/10-guard.conf",
                "612864c26181799468854a4651d01016b3a8e0b1a7e29315e47dfc196df1cd1d".to_owned()
            ),
            (
                "/etc/systemd/system/tierstore@.service.d/20-cache-mount.conf",
                "34f0c74dbaaadd4d4b5288c37b19ce8337b9b4aa877976ce3cd0f510c17861b6".to_owned()
            ),
        ]
    );
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "the Debian postinst runs on Linux alone, with its tools (sha256sum, cmp); another system's tools are not the ones it runs with"
)]
fn a_file_one_byte_off_its_known_text_is_left_its_digest_named_and_the_install_succeeds() {
    // Catches: a comparison of less than every byte (a prefix, the lines without their ends, the
    // file without its last newline, which `$(cat)` would drop), a file of other bytes removed,
    // edited or replaced, a log line without the digest or with another file's, and a postinst
    // that fails the install over a file it leaves.
    for (n, file) in HAND_FILES.iter().enumerate() {
        let text = known(file).into_bytes();
        let middle = text.len() / 2;
        let mut changed = text.clone();
        changed[middle] = if changed[middle] == b'x' { b'y' } else { b'x' };
        let mut longer = text.clone();
        longer.push(b'\n');
        let shorter = text[..text.len() - 1].to_vec();
        let mut prefixed = b"#".to_vec();
        prefixed.extend_from_slice(&text);
        for (m, other) in [changed, longer, shorter, prefixed, Vec::new()]
            .into_iter()
            .enumerate()
        {
            let host = host(&format!("takeover-other-{n}-{m}"));
            let placed = place(&host, file.path, &other);
            let (ok, calls, printed) = host.run_output(&postinst(), &["configure", ""]);
            assert!(ok, "{} {m}: {printed}", file.path);
            assert_eq!(
                std::fs::read(&placed).expect("left"),
                other,
                "{} {m}",
                file.path
            );
            assert_eq!(calls, calls_with(&[file.path]), "{} {m}", file.path);
            assert_eq!(lines(&printed), [left_other(file.path, &other)]);
        }
    }
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "the Debian postinst runs on Linux alone, with its tools (sha256sum, cmp); another system's tools are not the ones it runs with"
)]
fn a_guard_unit_with_the_hosts_own_nft_path_and_table_is_removed() {
    // Catches: a guard unit compared with the default values only (a host whose nft is elsewhere,
    // or whose guard's table has another name or family, would keep its file), and values taken
    // from the wrong place in the line.
    let path = "/etc/systemd/system/tierstore-guard.service";
    for (n, (nft, family, table)) in [
        ("/usr/sbin/nft", "inet", "tierstore_guard"),
        ("/usr/local/sbin/nft", "inet", "tierstore_guard"),
        ("/sbin/nft", "ip", "guard"),
        ("/opt/nft-1.0.9/bin/nft", "ip6", "_guard2"),
        ("/usr/sbin/nft", "inet", "Guard_Of_The_Node"),
    ]
    .into_iter()
    .enumerate()
    {
        let host = host(&format!("takeover-guard-{n}"));
        let placed = place(&host, path, guard_unit_text(nft, family, table).as_bytes());
        let (ok, calls, printed) = host.run_output(&postinst(), &["configure", ""]);
        assert!(ok, "{nft} {family} {table}: {printed}");
        assert!(!placed.exists(), "{nft} {family} {table}");
        assert_eq!(calls, calls_with(&[]));
        assert_eq!(lines(&printed), [removed(path)]);
    }
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "the Debian postinst runs on Linux alone, with its tools (sha256sum, cmp); another system's tools are not the ones it runs with"
)]
fn a_guard_unit_with_an_extra_line_or_values_out_of_form_is_left_with_its_digest() {
    // Catches: a guard unit judged on its ExecStart= and ExecStop= lines alone (an extra line,
    // or another line changed, would be removed with the host's own setting in it), an ExecStop=
    // line that is malformed (no leading `-`, no table, another family, a name with a space or
    // a character nft does not take, another nft than ExecStart='s), an nft that is not an
    // absolute path, and a second ExecStart= line.
    let path = "/etc/systemd/system/tierstore-guard.service";
    let default = guard_unit_text(NFT, "inet", "tierstore_guard");
    let stop = "ExecStop=-/usr/sbin/nft delete table inet tierstore_guard\n";
    let start = "ExecStart=/usr/sbin/nft -f /etc/tierstore/guard.nft\n";
    let with_stop = |line: &str| default.replace(stop, line);
    let others = [
        default.replace("[Install]\n", "[Install]\nAlias=tierstore-nft.service\n"),
        default.replace(start, &format!("{start}{start}")),
        default.replace(stop, &format!("{stop}{stop}")),
        default.replace(start, ""),
        with_stop(""),
        with_stop("ExecStop=/usr/sbin/nft delete table inet tierstore_guard\n"),
        with_stop("ExecStop=-/usr/sbin/nft delete table inet\n"),
        with_stop("ExecStop=-/usr/sbin/nft delete table inet \n"),
        with_stop("ExecStop=-/usr/sbin/nft delete table bridge tierstore_guard\n"),
        with_stop("ExecStop=-/usr/sbin/nft delete table inet tierstore guard\n"),
        with_stop("ExecStop=-/usr/sbin/nft delete table inet tierstore-guard\n"),
        with_stop("ExecStop=-/usr/sbin/nft delete table inet 2guard\n"),
        with_stop("ExecStop=-/usr/local/sbin/nft delete table inet tierstore_guard\n"),
        with_stop("ExecStop=-/usr/sbin/nft flush table inet tierstore_guard\n"),
        guard_unit_text("nft", "inet", "tierstore_guard"),
        guard_unit_text("/usr/sbin/n ft", "inet", "tierstore_guard"),
        guard_unit_text("/usr/sbin/$nft", "inet", "tierstore_guard"),
        guard_unit_text("/", "inet", "tierstore_guard"),
    ];
    for (n, other) in others.iter().enumerate() {
        assert_ne!(other, &default, "{n}");
        let host = host(&format!("takeover-guard-other-{n}"));
        let placed = place(&host, path, other.as_bytes());
        let (ok, calls, printed) = host.run_output(&postinst(), &["configure", ""]);
        assert!(ok, "{n}: {printed}");
        assert_eq!(
            std::fs::read_to_string(&placed).expect("left"),
            *other,
            "{n}"
        );
        assert_eq!(calls, calls_with(&[path]), "{n}");
        assert_eq!(lines(&printed), [left_other(path, other.as_bytes())], "{n}");
    }
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "the Debian postinst runs on Linux alone, with its tools (sha256sum, cmp); another system's tools are not the ones it runs with"
)]
fn a_link_or_a_directory_at_a_path_is_left_and_named_and_nothing_at_one_is_passed_over() {
    // Catches: a link followed (a link to a file of the known text, or to the package's own unit,
    // removed as if it were the file), a directory at a path that fails the install, and a path
    // with nothing at it that is named or fails.
    for (n, file) in HAND_FILES.iter().enumerate() {
        let host = host(&format!("takeover-link-{n}"));
        let target = place(&host, "/etc/tierstore/known", known(file).as_bytes());
        let link = at(&host, file.path);
        std::fs::create_dir_all(link.parent().expect("a directory")).expect("its directory");
        std::os::unix::fs::symlink(&target, &link).expect("a link");
        let (ok, calls, printed) = host.run_output(&postinst(), &["configure", ""]);
        assert!(ok, "{printed}");
        assert!(link.symlink_metadata().expect("left").is_symlink());
        assert_eq!(
            std::fs::read(&target).expect("kept"),
            known(file).as_bytes()
        );
        assert_eq!(calls, calls_with(&[file.path]));
        assert_eq!(
            lines(&printed),
            [format!(
                "tierstore: left {} in place: it is not a regular file",
                file.path
            )]
        );

        let host = Host::new(&format!("takeover-dir-{n}"), true, true);
        std::fs::create_dir_all(host.root().join("etc/tierstore")).expect("the host's directory");
        std::fs::create_dir_all(at(&host, file.path)).expect("a directory at the path");
        let (ok, calls, printed) = host.run_output(&postinst(), &["configure", ""]);
        assert!(ok, "{printed}");
        assert!(at(&host, file.path).is_dir());
        assert_eq!(calls, [SYSUSERS_CALL, RELOAD_CALL]);
        assert_eq!(
            lines(&printed),
            [format!(
                "tierstore: left {} in place: it is not a regular file",
                file.path
            )]
        );
    }
    let host = host("takeover-none");
    let (ok, calls, printed) = host.run_output(&postinst(), &["configure", ""]);
    assert!(ok, "{printed}");
    assert_eq!(calls, calls_with(&[]));
    assert_eq!(printed, "");
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "the Debian postinst runs on Linux alone, with its tools (sha256sum, cmp); another system's tools are not the ones it runs with"
)]
fn a_file_that_cannot_be_removed_is_left_and_named_and_the_install_succeeds() {
    // Catches: a postinst that fails the install when the removal of a file of the known text
    // fails (`set -e` on the rm), and one that says it removed a file that is still there.
    let host = host("takeover-rm-fails");
    host.stub("rm", "#!/bin/sh\nexit 1\n");
    for file in HAND_FILES {
        place(&host, file.path, known(file).as_bytes());
    }
    let (ok, calls, printed) = host.run_output(&postinst(), &["configure", ""]);
    assert!(ok, "{printed}");
    let paths: Vec<&str> = HAND_FILES.iter().map(|f| f.path).collect();
    assert_eq!(calls, calls_with(&paths));
    let expected: Vec<String> = HAND_FILES
        .iter()
        .map(|f| {
            format!(
                "tierstore: left {} in place: it could not be removed",
                f.path
            )
        })
        .collect();
    assert_eq!(lines(&printed), expected);
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "the Debian postinst runs on Linux alone, with its tools (sha256sum, cmp); another system's tools are not the ones it runs with"
)]
fn a_second_run_changes_nothing() {
    // Catches: a second configure (a reinstall, a forced install) that removes, edits or adds a
    // file the first one left, or fails because the first one removed what it looks for.
    let host = host("takeover-twice");
    for (n, file) in HAND_FILES.iter().enumerate() {
        let mut text = known(file);
        if n % 2 == 1 {
            text.push('\n');
        }
        place(&host, file.path, text.as_bytes());
    }
    let (ok, _, first) = host.run_output(&postinst(), &["configure", ""]);
    assert!(ok, "{first}");
    let after_first = tree(&host.root());
    let (ok, calls, second) = host.run_output(&postinst(), &["configure", "0.4.0"]);
    assert!(ok, "{second}");
    assert_eq!(tree(&host.root()), after_first);
    let left: Vec<&str> = HAND_FILES
        .iter()
        .enumerate()
        .filter(|(n, _)| n % 2 == 1)
        .map(|(_, f)| f.path)
        .collect();
    assert_eq!(calls, calls_with(&left));
    let expected: Vec<String> = left
        .iter()
        .map(|p| left_other(p, &std::fs::read(at(&host, p)).expect("left")))
        .collect();
    assert_eq!(lines(&second), expected);
    let first_left: Vec<&str> = lines(&first)
        .into_iter()
        .filter(|l| l.contains(" left "))
        .collect();
    assert_eq!(first_left, lines(&second));
}

#[test]
#[cfg_attr(
    not(target_os = "linux"),
    ignore = "the Debian postinst runs on Linux alone, with its tools (sha256sum, cmp); another system's tools are not the ones it runs with"
)]
fn no_file_is_removed_but_on_configure_and_a_host_without_systemd_has_them_removed() {
    // Catches: a removal on the unwinding of a failed upgrade or removal (dpkg asks the postinst
    // then to put back what was there), and a removal that waits for a running systemd (a host
    // installed in a chroot would keep the files until a second install).
    let host = host("takeover-abort");
    for file in HAND_FILES {
        place(&host, file.path, known(file).as_bytes());
    }
    let before = tree(&host.root());
    for action in [
        "abort-upgrade",
        "abort-remove",
        "abort-deconfigure",
        "triggered",
    ] {
        let (ok, calls, printed) = host.run_output(&postinst(), &[action, "0.4.0"]);
        assert!(ok, "{action}");
        assert!(calls.is_empty(), "{action}: {calls:?}");
        assert_eq!(printed, "", "{action}");
        assert_eq!(tree(&host.root()), before, "{action}");
    }
    let host = Host::new("takeover-no-systemd", false, true);
    std::fs::create_dir_all(host.root().join("etc/tierstore")).expect("the host's directory");
    for file in HAND_FILES {
        place(&host, file.path, known(file).as_bytes());
    }
    let (ok, calls, printed) = host.run_output(&postinst(), &["configure", ""]);
    assert!(ok, "{printed}");
    assert_eq!(calls, [SYSUSERS_CALL]);
    for file in HAND_FILES {
        assert!(!at(&host, file.path).exists(), "{}", file.path);
    }
}

#[test]
fn the_table_is_sorted_and_each_entry_fits_its_place_in_the_script() {
    // Catches: two entries for one path, a path that the script's single quotes would break, a
    // known text without its last newline or with a line that ends its here-document early, a
    // guard text with a character the unquoted here-document would expand, and the removals
    // put after the reload.
    let paths: Vec<&str> = HAND_FILES.iter().map(|f| f.path).collect();
    let mut sorted = paths.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(paths, sorted);
    for file in HAND_FILES {
        assert!(
            file.path.starts_with("/etc/systemd/system/"),
            "{}",
            file.path
        );
        assert!(
            file.path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._@-".contains(&b)),
            "{}",
            file.path
        );
        let text = known(file);
        assert!(text.ends_with('\n'), "{}", file.path);
        assert!(text.lines().all(|l| l != DELIMITER), "{}", file.path);
    }
    let guard = guard_unit_text("NFT", "FAMILY", "TABLE");
    assert!(!guard.contains(['\\', '`', '$']), "{guard}");
    assert!(guard.lines().all(|l| l != "TIERSTORE_GUARD"));
    assert!(!HAND_FILES.iter().any(|f| f.path.ends_with(".mount")));
    let script = postinst();
    let reload = script.find("systemctl daemon-reload").expect("the reload");
    let configure = script.find("if [ \"$1\" = configure ]").expect("configure");
    for file in HAND_FILES {
        let call = script.find(&format!("'{}'", file.path)).expect("a call");
        assert!(configure < call && call < reload, "{}", file.path);
    }
}
