use super::*;
use crate::testdir::TestDir;

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const REPO: &str = "example/tierstore";
const TIERSTORE_BYTES: &[u8] = b"the tierstore tarball";
const CHECK_BYTES: &[u8] = b"the Mac check tarball, a little longer";
const DEB_BYTES: &[u8] = b"the Debian package for x86_64";

fn scratch(name: &str) -> TestDir {
    let beside = std::env::current_exe().expect("test binary");
    let deps = beside.parent().expect("deps");
    TestDir::under(deps.join("xtask-mac-check-args-unit"), name)
}

fn tierstore_name() -> String {
    format!("tierstore-{COMMIT}-macos-arm64.tar.gz")
}

fn check_name() -> String {
    format!("tierstore-mac-check-{COMMIT}-macos-arm64.tar.gz")
}

/// The release's Debian package for x86_64, of the tag `v0.4.0`.
const DEB_NAME: &str = "tierstore_0.4.0_amd64.deb";

/// `dist` holding the three files and a `SHA256SUMS` that lists them.
fn dist(dir: &Path) {
    std::fs::write(dir.join(tierstore_name()), TIERSTORE_BYTES).expect("tierstore");
    std::fs::write(dir.join(check_name()), CHECK_BYTES).expect("check");
    std::fs::write(dir.join(DEB_NAME), DEB_BYTES).expect("deb");
    let sums = format!(
        "{}  {}\n{}  {}\n{}  {DEB_NAME}\n",
        Sha256::of(TIERSTORE_BYTES),
        tierstore_name(),
        Sha256::of(CHECK_BYTES),
        check_name(),
        Sha256::of(DEB_BYTES),
    );
    std::fs::write(dir.join(SUMS), sums).expect("sums");
}

fn args(dir: &Path) -> Args {
    Args {
        check: Check::Mac,
        dist: dir.to_owned(),
        repository: REPO.to_owned(),
        tag: "v0.4.0".to_owned(),
        commit: COMMIT.to_owned(),
        macos_properties: "OSFamily=darwin,arch=arm64".to_owned(),
        loopback_properties: "loopback=true".to_owned(),
        mount_properties: "mount=true,pool=mac".to_owned(),
        output: dir.join("output.txt"),
    }
}

fn usage(args: &Args) -> String {
    match mac_check_args(args) {
        Err(Error::Usage(said)) => said,
        other => panic!("expected a usage error, got {other:?}"),
    }
}

fn failed(args: &Args) -> String {
    match mac_check_args(args) {
        Err(e @ (Error::Failed(_) | Error::Spawn { .. })) => e.to_string(),
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn the_good_input_gives_the_one_args_line_for_the_test_target() {
    // Asserts the exact line: the target, the URL, digest and size of each of the two files
    // as the published release has them, and the three property sets, in that order; that it
    // is printed and appended to the output file, after what the file held.
    let dir = scratch("good");
    dist(&dir);
    let a = args(&dir);
    std::fs::write(&a.output, "earlier=1\n").expect("output");
    let url = format!("https://github.com/{REPO}/releases/download/v0.4.0");
    let want = format!(
        "args=test //crates/tierstore-blackbox:released_macos_arm64 \
         -c blackbox.tierstore_macos_url={url}/{} \
         -c blackbox.tierstore_macos_sha256={} \
         -c blackbox.tierstore_macos_size={} \
         -c blackbox.tierstore_mac_check_macos_url={url}/{} \
         -c blackbox.tierstore_mac_check_macos_sha256={} \
         -c blackbox.tierstore_mac_check_macos_size={} \
         -c buildrules_re.macos_aarch64_properties=OSFamily=darwin,arch=arm64 \
         -c buildrules_re.macos_loopback_properties=loopback=true \
         -c buildrules_re.macos_mount_properties=mount=true,pool=mac",
        tierstore_name(),
        Sha256::of(TIERSTORE_BYTES),
        TIERSTORE_BYTES.len(),
        check_name(),
        Sha256::of(CHECK_BYTES),
        CHECK_BYTES.len(),
    );
    assert_eq!(mac_check_args(&a), Ok(vec![want.clone()]));
    assert_eq!(
        std::fs::read_to_string(&a.output).expect("output"),
        format!("earlier=1\n{want}\n")
    );
}

#[test]
fn the_examples_check_gives_both_targets_the_debian_package_and_no_mount_properties() {
    // Asserts the exact line of `--check examples`: the Linux and the Mac target of the examples,
    // the release's Debian package for x86_64, the macOS tarball and the Mac check's tarball by
    // URL, digest and size, then the Macs' worker and loopback properties and no mount
    // properties; and that an empty `--mount-properties`, which it does not read, is no refusal.
    let dir = scratch("examples");
    dist(&dir);
    let a = Args {
        check: Check::Examples,
        mount_properties: String::new(),
        ..args(&dir)
    };
    let url = format!("https://github.com/{REPO}/releases/download/v0.4.0");
    let want = format!(
        "args=test //crates/tierstore-blackbox:examples_linux_x86_64 \
         //crates/tierstore-blackbox:examples_macos_arm64 \
         -c blackbox.tierstore_deb_url={url}/{DEB_NAME} \
         -c blackbox.tierstore_deb_sha256={} \
         -c blackbox.tierstore_deb_size={} \
         -c blackbox.tierstore_macos_url={url}/{} \
         -c blackbox.tierstore_macos_sha256={} \
         -c blackbox.tierstore_macos_size={} \
         -c blackbox.tierstore_mac_check_macos_url={url}/{} \
         -c blackbox.tierstore_mac_check_macos_sha256={} \
         -c blackbox.tierstore_mac_check_macos_size={} \
         -c buildrules_re.macos_aarch64_properties=OSFamily=darwin,arch=arm64 \
         -c buildrules_re.macos_loopback_properties=loopback=true",
        Sha256::of(DEB_BYTES),
        DEB_BYTES.len(),
        tierstore_name(),
        Sha256::of(TIERSTORE_BYTES),
        TIERSTORE_BYTES.len(),
        check_name(),
        Sha256::of(CHECK_BYTES),
        CHECK_BYTES.len(),
    );
    assert_eq!(mac_check_args(&a), Ok(vec![want.clone()]));
    assert_eq!(
        std::fs::read_to_string(&a.output).expect("output"),
        format!("{want}\n")
    );
}

#[test]
fn the_examples_check_refuses_a_missing_debian_package_and_empty_properties_it_reads() {
    // Asserts that `--check examples` refuses its Debian package missing from `dist` and
    // unlisted in `SHA256SUMS`, which the Mac check does not read, and an empty worker or
    // loopback property set, naming the flag.
    let dir = scratch("examples-refused");
    dist(&dir);
    let examples = || Args {
        check: Check::Examples,
        ..args(&dir)
    };
    for (flag, a) in [
        (
            "--macos-properties",
            Args {
                macos_properties: String::new(),
                ..examples()
            },
        ),
        (
            "--loopback-properties",
            Args {
                loopback_properties: String::new(),
                ..examples()
            },
        ),
    ] {
        assert_eq!(usage(&a), format!("{flag} is empty"));
    }
    let sums = dir.join(SUMS);
    let whole = std::fs::read_to_string(&sums).expect("sums");
    let without: String = whole
        .lines()
        .filter(|l| !l.ends_with(DEB_NAME))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(&sums, without).expect("sums");
    assert!(mac_check_args(&args(&dir)).is_ok());
    assert_eq!(
        failed(&examples()),
        format!("SHA256SUMS does not list {DEB_NAME}")
    );
    std::fs::remove_file(dir.join(DEB_NAME)).expect("rm");
    let path = dir.join(DEB_NAME);
    assert!(failed(&examples()).starts_with(&format!("read {}: ", path.display())));
}

#[test]
fn a_wrong_tag_commit_or_repository_is_refused_with_its_flag_named() {
    // Asserts each refusal's exact message, and that nothing is appended to the output.
    let dir = scratch("flags");
    dist(&dir);
    for tag in ["0.4.0", "v0.4", "v01.2.3", "v1.2.3 ", ""] {
        let a = Args {
            tag: tag.to_owned(),
            ..args(&dir)
        };
        assert_eq!(
            usage(&a),
            format!("--tag {tag:?} is not v<major>.<minor>.<patch>")
        );
    }
    let a = Args {
        commit: COMMIT[..12].to_owned(),
        ..args(&dir)
    };
    assert_eq!(
        usage(&a),
        "--commit \"0123456789ab\" is not a full commit SHA (40 lowercase hex digits)"
    );
    for repository in [
        "tierstore",
        "a/b/c",
        "/repo",
        "owner/",
        "ow ner/repo",
        "o/r?x",
    ] {
        let a = Args {
            repository: repository.to_owned(),
            ..args(&dir)
        };
        assert_eq!(
            usage(&a),
            format!("--repository {repository:?} is not <owner>/<repo>")
        );
    }
    assert!(!dir.join("output.txt").exists());
}

#[test]
fn an_empty_property_set_is_refused_naming_its_flag() {
    // Asserts that each of the three property flags, left empty (the repository variable
    // unset), is refused with the flag named, the first one that is empty being the one named.
    let dir = scratch("empty");
    dist(&dir);
    let a = Args {
        macos_properties: String::new(),
        ..args(&dir)
    };
    assert_eq!(usage(&a), "--macos-properties is empty");
    let a = Args {
        loopback_properties: String::new(),
        ..args(&dir)
    };
    assert_eq!(usage(&a), "--loopback-properties is empty");
    let a = Args {
        mount_properties: String::new(),
        ..args(&dir)
    };
    assert_eq!(usage(&a), "--mount-properties is empty");
    let a = Args {
        macos_properties: String::new(),
        mount_properties: String::new(),
        ..args(&dir)
    };
    assert_eq!(usage(&a), "--macos-properties is empty");
    assert!(!dir.join("output.txt").exists());
}

#[test]
fn a_property_set_the_actions_splitting_or_the_shell_would_change_is_refused() {
    // Asserts the refusal, with the flag and the value, of whitespace (a space, a tab, a
    // newline), `$`, each quote character and a backslash.
    let dir = scratch("unsafe");
    dist(&dir);
    for value in [
        "a=b c=d", "a=b\tc=d", "a=b\nc=d", "a=$HOME", "a=\"b\"", "a='b'", "a=`b`", "a=b\\c",
    ] {
        let a = Args {
            loopback_properties: value.to_owned(),
            ..args(&dir)
        };
        assert_eq!(
            usage(&a),
            format!(
                "--loopback-properties {value:?} holds whitespace, `$`, a quote or a backslash"
            )
        );
    }
}

#[test]
fn a_property_that_is_not_key_equals_value_is_refused_with_the_pair_named() {
    // Asserts the refusal of a pair with no `=`, an empty key, an empty value, and an empty
    // pair (a trailing or doubled comma), each naming the flag, the set and the pair.
    let dir = scratch("pairs");
    dist(&dir);
    for (value, pair) in [
        ("a=b,c", "c"),
        ("=b", "=b"),
        ("a=", "a="),
        ("a=b,", ""),
        ("a=b,,c=d", ""),
    ] {
        let a = Args {
            mount_properties: value.to_owned(),
            ..args(&dir)
        };
        assert_eq!(
            usage(&a),
            format!("--mount-properties {value:?}: {pair:?} is not key=value")
        );
    }
}

#[test]
fn a_missing_unlisted_or_changed_file_is_refused_by_name() {
    // Asserts that each file of the two is refused when it is not in `dist`, when `SHA256SUMS`
    // does not list it, and when its bytes differ from the listed digest; and that a missing
    // or empty `SHA256SUMS` is refused.
    let dir = scratch("files");
    dist(&dir);
    let a = args(&dir);
    for name in [tierstore_name(), check_name()] {
        let path = dir.join(&name);
        let kept = std::fs::read(&path).expect("read");
        std::fs::remove_file(&path).expect("rm");
        assert!(
            failed(&a).starts_with(&format!("read {}: ", path.display())),
            "{name} missing"
        );
        std::fs::write(&path, b"other bytes").expect("write");
        assert_eq!(
            failed(&a),
            format!(
                "{name}: its SHA-256 is {}, not the {} that SHA256SUMS lists",
                Sha256::of(b"other bytes"),
                Sha256::of(&kept)
            )
        );
        std::fs::write(&path, kept).expect("restore");
    }
    assert!(mac_check_args(&a).is_ok());

    let sums = dir.join(SUMS);
    let whole = std::fs::read_to_string(&sums).expect("sums");
    for name in [tierstore_name(), check_name()] {
        let without: String = whole
            .lines()
            .filter(|l| !l.ends_with(&name))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&sums, without).expect("sums");
        assert_eq!(failed(&a), format!("SHA256SUMS does not list {name}"));
    }
    std::fs::write(&sums, "").expect("sums");
    assert_eq!(failed(&a), format!("{} lists no file", sums.display()));
    std::fs::remove_file(&sums).expect("rm sums");
    assert!(
        matches!(mac_check_args(&a), Err(Error::Spawn { what, .. }) if what == format!("read {}", sums.display()))
    );
}

#[test]
fn an_output_file_that_cannot_be_appended_to_is_an_error() {
    // Asserts that the line is not lost silently: an output path below a file is an error.
    let dir = scratch("output");
    dist(&dir);
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, b"").expect("file");
    let a = Args {
        output: blocker.join("out"),
        ..args(&dir)
    };
    assert!(matches!(mac_check_args(&a), Err(Error::Spawn { .. })));
}
