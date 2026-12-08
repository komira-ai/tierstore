use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use super::*;
use crate::testdir::TestDir;

const BINARY: &[u8] = b"tierstore's bytes";
const COMMIT: &str = "c0ffee0123456789c0ffee0123456789c0ffee01";

/// An empty directory of its own for one test, removed when it drops.
fn scratch(name: &str) -> TestDir {
    let beside = std::env::current_exe().expect("test binary");
    let deps = beside.parent().expect("deps");
    TestDir::under(deps.join("xtask-package-unit"), name)
}

/// `dir/bin/tierstore` holding `BINARY` and `dir/sbom.cdx.json`.
fn inputs(dir: &Path) -> (PathBuf, PathBuf) {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).expect("bin");
    let binary = bin.join("tierstore");
    std::fs::write(&binary, BINARY).expect("binary");
    let sbom = dir.join("sbom.cdx.json");
    std::fs::write(&sbom, b"{\"bomFormat\":\"CycloneDX\"}").expect("sbom");
    (binary, sbom)
}

fn gunzip(tgz: &[u8]) -> Vec<u8> {
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(tgz)
        .read_to_end(&mut tar)
        .expect("gunzip");
    tar
}

fn gzip(tar: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), Compression::fast());
    e.write_all(tar).expect("gzip");
    e.finish().expect("gzip")
}

/// The header [`tarball`] writes for `name` and `BINARY`, for a test to plant a
/// defect in.
fn good_header(name: &str) -> tar::Header {
    let mut h = tar::Header::new_ustar();
    h.set_path(name).expect("path");
    h.set_entry_type(tar::EntryType::Regular);
    h.set_size(BINARY.len() as u64);
    h.set_mode(MODE);
    h.set_uid(0);
    h.set_gid(0);
    h.set_mtime(0);
    h
}

/// A gzip tar of `entries`, each a header (its checksum set here) and content.
fn tgz_of(entries: &mut [(tar::Header, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (h, data) in entries.iter_mut() {
        h.set_cksum();
        b.append(h, *data).expect("append");
    }
    gzip(&b.into_inner().expect("tar"))
}

#[test]
fn the_tarball_holds_the_binary_alone_owned_by_root_mode_0755_at_time_0() {
    // Catches: an owner or group other than 0 (an extraction as root would leave the
    // binary owned by the runner's uid), owner names written (mapped by name on the
    // node), a mode other than 0755, a time other than the epoch, a second entry, or
    // bytes other than the binary's. Read from the raw header fields.
    let tgz = tarball("tierstore", BINARY).expect("tarball");
    let tar = gunzip(&tgz);
    let mut archive = tar::Archive::new(&tar[..]);
    let mut entries = archive.entries().expect("entries");
    let mut entry = entries.next().expect("one entry").expect("entry");
    let h = entry.header().clone();
    assert_eq!(&*entry.path_bytes(), b"tierstore");
    assert_eq!(h.entry_type(), tar::EntryType::Regular);
    assert_eq!(h.as_ustar().map(|u| &u.magic[..]), Some(&b"ustar\0"[..]));
    assert_eq!(h.mode().expect("mode"), 0o755);
    assert_eq!((h.uid().expect("uid"), h.gid().expect("gid")), (0, 0));
    assert_eq!(h.mtime().expect("mtime"), 0);
    assert_eq!(
        (h.username_bytes(), h.groupname_bytes()),
        (Some(&b""[..]), Some(&b""[..]))
    );
    let mut held = Vec::new();
    entry.read_to_end(&mut held).expect("content");
    assert_eq!(held, BINARY);
    assert!(entries.next().is_none(), "a second entry");
    assert_eq!(
        check_tarball(&tgz, "tierstore", BINARY),
        Vec::<String>::new()
    );
}

/// A sink that refuses every write.
struct Full;

impl Write for Full {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("the sink is full"))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::other("the sink is full"))
    }
}

#[test]
fn a_tarball_that_cannot_be_written_to_its_sink_is_an_error_that_says_so() {
    // Asserts the error of a sink that refuses its writes: the message names the tarball and
    // the sink's own error, instead of a panic.
    let error = tarball_to(Full, "tierstore", BINARY).err();
    assert_eq!(
        error.as_deref(),
        Some("cannot write the tarball: the sink is full")
    );
}

#[test]
fn the_gzip_stream_names_no_file_and_no_time() {
    // Catches: a gzip header carrying the time it was written (so two runs of one
    // commit give different bytes and different SHA256SUMS lines) or a file name.
    // RFC 1952: bytes 4 to 7 are MTIME, bit 3 of byte 3 (FLG) is FNAME.
    let tgz = tarball("tierstore", BINARY).expect("tarball");
    assert_eq!(&tgz[..3], b"\x1f\x8b\x08");
    assert_eq!(tgz[3] & 0x08, 0, "FNAME set");
    assert_eq!(&tgz[4..8], &[0; 4], "MTIME");
}

#[test]
fn one_binary_packages_to_the_same_bytes_whenever_and_wherever_it_is_built() {
    // Catches: the binary file's own time, or the time of packaging, reaching the
    // tarball (the old script took the file's time): the two copies below differ in
    // both, and must give byte-identical tarballs and identical SHA256SUMS lines.
    let mut sums = Vec::new();
    let mut tgzs = Vec::new();
    for (n, at) in [("early", 1_800_000_000), ("late", 1_900_000_000)] {
        let dir = scratch(&format!("same-bytes-{n}"));
        let (binary, sbom) = inputs(&dir);
        let when = UNIX_EPOCH + Duration::from_secs(at);
        std::fs::File::options()
            .write(true)
            .open(&binary)
            .and_then(|f| f.set_modified(when))
            .expect("set mtime");
        let out = dir.join("dist");
        package(&binary, &sbom, Platform::LinuxX86_64, COMMIT, &out).expect("package");
        let stem = format!("tierstore-{COMMIT}-linux-x86_64");
        tgzs.push(std::fs::read(out.join(format!("{stem}.tar.gz"))).expect("tgz"));
        sums.push(std::fs::read_to_string(out.join("SHA256SUMS.linux-x86_64")).expect("sums"));
    }
    assert_eq!(tgzs[0], tgzs[1]);
    assert_eq!(sums[0], sums[1]);
}

#[test]
fn package_writes_both_assets_and_their_sums_lines() {
    // Catches: an asset under another name, the SBOM not copied byte for byte, a sums
    // line naming a path rather than a file name, a line whose digest is not the
    // file's, or a second package into the same directory overwriting the first's
    // lines instead of appending.
    let dir = scratch("writes");
    let (binary, sbom) = inputs(&dir);
    let out = dir.join("dist");
    let printed = package(&binary, &sbom, Platform::LinuxArm64, COMMIT, &out).expect("package");
    let server = dir.join("bin/tierstore-other");
    std::fs::write(&server, b"server").expect("server");
    package(&server, &sbom, Platform::LinuxArm64, COMMIT, &out).expect("package");
    let stem = format!("tierstore-{COMMIT}-linux-arm64");
    let tgz = std::fs::read(out.join(format!("{stem}.tar.gz"))).expect("tgz");
    let cdx = std::fs::read(out.join(format!("{stem}.cdx.json"))).expect("cdx");
    assert_eq!(cdx, std::fs::read(&sbom).expect("sbom"));
    let first = format!(
        "{}  {stem}.tar.gz\n{}  {stem}.cdx.json\n",
        Sha256::of(&tgz),
        Sha256::of(&cdx)
    );
    assert_eq!(
        printed,
        [format!("packaged {stem}:")]
            .into_iter()
            .chain(first.lines().map(str::to_owned))
            .collect::<Vec<_>>()
    );
    let sums = std::fs::read_to_string(out.join("SHA256SUMS.linux-arm64")).expect("sums");
    let server_stem = format!("tierstore-other-{COMMIT}-linux-arm64");
    assert!(sums.starts_with(&first), "{sums}");
    assert!(
        sums.ends_with(&format!("  {server_stem}.cdx.json\n")),
        "{sums}"
    );
    assert_eq!(sums.lines().count(), 4);
}

#[test]
fn the_system_tar_extracts_exactly_the_binary() {
    // Catches: a tarball the tar a node uses cannot read (GNU tar on Linux, bsdtar
    // on macOS), one that lists more than the binary, or one whose
    // extracted file is not the bytes given or not executable.
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("system-tar");
    let tgz_path = dir.join("a.tar.gz");
    std::fs::write(&tgz_path, tarball("tierstore", BINARY).expect("tarball")).expect("write");
    let list = std::process::Command::new("tar")
        .arg("-tzf")
        .arg(&tgz_path)
        .output()
        .expect("tar -t");
    assert!(list.status.success(), "{list:?}");
    assert_eq!(String::from_utf8_lossy(&list.stdout), "tierstore\n");
    let into = dir.join("x");
    std::fs::create_dir(&into).expect("x");
    let extract = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(&tgz_path)
        .arg("-C")
        .arg(&into)
        .status()
        .expect("tar -x");
    assert!(extract.success());
    let file = into.join("tierstore");
    assert_eq!(std::fs::read(&file).expect("extracted"), BINARY);
    let mode = std::fs::metadata(&file).expect("stat").permissions().mode();
    assert_eq!(mode & 0o111, 0o111, "{mode:o}");
    // Left here, this executable `tierstore` under target/ is passed to `llvm-cov
    // export` as an object by cargo-llvm-cov, and the coverage report fails on it.
    std::fs::remove_file(&file).expect("remove the extracted copy");
}

#[test]
fn check_tarball_names_each_defect_of_a_planted_tarball() {
    // Catches: the read-back check passing a tarball that is not the one written: each
    // row plants one defect and must be reported by exactly its line.
    let n = "tierstore";
    let p = |what: &str| format!("{n}: {what}");
    let with = |f: fn(&mut tar::Header)| {
        let mut h = good_header(n);
        f(&mut h);
        tgz_of(&mut [(h, BINARY)])
    };
    let mut renamed = good_header("tierstore-other");
    renamed.set_cksum();
    let rows: Vec<(&str, Vec<u8>, Vec<String>)> = vec![
        (
            "uid 1000",
            with(|h| h.set_uid(1000)),
            vec![p("the owner is 1000, not 0")],
        ),
        (
            "gid 20",
            with(|h| h.set_gid(20)),
            vec![p("the group is 20, not 0")],
        ),
        (
            "mode 0644",
            with(|h| h.set_mode(0o644)),
            vec![p("the mode is 644, not 755")],
        ),
        (
            "file time",
            with(|h| h.set_mtime(1_760_000_000)),
            vec![p("the time is 1760000000, not 0")],
        ),
        (
            "owner name",
            with(|h| h.set_username("runner").expect("uname")),
            vec![p("the owner name is not empty")],
        ),
        (
            "symlink",
            with(|h| h.set_entry_type(tar::EntryType::Symlink)),
            vec![p("the type is Symlink, not a regular file")],
        ),
        (
            "renamed",
            tgz_of(&mut [(renamed, BINARY)]),
            vec!["tierstore-other: the name is not \"tierstore\"".to_owned()],
        ),
        (
            "other bytes",
            tgz_of(&mut [(good_header(n), b"tierstore's BYTES")]),
            vec![p("the content is not the bytes given")],
        ),
        (
            "two entries",
            tgz_of(&mut [(good_header(n), BINARY), (good_header(n), BINARY)]),
            vec!["2 entries, not 1".to_owned()],
        ),
        (
            "empty",
            gzip(&[0; 1024]),
            vec!["0 entries, not 1".to_owned()],
        ),
        (
            "not gzip",
            b"not gzip".to_vec(),
            vec!["not a gzip stream: unexpected end of file".to_owned()],
        ),
    ];
    for (what, tgz, want) in rows {
        assert_eq!(check_tarball(&tgz, n, BINARY), want, "{what}");
    }
}

#[test]
fn check_tarball_reports_unreadable_fields_and_a_corrupt_entry() {
    // Catches: a header field that does not parse taken as 0 (an owner field holding
    // garbage would pass as root), or a corrupt second header ignored.
    let mut h = good_header("tierstore");
    {
        let raw = h.as_mut_bytes();
        // ustar: mode at 100, uid 108, gid 116 (8 bytes each), mtime 136 (12).
        for (at, len) in [(100, 8), (108, 8), (116, 8), (136, 12)] {
            raw[at..at + len].fill(b'z');
        }
    }
    let tgz = tgz_of(&mut [(h, BINARY)]);
    let p = |what: &str| format!("tierstore: {what} is unreadable, not");
    let problems = check_tarball(&tgz, "tierstore", BINARY);
    assert_eq!(problems.len(), 4, "{problems:?}");
    for (got, what) in problems
        .iter()
        .zip(["the mode", "the owner", "the group", "the time"])
    {
        assert!(got.starts_with(&p(what)), "{got}");
    }
    // A good entry, then a header block whose checksum is wrong.
    let mut good = good_header("tierstore");
    good.set_cksum();
    let mut b = tar::Builder::new(Vec::new());
    b.append(&good, BINARY).expect("append");
    let mut tar = b.into_inner().expect("tar");
    // In place of the first of the two zero blocks that end the archive.
    let end = tar.len() - 1024;
    tar[end..end + 512].fill(b'x');
    let problems = check_tarball(&gzip(&tar), "tierstore", BINARY);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].starts_with("not a tar: "), "{problems:?}");
}

#[test]
fn write_tarball_refuses_what_it_reads_back_wrong() {
    // Catches: the read-back after writing skipped, so a tarball that is not the
    // binary is packaged and summed.
    let dir = scratch("read-back");
    let mut h = good_header("tierstore");
    h.set_uid(501);
    let tgz = tgz_of(&mut [(h, BINARY)]);
    let path = dir.join("a.tar.gz");
    assert_eq!(
        write_tarball(&path, &tgz, "tierstore", BINARY),
        Err(Error::Refused(vec![format!(
            "{}: tierstore: the owner is 501, not 0",
            path.display()
        )]))
    );
}

#[test]
fn a_name_that_fits_no_ustar_header_is_refused() {
    // Catches: a long name truncated into the header (the asset would extract under
    // another name).
    let long = "k".repeat(101);
    let e = tarball(&long, BINARY).expect_err("too long");
    assert!(
        e.starts_with(&format!("{long:?} cannot be a tar entry name: ")),
        "{e}"
    );
}

#[test]
fn package_refuses_bad_inputs_and_never_overwrites() {
    // Catches: a non-commit in asset names, a missing binary or empty SBOM packaged,
    // a binary path with no file name, a second package of one binary (its sums lines
    // would repeat), an asset file already there overwritten, and an unreadable or
    // malformed sums file taken as empty.
    let dir = scratch("refuses");
    let (binary, sbom) = inputs(&dir);
    let out = dir.join("dist");
    let pkg = |binary: &Path, sbom: &Path, commit: &str, out: &Path| {
        package(binary, sbom, Platform::LinuxArm64, commit, out)
    };
    assert_eq!(
        pkg(&binary, &sbom, "main", &out),
        Err(Error::NotACommit("main".to_owned()))
    );
    assert_eq!(
        pkg(Path::new("/"), &sbom, COMMIT, &out),
        Err(Error::Failed(
            "/ has no file name to package it as".to_owned()
        ))
    );
    let missing = dir.join("bin/tierstore-other");
    assert!(
        pkg(&missing, &sbom, COMMIT, &out).is_err_and(|e| e
            .to_string()
            .starts_with(&format!("read {}: ", missing.display()))),
        "missing binary"
    );
    let empty = dir.join("empty.cdx.json");
    std::fs::write(&empty, b"").expect("empty");
    assert_eq!(
        pkg(&binary, &empty, COMMIT, &out),
        Err(Error::Failed(format!(
            "the SBOM {} is empty",
            empty.display()
        )))
    );
    pkg(&binary, &sbom, COMMIT, &out).expect("first package");
    let sums = out.join("SHA256SUMS.linux-arm64");
    assert_eq!(
        pkg(&binary, &sbom, COMMIT, &out),
        Err(Error::Failed(format!(
            "{} already lists tierstore-{COMMIT}-linux-arm64.tar.gz",
            sums.display()
        )))
    );
    // The assets are there, the sums lines are not: no overwrite.
    std::fs::remove_file(&sums).expect("rm sums");
    let tgz = out.join(format!("tierstore-{COMMIT}-linux-arm64.tar.gz"));
    assert!(
        pkg(&binary, &sbom, COMMIT, &out).is_err_and(|e| e
            .to_string()
            .starts_with(&format!("write {}: ", tgz.display()))),
        "overwrote"
    );
    std::fs::remove_file(&tgz).expect("rm tgz");
    let cdx = out.join(format!("tierstore-{COMMIT}-linux-arm64.cdx.json"));
    assert!(
        pkg(&binary, &sbom, COMMIT, &out).is_err_and(|e| e
            .to_string()
            .starts_with(&format!("write {}: ", cdx.display()))),
        "overwrote the SBOM"
    );
    std::fs::write(&sums, "not a sums line\n").expect("bad sums");
    assert_eq!(
        pkg(&binary, &sbom, COMMIT, &out),
        Err(Error::Refused(vec![
            "line 1: \"not a sums line\" is not `<sha256>  <file name>` and a newline".to_owned()
        ]))
    );
    std::fs::remove_file(&sums).expect("rm sums");
    std::fs::create_dir(&sums).expect("sums as a directory");
    assert!(
        pkg(&binary, &sbom, COMMIT, &out).is_err_and(|e| e
            .to_string()
            .starts_with(&format!("read {}: ", sums.display()))),
        "a sums path that is a directory"
    );
    // An output directory that cannot be made.
    let blocked = dir.join("file");
    std::fs::write(&blocked, b"").expect("file");
    let under = blocked.join("dist");
    assert!(
        pkg(&binary, &sbom, COMMIT, &under).is_err_and(|e| e
            .to_string()
            .starts_with(&format!("create {}: ", under.display()))),
        "out under a file"
    );
}

#[test]
fn platforms_are_named_as_the_assets_are() {
    // Catches: a platform written under another name than docs/artifacts.md gives
    // (its assets and sums file would not match what the workflow uploads).
    let names: Vec<&str> = Platform::ALL.iter().map(|p| p.name()).collect();
    assert_eq!(names, ["linux-x86_64", "linux-arm64", "macos-arm64"]);
    for p in Platform::ALL {
        assert_eq!(Platform::named(p.name()), Some(p));
    }
    assert_eq!(
        Platform::named("macos-arm64"),
        Some(Platform::MacosArm64),
        "the macOS name"
    );
    for other in [
        "linux-riscv64",
        "macos-x86_64",
        "darwin-arm64",
        "macos-aarch64",
        "MACOS-ARM64",
        "macos-arm64 ",
    ] {
        assert_eq!(Platform::named(other), None, "{other:?}");
    }
}

#[test]
fn the_macos_arm64_binary_is_packaged_by_the_same_rules_under_its_own_name() {
    // Catches: a macos-arm64 tarball that is not the one-entry, root-owned, mode 0755, time 0
    // tarball of the Linux ones (its bytes would then depend on the platform, not the binary),
    // or its assets and sums lines written under a Linux name or into a Linux sums file.
    let dir = scratch("macos-arm64");
    let (binary, sbom) = inputs(&dir);
    let out = dir.join("dist");
    package(&binary, &sbom, Platform::MacosArm64, COMMIT, &out).expect("package");
    package(&binary, &sbom, Platform::LinuxArm64, COMMIT, &out).expect("package");
    let mac = format!("tierstore-{COMMIT}-macos-arm64");
    let linux = format!("tierstore-{COMMIT}-linux-arm64");
    let tgz = std::fs::read(out.join(format!("{mac}.tar.gz"))).expect("tgz");
    assert_eq!(
        check_tarball(&tgz, "tierstore", BINARY),
        Vec::<String>::new()
    );
    assert_eq!(
        tgz,
        std::fs::read(out.join(format!("{linux}.tar.gz"))).expect("linux tgz"),
        "the same binary packs to the same bytes on every platform"
    );
    let cdx = std::fs::read(out.join(format!("{mac}.cdx.json"))).expect("cdx");
    assert_eq!(cdx, std::fs::read(&sbom).expect("sbom"));
    assert_eq!(
        std::fs::read_to_string(out.join("SHA256SUMS.macos-arm64")).expect("sums"),
        format!(
            "{}  {mac}.tar.gz\n{}  {mac}.cdx.json\n",
            Sha256::of(&tgz),
            Sha256::of(&cdx)
        )
    );
    let linux_sums = std::fs::read_to_string(out.join("SHA256SUMS.linux-arm64")).expect("sums");
    assert!(!linux_sums.contains("macos"), "{linux_sums}");
}

const NOTICE: &[u8] = b"Third-party licences of tierstore\n";

#[test]
fn a_tarball_with_the_notice_holds_the_binary_then_the_notice_and_extracts_the_binary_by_name() {
    // Asserts the two entries in order (the binary 0755, the notice 0644, both owned by root at
    // time 0), the assets and sums lines of a package with a notice, and that a host's
    // `tar -xzf <tarball> tierstore` still extracts exactly the binary: the notice is additive.
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("with-notice");
    let (binary, sbom) = inputs(&dir);
    let notice = dir.join("THIRD-PARTY-LICENSES.txt");
    std::fs::write(&notice, NOTICE).expect("notice");
    let out = dir.join("dist");
    package_with(
        &binary,
        Some(&sbom),
        Some(&notice),
        None,
        Platform::LinuxX86_64,
        COMMIT,
        &out,
    )
    .expect("package");
    let stem = format!("tierstore-{COMMIT}-linux-x86_64");
    let tgz_path = out.join(format!("{stem}.tar.gz"));
    let tgz = std::fs::read(&tgz_path).expect("tgz");
    assert_eq!(
        check_entries(
            &tgz,
            &[
                ("tierstore", 0o755, BINARY),
                ("THIRD-PARTY-LICENSES.txt", 0o644, NOTICE)
            ]
        ),
        Vec::<String>::new()
    );
    let tar = gunzip(&tgz);
    let mut archive = tar::Archive::new(&tar[..]);
    let names: Vec<String> = archive
        .entries()
        .expect("entries")
        .map(|e| {
            let e = e.expect("entry");
            let h = e.header();
            format!(
                "{} {:o} {} {} {}",
                e.path().expect("path").display(),
                h.mode().expect("mode"),
                h.uid().expect("uid"),
                h.gid().expect("gid"),
                h.mtime().expect("mtime")
            )
        })
        .collect();
    assert_eq!(
        names,
        ["tierstore 755 0 0 0", "THIRD-PARTY-LICENSES.txt 644 0 0 0"]
    );
    let sums = std::fs::read_to_string(out.join("SHA256SUMS.linux-x86_64")).expect("sums");
    assert!(
        sums.contains(&format!("{}  {stem}.tar.gz\n", Sha256::of(&tgz))),
        "{sums}"
    );
    let into = dir.join("x");
    std::fs::create_dir(&into).expect("x");
    let extract = std::process::Command::new("tar")
        .arg("-xzf")
        .arg(&tgz_path)
        .arg("-C")
        .arg(&into)
        .arg("tierstore")
        .status()
        .expect("tar -x");
    assert!(extract.success());
    let file = into.join("tierstore");
    assert_eq!(std::fs::read(&file).expect("extracted"), BINARY);
    assert_eq!(
        std::fs::metadata(&file).expect("stat").permissions().mode() & 0o111,
        0o111
    );
    assert!(!into.join("THIRD-PARTY-LICENSES.txt").exists());
    // Left here, this executable would be taken for an object by the coverage report.
    std::fs::remove_file(&file).expect("remove the extracted copy");
}

#[test]
fn check_entries_names_each_defect_of_the_notice_and_of_a_missing_or_extra_entry() {
    // Catches: a tarball whose notice is missing, has the binary's mode, other bytes or sits
    // in front of the binary being accepted as the tarball written; each row plants one defect.
    let expected: [Entry; 2] = [
        ("tierstore", 0o755, BINARY),
        (LICENSES_NAME, LICENSES_MODE, NOTICE),
    ];
    let header = |name: &str, mode: u32, size: usize| {
        let mut h = good_header(name);
        h.set_mode(mode);
        h.set_size(size as u64);
        h
    };
    let rows: Vec<(&str, Vec<u8>, Vec<String>)> = vec![
        (
            "the binary alone",
            tgz_of(&mut [(good_header("tierstore"), BINARY)]),
            vec!["1 entries, not 2".to_owned()],
        ),
        (
            "the notice with the binary's mode",
            tgz_of(&mut [
                (good_header("tierstore"), BINARY),
                (header(LICENSES_NAME, 0o755, NOTICE.len()), NOTICE),
            ]),
            vec![format!("{LICENSES_NAME}: the mode is 755, not 644")],
        ),
        (
            "other notice bytes",
            tgz_of(&mut [
                (good_header("tierstore"), BINARY),
                (header(LICENSES_NAME, 0o644, 5), b"other"),
            ]),
            vec![format!(
                "{LICENSES_NAME}: the content is not the bytes given"
            )],
        ),
        (
            "the notice first",
            tgz_of(&mut [
                (header(LICENSES_NAME, 0o644, NOTICE.len()), NOTICE),
                (good_header("tierstore"), BINARY),
            ]),
            vec![
                format!("{LICENSES_NAME}: the name is not \"tierstore\""),
                format!("{LICENSES_NAME}: the mode is 644, not 755"),
                format!("{LICENSES_NAME}: the content is not the bytes given"),
                "tierstore: the name is not \"THIRD-PARTY-LICENSES.txt\"".to_owned(),
                "tierstore: the mode is 755, not 644".to_owned(),
                "tierstore: the content is not the bytes given".to_owned(),
            ],
        ),
        (
            "a third entry",
            tgz_of(&mut [
                (good_header("tierstore"), BINARY),
                (header(LICENSES_NAME, 0o644, NOTICE.len()), NOTICE),
                (good_header("extra"), BINARY),
            ]),
            vec!["3 entries, not 2".to_owned()],
        ),
    ];
    for (what, tgz, want) in rows {
        assert_eq!(check_entries(&tgz, &expected), want, "{what}");
    }
}

#[test]
fn package_refuses_an_empty_or_unreadable_notice_before_writing_anything() {
    // Catches: a release packaged with an empty notice, or with the notice silently left
    // out when its file is missing.
    let dir = scratch("bad-notice");
    let (binary, sbom) = inputs(&dir);
    let out = dir.join("dist");
    let empty = dir.join("empty.txt");
    std::fs::write(&empty, b"").expect("empty");
    assert_eq!(
        package_with(
            &binary,
            Some(&sbom),
            Some(&empty),
            None,
            Platform::LinuxArm64,
            COMMIT,
            &out
        ),
        Err(Error::Failed("the licence notice is empty".to_owned()))
    );
    let missing = dir.join("absent.txt");
    let e = package_with(
        &binary,
        Some(&sbom),
        Some(&missing),
        None,
        Platform::LinuxArm64,
        COMMIT,
        &out,
    )
    .expect_err("missing");
    assert!(
        e.to_string()
            .starts_with(&format!("read {}: ", missing.display())),
        "{e}"
    );
    assert!(!out.exists(), "nothing is written for a refused notice");
}

#[test]
fn a_package_without_an_sbom_writes_the_tarball_and_its_one_sums_line() {
    // Asserts that with no SBOM the output holds the tarball and no `.cdx.json`, and
    // `SHA256SUMS.<platform>` holds one line, the tarball's digest.
    let dir = scratch("no-sbom");
    let (binary, _) = inputs(&dir);
    let out = dir.join("dist");
    let printed = package_with(
        &binary,
        None,
        None,
        None,
        Platform::MacosArm64,
        COMMIT,
        &out,
    )
    .expect("package");
    let stem = format!("tierstore-{COMMIT}-macos-arm64");
    let tgz = std::fs::read(out.join(format!("{stem}.tar.gz"))).expect("tgz");
    assert!(!out.join(format!("{stem}.cdx.json")).exists());
    let sums = std::fs::read_to_string(out.join("SHA256SUMS.macos-arm64")).expect("sums");
    assert_eq!(sums, format!("{}  {stem}.tar.gz\n", Sha256::of(&tgz)));
    assert_eq!(
        printed,
        [format!("packaged {stem}:"), sums.trim_end().to_owned()]
    );
}

#[test]
fn a_package_under_a_directory_holds_the_binary_and_the_notice_below_it() {
    // Asserts the entry names `tierstore-mac-check/tierstore` and
    // `tierstore-mac-check/THIRD-PARTY-LICENSES.txt`, in that order, with the modes and owners
    // of an undirected tarball, so that it unpacks beside another tarball that ships
    // `tierstore` at its top without sharing a path with it.
    let dir = scratch("under-dir");
    let (binary, _) = inputs(&dir);
    let notice = dir.join("THIRD-PARTY-LICENSES.txt");
    std::fs::write(&notice, NOTICE).expect("notice");
    let out = dir.join("dist");
    package_with(
        &binary,
        None,
        Some(&notice),
        Some("tierstore-mac-check"),
        Platform::MacosArm64,
        COMMIT,
        &out,
    )
    .expect("package");
    let tgz =
        std::fs::read(out.join(format!("tierstore-{COMMIT}-macos-arm64.tar.gz"))).expect("tgz");
    assert_eq!(
        check_entries(
            &tgz,
            &[
                ("tierstore-mac-check/tierstore", 0o755, BINARY),
                (
                    "tierstore-mac-check/THIRD-PARTY-LICENSES.txt",
                    0o644,
                    NOTICE
                )
            ]
        ),
        Vec::<String>::new()
    );
}

#[test]
fn a_package_with_another_program_holds_it_after_the_binary_under_its_name() {
    // Asserts the entries `tierstore-mac-check/tierstore`, then the `--also` program
    // `tierstore-mac-check/helper` with the binary's mode, then the notice; and that the asset is
    // named after the binary alone.
    let dir = scratch("also");
    let (binary, _) = inputs(&dir);
    let helper = dir.join("helper");
    std::fs::write(&helper, b"helper's bytes").expect("helper");
    let notice = dir.join("THIRD-PARTY-LICENSES.txt");
    std::fs::write(&notice, NOTICE).expect("notice");
    let out = dir.join("dist");
    let also = [helper];
    package_programs(
        Programs {
            binary: &binary,
            also: &also,
        },
        None,
        Some(&notice),
        Some("tierstore-mac-check"),
        Platform::MacosArm64,
        COMMIT,
        &out,
    )
    .expect("package");
    let tgz =
        std::fs::read(out.join(format!("tierstore-{COMMIT}-macos-arm64.tar.gz"))).expect("tgz");
    assert_eq!(
        check_entries(
            &tgz,
            &[
                ("tierstore-mac-check/tierstore", 0o755, BINARY),
                ("tierstore-mac-check/helper", 0o755, &b"helper's bytes"[..]),
                (
                    "tierstore-mac-check/THIRD-PARTY-LICENSES.txt",
                    0o644,
                    NOTICE
                )
            ]
        ),
        Vec::<String>::new()
    );
}

#[test]
fn another_program_with_the_name_of_an_entry_or_unreadable_is_refused_before_anything_is_written() {
    // Asserts the refusal, naming the program and the entry, of an `--also` named as the binary,
    // as the licence notice, or as another `--also`, and of one that cannot be read; and that
    // nothing is written for them.
    let dir = scratch("also-refused");
    let (binary, _) = inputs(&dir);
    let other = dir.join("other");
    std::fs::create_dir_all(&other).expect("other");
    let same_name = other.join("tierstore");
    let notice_name = other.join(LICENSES_NAME);
    let helper = dir.join("helper");
    for path in [&same_name, &notice_name, &helper] {
        std::fs::write(path, b"x").expect("write");
    }
    let out = dir.join("dist");
    let refused = |also: &[PathBuf]| {
        package_programs(
            Programs {
                binary: &binary,
                also,
            },
            None,
            None,
            None,
            Platform::MacosArm64,
            COMMIT,
            &out,
        )
    };
    for (also, name) in [
        (vec![same_name.clone()], "tierstore"),
        (vec![notice_name.clone()], LICENSES_NAME),
        (vec![helper.clone(), helper.clone()], "helper"),
    ] {
        let last = also.last().expect("one").display().to_string();
        assert_eq!(
            refused(&also),
            Err(Error::Failed(format!(
                "--also {last}: the tarball has an entry named {name} already"
            )))
        );
    }
    let missing = dir.join("absent");
    let e = refused(std::slice::from_ref(&missing)).expect_err("missing");
    assert!(
        e.to_string()
            .starts_with(&format!("read {}: ", missing.display())),
        "{e}"
    );
    let root = PathBuf::from("/");
    assert_eq!(
        refused(&[root]),
        Err(Error::Failed(
            "/ has no file name to package it as".to_owned()
        ))
    );
    assert!(!out.exists(), "nothing is written for a refused program");
}

#[test]
fn a_directory_that_is_not_one_name_is_refused_before_anything_is_written() {
    // Asserts the refusal, naming the flag and the value, of an empty prefix, `.`, `..` and a
    // prefix with a slash or a backslash, and that nothing is written for them.
    let dir = scratch("bad-dir");
    let (binary, _) = inputs(&dir);
    let out = dir.join("dist");
    for bad in ["", ".", "..", "a/b", "/abs", "a\\b"] {
        assert_eq!(
            package_with(
                &binary,
                None,
                None,
                Some(bad),
                Platform::MacosArm64,
                COMMIT,
                &out
            ),
            Err(Error::Failed(format!(
                "--dir {bad:?} is not one directory name"
            )))
        );
    }
    assert!(!out.exists(), "nothing is written for a refused directory");
}

#[test]
fn a_package_without_an_sbom_refuses_a_sums_line_of_its_tarball_alone() {
    // Asserts that the tarball's sums line already there is refused although no SBOM is
    // written, and that a second package of the same binary does not repeat the line.
    let dir = scratch("no-sbom-twice");
    let (binary, _) = inputs(&dir);
    let out = dir.join("dist");
    let again = || {
        package_with(
            &binary,
            None,
            None,
            None,
            Platform::MacosArm64,
            COMMIT,
            &out,
        )
    };
    again().expect("first");
    assert_eq!(
        again(),
        Err(Error::Failed(format!(
            "{} already lists tierstore-{COMMIT}-macos-arm64.tar.gz",
            out.join("SHA256SUMS.macos-arm64").display()
        )))
    );
}
