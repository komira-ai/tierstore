use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::*;
use crate::release::deb::file_name;
use crate::release::glibc::tests::elf;
use crate::testdir::TestDir;

const NOTICE: &[u8] = b"THIRD-PARTY LICENSES\n";

/// An empty directory of its own for one test, removed when it drops.
fn scratch(name: &str) -> TestDir {
    let beside = std::env::current_exe().expect("test binary");
    let deps = beside.parent().expect("deps");
    TestDir::under(deps.join("xtask-deb-runnable-unit"), name)
}

/// The file `name` of `dir` holding `bytes`, with `mode`, its directories made.
fn put(dir: &Path, name: &str, mode: u32, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the directories");
    std::fs::write(&path, bytes).expect("write the file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("the mode");
    path
}

/// A program's directory as `mojo_binary` makes it: the binary and, in `lib/`, a runtime library
/// that needs glibc 2.35, one that needs 2.17 and is not executable, and one that is no ELF file.
fn program_dir(dir: &Path) -> PathBuf {
    let run = dir.join("tierstore.runnable");
    let libc = "libc.so.6";
    put(
        &run,
        "tierstore",
        0o755,
        &elf(&[(libc, &["GLIBC_2.2.5", "GLIBC_2.34"])]),
    );
    put(
        &run,
        "lib/libKGENCompilerRTShared.so",
        0o755,
        &elf(&[(libc, &["GLIBC_2.35"])]),
    );
    put(
        &run,
        "lib/libgcc_s.so.1",
        0o644,
        &elf(&[(libc, &["GLIBC_2.14", "GLIBC_2.17"])]),
    );
    put(&run, "lib/README", 0o644, b"not an ELF file\n");
    run
}

/// One entry of a tar: its path, kind, mode, the target of a link, and content.
#[derive(Debug)]
struct Item {
    path: String,
    kind: tar::EntryType,
    mode: u32,
    link: Option<String>,
    content: Vec<u8>,
}

/// The members of the `ar` archive `bytes`, by name.
fn member(bytes: &[u8], name: &str) -> Vec<u8> {
    let mut at = 8;
    while at < bytes.len() {
        let header = &bytes[at..at + 60];
        let len: usize = String::from_utf8_lossy(&header[48..58])
            .trim_end()
            .parse()
            .expect("a length");
        if String::from_utf8_lossy(&header[..16]).trim_end() == name {
            return bytes[at + 60..at + 60 + len].to_vec();
        }
        at += 60 + len + len % 2;
    }
    panic!("no member {name}");
}

/// The entries of the gzip-compressed tar `tgz`.
fn items(tgz: &[u8]) -> Vec<Item> {
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(tgz)
        .read_to_end(&mut tar)
        .expect("gzip");
    let mut archive = tar::Archive::new(&tar[..]);
    let mut out = Vec::new();
    for entry in archive.entries().expect("a tar") {
        let mut entry = entry.expect("an entry");
        let h = entry.header().clone();
        let mut content = Vec::new();
        entry.read_to_end(&mut content).expect("content");
        out.push(Item {
            path: String::from_utf8_lossy(&entry.path_bytes()).into_owned(),
            kind: h.entry_type(),
            mode: h.mode().expect("a mode"),
            link: h
                .link_name()
                .expect("a link name")
                .map(|l| l.to_string_lossy().into_owned()),
            content,
        });
    }
    out
}

/// The text of the member `name` of the control tar of `package`.
fn control_file(package: &[u8], name: &str) -> String {
    let items = items(&member(package, "control.tar.gz"));
    let item = items
        .iter()
        .find(|i| i.path == format!("./{name}"))
        .expect("the file");
    String::from_utf8(item.content.clone()).expect("text")
}

#[test]
fn the_package_holds_the_whole_directory_the_release_files_and_two_links_to_the_program() {
    // Catches: a package that carries the binary without its lib/ (it cannot start: its run
    // path is $ORIGIN/lib), one that drops a file of lib/ or the mode it has, one that keeps a
    // binary file at the path the units run, and one whose units or documents differ from the
    // release's.
    let dir = scratch("contents");
    let run = program_dir(&dir);
    let (package, links) = contents(&run, NOTICE).expect("the contents");
    let listed: Vec<(&str, u32)> = package.iter().map(|(p, m, _)| (p.as_str(), *m)).collect();
    assert_eq!(
        listed,
        [
            ("usr/lib/tierstore/lib/README", 0o644),
            ("usr/lib/tierstore/lib/libKGENCompilerRTShared.so", 0o755),
            ("usr/lib/tierstore/lib/libgcc_s.so.1", 0o644),
            ("usr/lib/tierstore/tierstore", 0o755),
            (
                "usr/lib/systemd/system/system-tierstore.slice.d/10-resources.conf",
                0o644
            ),
            ("usr/lib/systemd/system/tierstore@.service", 0o644),
            ("usr/lib/systemd/system/tierstore-guard.service", 0o644),
            (
                "usr/lib/systemd/system/tierstore-cache-volume.service",
                0o644
            ),
            ("usr/lib/sysusers.d/tierstore.conf", 0o644),
            ("usr/share/doc/tierstore/examples/config.toml", 0o644),
            ("usr/share/doc/tierstore/copyright", 0o644),
            ("usr/share/doc/tierstore/THIRD-PARTY-LICENSES.txt", 0o644),
        ]
    );
    let program = std::fs::read(run.join("tierstore")).expect("the binary");
    assert_eq!(package[3].2, program);
    let release = files(b"", NOTICE);
    for (path, mode, content) in release.iter().filter(|(p, _, _)| p != BINARY_PATH) {
        assert!(
            package.contains(&(path.clone(), *mode, content.clone())),
            "{path}"
        );
    }
    assert_eq!(
        links,
        [
            (
                "usr/libexec/tierstore/tierstore".to_owned(),
                "../../../usr/lib/tierstore/tierstore".to_owned()
            ),
            (
                "usr/bin/tierstore".to_owned(),
                "../../usr/lib/tierstore/tierstore".to_owned()
            ),
        ]
    );
}

#[test]
fn each_link_leads_to_the_program_from_where_it_is() {
    // Catches: a link whose target counts its directories wrong, which points at nothing once the
    // package is unpacked (the units' ExecStart and `tierstore` on the PATH then do not start).
    let dir = scratch("links");
    let root = dir.join("root");
    let run = program_dir(&dir);
    let (package, links) = contents(&run, NOTICE).expect("the contents");
    for (path, _, content) in &package {
        put(&root, path, 0o644, content);
    }
    for (link, target) in &links {
        let at = root.join(link);
        std::fs::create_dir_all(at.parent().expect("a parent")).expect("the directories");
        std::os::unix::fs::symlink(target, &at).expect("the link");
        assert_eq!(
            std::fs::canonicalize(&at).expect("a link that resolves"),
            std::fs::canonicalize(root.join("usr/lib/tierstore/tierstore")).expect("the program"),
            "{link} -> {target}"
        );
    }
    assert_eq!(target("a", "b/c"), "b/c");
    assert_eq!(target("a/b/c", "d"), "../../d");
}

#[test]
fn the_verb_writes_a_package_whose_links_are_links_and_whose_sums_count_the_files_alone() {
    // Catches: a link written as an empty file (the program would not start), a link in
    // md5sums (dpkg lists the files alone), a package that depends on an older glibc than its
    // runtime libraries need, and a verb that writes no sums line.
    let dir = scratch("verb");
    let run = program_dir(&dir);
    let notice = put(&dir, "notice", 0o644, NOTICE);
    let out = dir.join("dist");
    let printed = deb_runnable(&run, "0.4.0", Platform::LinuxX86_64, &notice, &out).expect("deb");
    let bytes = std::fs::read(out.join(file_name("0.4.0", "amd64"))).expect("the package");
    let digest = crate::fetch::Sha256::of(&bytes);
    assert_eq!(
        printed,
        [format!(
            "tierstore_0.4.0_amd64.deb: sha256 {digest}, {} bytes",
            bytes.len()
        )]
    );
    assert_eq!(
        std::fs::read_to_string(out.join("SHA256SUMS.linux-x86_64")).expect("sums"),
        format!("{digest}  tierstore_0.4.0_amd64.deb\n")
    );
    let data = items(&member(&bytes, "data.tar.gz"));
    let find = |path: &str| data.iter().find(|i| i.path == path).expect(path);
    for (path, target) in [
        (
            "./usr/libexec/tierstore/tierstore",
            "../../../usr/lib/tierstore/tierstore",
        ),
        ("./usr/bin/tierstore", "../../usr/lib/tierstore/tierstore"),
    ] {
        let link = find(path);
        assert_eq!(link.kind, tar::EntryType::Symlink, "{path}");
        assert_eq!(link.link.as_deref(), Some(target));
        assert_eq!((link.mode, link.content.len()), (0o777, 0));
    }
    let program = find("./usr/lib/tierstore/tierstore");
    assert_eq!(
        (program.kind, program.mode),
        (tar::EntryType::Regular, 0o755)
    );
    assert_eq!(find("./usr/bin/").kind, tar::EntryType::Directory);
    let paths: Vec<&str> = data.iter().map(|i| i.path.trim_end_matches('/')).collect();
    let mut sorted = paths.clone();
    sorted.sort_unstable();
    assert_eq!(paths, sorted);
    let sums = control_file(&bytes, "md5sums");
    assert!(
        sums.contains("  usr/lib/tierstore/lib/libgcc_s.so.1\n"),
        "{sums}"
    );
    assert!(
        !sums.contains("usr/bin/tierstore") && !sums.contains(BINARY_PATH),
        "{sums}"
    );
    assert_eq!(sums.lines().count(), 12);
    let control = control_file(&bytes, "control");
    assert!(
        control.contains("\nDepends: systemd, libc6 (>= 2.35)\n"),
        "{control}"
    );
    assert!(control.starts_with("Package: tierstore\n"), "{control}");
    let again = dir.join("again");
    deb_runnable(&run, "0.4.0", Platform::LinuxX86_64, &notice, &again).expect("deb");
    assert_eq!(
        std::fs::read(again.join(file_name("0.4.0", "amd64"))).expect("again"),
        bytes
    );
}

#[test]
fn the_glibc_of_the_package_is_the_highest_any_elf_file_needs_and_never_below_the_floor() {
    // Catches: a package that declares the Rust release's glibc for runtime libraries that need
    // a newer one (apt would install it where it cannot start), a floor read from the last file
    // rather than the highest, versions compared as text (2.9 above 2.28), and a file that is
    // not an ELF file read as one.
    let file = |path: &str, bytes: Vec<u8>| (path.to_owned(), 0o755, bytes);
    let libc = "libc.so.6";
    assert_eq!(glibc_floor(&[]).expect("none"), "2.28");
    assert_eq!(
        glibc_floor(&[file("a", b"text".to_vec())]).expect("text"),
        "2.28"
    );
    assert_eq!(
        glibc_floor(&[file("a", elf(&[(libc, &["GLIBC_2.9", "GLIBC_2.17"])]))]).expect("old"),
        "2.28"
    );
    let both = [
        file("a", elf(&[(libc, &["GLIBC_2.35"])])),
        file("b", elf(&[(libc, &["GLIBC_2.34", "GLIBC_2.2.5"])])),
    ];
    assert_eq!(glibc_floor(&both).expect("both"), "2.35");
    let cut = glibc_floor(&[file(
        "usr/lib/tierstore/lib/x.so",
        b"\x7fELF\x01\x01".to_vec(),
    )]);
    assert_eq!(
        cut,
        Err(Error::Failed(
            "usr/lib/tierstore/lib/x.so: not a 64-bit little-endian ELF file".to_owned()
        ))
    );
}

#[test]
fn a_directory_the_package_cannot_carry_whole_is_refused_by_name() {
    // Catches: a package built from a directory with no program, or whose program cannot be
    // run, and a directory holding a link (it would point outside the package once copied) or
    // a name dpkg cannot list, each of which would ship a package that does not start.
    let dir = scratch("refused");
    let empty = dir.join("empty");
    std::fs::create_dir_all(&empty).expect("empty");
    let none = contents(&empty, NOTICE).expect_err("no program");
    assert_eq!(
        none,
        Error::Failed(format!(
            "{} holds no executable file tierstore",
            empty.display()
        ))
    );
    let plain = dir.join("plain");
    put(&plain, "tierstore", 0o644, b"not executable");
    assert!(contents(&plain, NOTICE).is_err());
    let linked = program_dir(&dir.join("linked"));
    std::os::unix::fs::symlink("libgcc_s.so.1", linked.join("lib/libgcc_s.so")).expect("a link");
    assert_eq!(
        contents(&linked, NOTICE),
        Err(Error::Failed(format!(
            "{} is neither a file nor a directory: the program's directory holds copies",
            linked.join("lib/libgcc_s.so").display()
        )))
    );
    let odd = program_dir(&dir.join("odd"));
    std::fs::write(odd.join(OsStr::from_bytes(b"\xff.so")), b"").expect("a name");
    let error = contents(&odd, NOTICE).expect_err("a name");
    assert!(error.to_string().contains("is not a UTF-8 name"), "{error}");
    let missing = contents(&dir.join("missing"), NOTICE).expect_err("missing");
    assert!(matches!(missing, Error::Spawn { .. }), "{missing:?}");
}

#[test]
fn the_verb_refuses_what_it_cannot_package_and_writes_nothing() {
    // Catches: a version or platform the release's package refuses, an empty notice, a
    // directory with no program and a runtime library that is a cut ELF file, each taken
    // before anything is written.
    let dir = scratch("verb-refused");
    let run = program_dir(&dir);
    let notice = put(&dir, "notice", 0o644, NOTICE);
    let empty = put(&dir, "empty", 0o644, b"");
    let out = dir.join("dist");
    let verb = |dir: &Path, version: &str, platform: Platform, notice: &Path| {
        deb_runnable(dir, version, platform, notice, &out)
    };
    assert_eq!(
        verb(&run, "0.4", Platform::LinuxArm64, &notice),
        Err(Error::Usage(
            "--version \"0.4\" is not <major>.<minor>.<patch>".to_owned()
        ))
    );
    assert_eq!(
        verb(&run, "0.4.0", Platform::MacosArm64, &notice),
        Err(Error::Usage(
            "--platform macos-arm64: only the Linux platforms have a Debian package".to_owned()
        ))
    );
    assert_eq!(
        verb(&run, "0.4.0", Platform::LinuxArm64, &empty),
        Err(Error::Failed("the licence notice is empty".to_owned()))
    );
    assert!(verb(&dir.join("none"), "0.4.0", Platform::LinuxArm64, &notice).is_err());
    let cut = program_dir(&dir.join("cut"));
    put(&cut, "lib/libcut.so", 0o755, b"\x7fELF");
    let error = verb(&cut, "0.4.0", Platform::LinuxArm64, &notice).expect_err("a cut file");
    assert!(
        error
            .to_string()
            .starts_with("usr/lib/tierstore/lib/libcut.so: "),
        "{error}"
    );
    let long = vec![("a".repeat(101), "b".to_owned())];
    let too_long = build_with(
        "0.4.0",
        "arm64",
        &[],
        &[("l".to_owned(), "t".repeat(101))],
        "2.28",
    );
    assert_eq!(
        too_long,
        Err(Error::Failed(format!(
            "{:?} is longer than the 100 bytes of the target of a tar link",
            "t".repeat(101)
        )))
    );
    assert!(build_with("0.4.0", "arm64", &[], &long, "2.28").is_err());
    assert!(!out.exists());
}
