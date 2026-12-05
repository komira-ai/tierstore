//! The tree of a folder (`docs/design/trees-for-users.md`, sections 3.1 and 3.2): what it records
//! of each entry, what it refuses, how it packs, and that its list and manifest read back.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};
use tierstore_fetch_api::list::{ListL2 as _, NodeIndex, PACK_FULLY_COVERED};
use tierstore_list::{NodeKind, TreeListL2};
use tierstore_testkit::dir::{SHORT_ROOT, TestDir};

use crate::folder_tree::{testing, tree_within};
use crate::{
    ContentAddressed, ContentHash, FolderTree, ObjectKind, TreeDigest, TreeLimits, TreeListV2,
    tree_from_folder,
};

const MIB: usize = 1 << 20;

/// The folder of the design's default, `.tierstore/`.
fn folder() -> ContentAddressed {
    ContentAddressed::new(".tierstore/", ContentHash::Sha256).expect("a folder")
}

/// A scratch directory of this test file.
fn scratch(name: &str) -> TestDir {
    TestDir::under(std::env::temp_dir(), &format!("folder-tree-{name}"))
}

/// `len` bytes that depend on `seed`.
fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 24) as u8
        })
        .collect()
}

/// Writes `bytes` at `path` below `root`, mode 0644, making the folders above it.
fn put(root: &Path, path: &str, bytes: &[u8]) -> PathBuf {
    let disk = root.join(path);
    fs::create_dir_all(disk.parent().expect("a parent")).unwrap();
    fs::write(&disk, bytes).unwrap();
    fs::set_permissions(&disk, Permissions::from_mode(0o644)).unwrap();
    disk
}

/// The tree of `root` under `.tierstore/`.
fn tree(root: &Path) -> FolderTree {
    tree_from_folder(root, &folder()).expect("a tree")
}

/// The message of the refusal of `root`.
fn refusal(root: &Path) -> String {
    tree_from_folder(root, &folder())
        .expect_err("refused")
        .to_string()
}

/// The packs of a tree, in order: each one's key and its files' paths.
fn packs(tree: &FolderTree) -> Vec<(String, Vec<String>)> {
    tree.objects
        .iter()
        .filter(|object| object.kind == ObjectKind::Pack)
        .map(|object| {
            let paths = object.files.iter().map(|file| file.path.clone()).collect();
            (object.key.clone(), paths)
        })
        .collect()
}

/// The number of the pack that holds `path`.
fn pack_of(packs: &[(String, Vec<String>)], path: &str) -> usize {
    packs
        .iter()
        .position(|(_, paths)| paths.iter().any(|p| p == path))
        .expect("a packed file")
}

/// An entry as the manifest reads it back.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seen {
    Dir {
        mode: u16,
    },
    File {
        mode: u16,
        size: u64,
        key: Option<String>,
        offset: u64,
        sha256: [u8; 32],
    },
    Link(String),
}

/// Every entry of the tree's manifest by its path, read with `TreeListL2`.
fn seen(tree: &FolderTree) -> std::collections::BTreeMap<String, Seen> {
    let l2 = TreeListL2::open(tree.manifest.as_slice()).expect("the manifest opens");
    let mut out = std::collections::BTreeMap::new();
    let mut pending = vec![(NodeIndex(0), String::new())];
    while let Some((dir, prefix)) = pending.pop() {
        for child in l2.children(dir).expect("a directory") {
            let index = NodeIndex(child);
            let node = l2.node(index).expect("a node");
            let name = std::str::from_utf8(node.name).expect("a UTF-8 name");
            let path = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            let entry = match node.kind {
                NodeKind::Dir { .. } => {
                    pending.push((index, path.clone()));
                    Seen::Dir { mode: node.mode }
                }
                NodeKind::File { pack, offset, size } => Seen::File {
                    mode: node.mode,
                    size,
                    key: pack.map(|pack| l2.pack_key(pack).expect("a key").to_owned()),
                    offset,
                    sha256: l2.file_sha256(index).expect("a digest"),
                },
                NodeKind::Symlink { target } => {
                    Seen::Link(String::from_utf8(target.to_vec()).expect("a UTF-8 target"))
                }
            };
            out.insert(path, entry);
        }
    }
    out
}

/// The SHA-256 of `bytes`, by `sha2`.
fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Whether a file at `path` of `size` bytes ends its pack, worked out here: the first 8 bytes of
/// the SHA-256 of the path, big-endian, below `size` × 2^41 (2^64 × `size` / 8 MiB).
fn cuts(path: &str, size: u64) -> bool {
    let digest = sha256(path.as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    u128::from(u64::from_be_bytes(first)) < u128::from(size) * (1u128 << 41)
}

/// The names `<stem><nnn>`, in order, for which `want` holds of each wanted size in turn.
fn names(stem: &str, wanted: &[(u64, bool)]) -> Vec<String> {
    let mut out = Vec::new();
    let mut candidates = (0..).map(|n| format!("{stem}{n:04}"));
    for (size, cut) in wanted {
        let name = candidates
            .by_ref()
            .find(|name| cuts(name, *size) == *cut)
            .expect("a name");
        out.push(name);
    }
    out
}

/// A folder of each kind of entry, made the same way under any root: a file its owner may run,
/// files, an empty file, folders empty and not, a link, a whole file, a copy of a file and a dozen
/// files of 1.5 MB, which make three packs. Made in reverse order when `reverse`, so that the
/// order of a folder's entries on disk differs.
fn mixed(root: &Path, reverse: bool) {
    fs::create_dir_all(root).unwrap();
    let mut steps: Vec<u8> = (0..8).collect();
    if reverse {
        steps.reverse();
    }
    for step in steps {
        match step {
            0 => {
                let run = put(root, "bin/run", &bytes(1, 100));
                fs::set_permissions(run, Permissions::from_mode(0o700)).unwrap();
            }
            1 => drop(put(root, "doc/readme", &bytes(2, 200))),
            2 => drop(put(root, "doc/empty", b"")),
            3 => fs::create_dir_all(root.join("hollow/inner")).unwrap(),
            4 => std::os::unix::fs::symlink("doc/readme", root.join("link")).unwrap(),
            5 => drop(put(root, "big", &bytes(3, 4 * MIB + 3))),
            6 => drop(put(root, "copy", &bytes(2, 200))),
            _ => {
                for n in 0..12u64 {
                    put(root, &format!("pack/a{n:02}"), &bytes(10 + n, 1_500_000));
                }
            }
        }
    }
}

/// Asserts that the same folder gives the same list, id, manifest and objects twice, and that the
/// folder made again at another path, its entries created in the other order, gives them too.
/// Catches an id that depends on the path of the folder, on the order of a folder's entries on
/// disk, or on anything that differs between two walks.
#[test]
fn the_same_folder_gives_the_same_tree_twice_and_at_another_path() {
    let one = scratch("same-one");
    let two = scratch("same-two");
    mixed(&one, false);
    mixed(&two.join("deeper"), true);
    let first = tree(&one);
    assert_eq!(tree(&one), first);
    assert_eq!(tree(&two.join("deeper")), first);
    assert_eq!(first.id, TreeDigest::of(&first.list));
}

/// Asserts that a file of mode 0700 or 0500 is 0755 in the tree and one of 0600 or 0640 is
/// 0644, and that a folder of mode 0700 is 0755. Catches modes copied from the disk, which give
/// another id under another umask.
#[test]
fn modes_are_0755_for_a_file_its_owner_may_run_else_0644_and_0755_for_a_folder() {
    let dir = scratch("modes");
    for (name, mode) in [
        ("x700", 0o700),
        ("x500", 0o500),
        ("r600", 0o600),
        ("r640", 0o640),
    ] {
        let disk = put(&dir, name, name.as_bytes());
        fs::set_permissions(disk, Permissions::from_mode(mode)).unwrap();
    }
    let sub = dir.join("private");
    fs::create_dir(&sub).unwrap();
    put(&sub, "f", b"f");
    fs::set_permissions(&sub, Permissions::from_mode(0o700)).unwrap();
    let seen = seen(&tree(&dir));
    let mode = |path: &str| match &seen[path] {
        Seen::File { mode, .. } | Seen::Dir { mode } => *mode,
        Seen::Link(_) => panic!("{path} is a link"),
    };
    assert_eq!(mode("x700"), 0o755);
    assert_eq!(mode("x500"), 0o755);
    assert_eq!(mode("r600"), 0o644);
    assert_eq!(mode("r640"), 0o644);
    assert_eq!(mode("private"), 0o755);
    assert_eq!(mode("private/f"), 0o644);
}

/// Asserts that an empty file is a file of size 0 with no key and no object, and that an empty
/// folder, and one holding only an empty folder, are entries. Catches an empty file given an
/// object or a key, and empty folders dropped.
#[test]
fn an_empty_file_has_no_key_and_an_empty_folder_is_an_entry() {
    let dir = scratch("empty");
    put(&dir, "empty", b"");
    fs::create_dir_all(dir.join("hollow/inner")).unwrap();
    let tree = tree(&dir);
    assert!(tree.objects.is_empty(), "{:?}", tree.objects);
    let seen = seen(&tree);
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        vec![
            (
                "empty".to_owned(),
                Seen::File {
                    mode: 0o644,
                    size: 0,
                    key: None,
                    offset: 0,
                    sha256: sha256(b""),
                }
            ),
            ("hollow".to_owned(), Seen::Dir { mode: 0o755 }),
            ("hollow/inner".to_owned(), Seen::Dir { mode: 0o755 }),
        ]
    );
}

/// Asserts that links are recorded with their targets as written and never followed: a link to a
/// file, to a missing file, to a folder (nothing below it is listed), to an absolute path and to
/// a path out of the tree. Catches a walk that follows links, or refuses a dangling one.
#[test]
fn a_link_is_recorded_with_its_target_and_not_followed() {
    let dir = scratch("links");
    put(&dir, "data", b"data");
    put(&dir, "sub/inside", b"inside");
    for (link, target) in [
        ("to-file", "data"),
        ("to-missing", "nowhere/gone"),
        ("to-dir", "sub"),
        ("to-absolute", "/absolute/elsewhere"),
        ("to-outside", "../outside"),
    ] {
        std::os::unix::fs::symlink(target, dir.join(link)).unwrap();
    }
    let seen = seen(&tree(&dir));
    let links: Vec<(&str, &Seen)> = seen
        .iter()
        .filter(|(path, _)| path.starts_with("to-"))
        .map(|(path, entry)| (path.as_str(), entry))
        .collect();
    assert_eq!(
        links,
        vec![
            ("to-absolute", &Seen::Link("/absolute/elsewhere".to_owned())),
            ("to-dir", &Seen::Link("sub".to_owned())),
            ("to-file", &Seen::Link("data".to_owned())),
            ("to-missing", &Seen::Link("nowhere/gone".to_owned())),
            ("to-outside", &Seen::Link("../outside".to_owned())),
        ]
    );
    assert_eq!(seen.len(), 8, "{seen:?}");
}

/// Asserts that a FIFO is refused, naming its path. Catches a walk that opens a FIFO (and
/// blocks) or leaves it out. Linux only: rustix makes no FIFO on macOS and this workspace adds no
/// `unsafe` to call libc's `mkfifo`; the socket of the next test is the special file macOS checks.
#[cfg(target_os = "linux")]
#[test]
fn a_fifo_is_refused_naming_its_path() {
    let dir = scratch("fifo");
    put(&dir, "a", b"a");
    let fifo = dir.join("pipe");
    let mode = rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR;
    rustix::fs::mknodat(rustix::fs::CWD, &fifo, rustix::fs::FileType::Fifo, mode, 0).unwrap();
    assert_eq!(
        refusal(&dir),
        format!("{}: a FIFO, which a tree cannot hold", fifo.display())
    );
}

/// Asserts that a socket is refused, naming its path. Catches a walk that leaves it out.
#[test]
fn a_socket_is_refused_naming_its_path() {
    let roots = [std::env::temp_dir(), PathBuf::from(SHORT_ROOT)];
    let roots: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
    let (dir, socket) = TestDir::for_socket(&roots, "folder-tree-socket", "s");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    assert_eq!(
        refusal(&dir),
        format!("{}: a socket, which a tree cannot hold", socket.display())
    );
}

/// Asserts the words of the refusal of a device, which a test cannot make without root: the kind
/// of `/dev/null`, read and not opened, is `a device`. Catches a device named as another kind.
#[test]
fn a_device_is_named_a_device() {
    assert_eq!(testing::kind(Path::new("/dev/null")).unwrap(), "a device");
}

/// Asserts that a name that is not UTF-8, and a link whose target is not UTF-8, are refused,
/// naming the path. Catches a name or target made lossy, which would name another file. Linux
/// only: the file systems of macOS refuse to make a name that is not UTF-8.
#[cfg(target_os = "linux")]
#[test]
fn a_name_or_a_link_target_that_is_not_utf8_is_refused_naming_its_path() {
    use std::os::unix::ffi::OsStrExt as _;
    let dir = scratch("utf8-name");
    let bad = dir.join(OsStr::from_bytes(b"bad\xff"));
    fs::write(&bad, b"x").unwrap();
    assert_eq!(
        refusal(&dir),
        format!("{}: the name is not UTF-8", bad.display())
    );
    let dir = scratch("utf8-target");
    let link = dir.join("link");
    std::os::unix::fs::symlink(OsStr::from_bytes(b"\xfe"), &link).unwrap();
    assert_eq!(
        refusal(&dir),
        format!("{}: the link target is not UTF-8", link.display())
    );
}

/// Asserts that a name of 256 bytes and a link target of 4097 bytes are refused, naming the
/// path, and that 255 and 4096 bytes are taken. Neither can be made on Linux (a name is at most
/// 255 bytes there, a target 4095), so the test gives them to the checks the walk makes of every
/// name and target. Catches a bound off by one, or a name a version 2 record cannot hold.
#[test]
fn a_name_over_255_bytes_and_a_target_over_4096_bytes_are_refused_naming_the_path() {
    let disk = Path::new("folder/entry");
    let long = "n".repeat(256);
    assert_eq!(
        testing::name(disk, OsStr::new(&long))
            .expect_err("refused")
            .to_string(),
        "folder/entry: the name is 256 bytes, over 255"
    );
    let most = "n".repeat(255);
    assert_eq!(testing::name(disk, OsStr::new(&most)).unwrap(), most);
    let long = OsString::from("t".repeat(4097));
    assert_eq!(
        testing::target(disk, long)
            .expect_err("refused")
            .to_string(),
        "folder/entry: the link target is 4097 bytes, over 4096"
    );
    let most = "t".repeat(4096);
    assert_eq!(testing::target(disk, OsString::from(&most)).unwrap(), most);
}

/// Asserts that a file and a folder that cannot be read are each refused, naming the path, and
/// that no tree is returned. Root reads either whatever its mode, so as root the test asserts that
/// the tree is made instead. Catches an entry skipped silently.
#[test]
fn an_unreadable_file_or_folder_is_refused_naming_its_path() {
    let root = rustix::process::geteuid().is_root();
    let dir = scratch("unreadable-file");
    let locked = put(&dir, "locked", b"secret");
    fs::set_permissions(&locked, Permissions::from_mode(0o000)).unwrap();
    let result = tree_from_folder(&dir, &folder());
    fs::set_permissions(&locked, Permissions::from_mode(0o644)).unwrap();
    if root {
        assert!(result.is_ok(), "root reads a file of mode 0000");
    } else {
        assert_eq!(
            result.expect_err("refused").to_string(),
            format!(
                "{}: cannot read: Permission denied (os error 13)",
                locked.display()
            )
        );
    }
    let dir = scratch("unreadable-folder");
    let sealed = dir.join("sealed");
    put(&sealed, "inside", b"inside");
    fs::set_permissions(&sealed, Permissions::from_mode(0o000)).unwrap();
    let result = tree_from_folder(&dir, &folder());
    fs::set_permissions(&sealed, Permissions::from_mode(0o755)).unwrap();
    if root {
        assert!(result.is_ok(), "root reads a folder of mode 0000");
    } else {
        assert_eq!(
            result.expect_err("refused").to_string(),
            format!(
                "{}: cannot read: Permission denied (os error 13)",
                sealed.display()
            )
        );
    }
}

/// Asserts that a root that is a file, or that does not exist, is refused, naming it.
#[test]
fn a_root_that_is_not_a_folder_is_refused_naming_it() {
    let dir = scratch("root");
    let file = put(&dir, "plain", b"plain");
    assert_eq!(refusal(&file), format!("{}: not a folder", file.display()));
    let missing = dir.join("missing");
    assert_eq!(
        refusal(&missing),
        format!(
            "{}: cannot read: No such file or directory (os error 2)",
            missing.display()
        )
    );
}

/// Asserts that a file read to fewer or more bytes than its size said, or whose second read
/// hashes to another SHA-256 than its first, has changed, naming its path; and that a file read
/// in pieces smaller than itself is read whole. Catches a list that records a size or a pack
/// that holds bytes the file no longer has.
#[test]
fn a_file_whose_reads_differ_has_changed_naming_its_path() {
    let dir = scratch("changed");
    let disk = put(&dir, "twenty", &bytes(4, 20));
    assert_eq!(testing::read(&disk, 20).unwrap(), bytes(4, 20));
    let changed = format!("{}: changed while it was being read", disk.display());
    for wrong in [19, 21] {
        let error = testing::read(&disk, wrong).expect_err("changed");
        assert_eq!(error.to_string(), changed);
    }
    let right = TreeDigest::from_bytes(sha256(&bytes(4, 20)));
    testing::pack_as(&disk, "twenty", 20, right).unwrap();
    let wrong = TreeDigest::of(b"other bytes");
    let error = testing::pack_as(&disk, "twenty", 20, wrong).expect_err("changed");
    assert_eq!(error.to_string(), changed);
}

/// Asserts that a tree whose list, or whose manifest, is over the bound is refused, and that one
/// at the bound is taken. Catches a manifest no reader takes (over 256 MiB) stored anyway.
#[test]
fn a_list_or_manifest_over_the_bound_is_refused() {
    let dir = scratch("bound");
    put(&dir, "a", b"a");
    let full = tree(&dir);
    let (list, manifest) = (full.list.len(), full.manifest.len());
    assert!(list < manifest, "{list} {manifest}");
    let error = tree_within(&dir, &folder(), list - 1).expect_err("refused");
    assert_eq!(
        error.to_string(),
        format!("the tree's list would be {list} bytes, over {}", list - 1)
    );
    let error = tree_within(&dir, &folder(), list).expect_err("refused");
    assert_eq!(
        error.to_string(),
        format!("the tree's manifest would be {manifest} bytes, over {list}")
    );
    assert_eq!(tree_within(&dir, &folder(), manifest).unwrap(), full);
}

/// Asserts that a file of 4 MiB is an object of its own at offset 0, named by its SHA-256, and
/// that one of 4 MiB less one byte is packed after a smaller file before it. Catches the bound
/// off by one, either way.
#[test]
fn a_file_of_4_mib_is_its_own_object_and_one_byte_less_is_packed() {
    let dir = scratch("4mib");
    let whole = bytes(5, 4 * MIB);
    put(&dir, "b-whole", &whole);
    put(&dir, "a-small/first", b"0123456789");
    put(&dir, "a-small/second", &bytes(6, 4 * MIB - 1));
    let tree = tree(&dir);
    let seen = seen(&tree);
    let whole_key = format!(".tierstore/l/{}", hex::encode(sha256(&whole)));
    assert_eq!(
        seen["b-whole"],
        Seen::File {
            mode: 0o644,
            size: 4 * MIB as u64,
            key: Some(whole_key.clone()),
            offset: 0,
            sha256: sha256(&whole),
        }
    );
    let Seen::File {
        key: Some(first),
        offset: 0,
        ..
    } = &seen["a-small/first"]
    else {
        panic!("{:?}", seen["a-small/first"]);
    };
    assert_eq!(
        seen["a-small/second"],
        Seen::File {
            mode: 0o644,
            size: 4 * MIB as u64 - 1,
            key: Some(first.clone()),
            offset: 10,
            sha256: sha256(&bytes(6, 4 * MIB - 1)),
        }
    );
    let kinds: Vec<(&str, ObjectKind)> = tree
        .objects
        .iter()
        .map(|object| (object.key.as_str(), object.kind))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (first.as_str(), ObjectKind::Pack),
            (whole_key.as_str(), ObjectKind::Whole)
        ]
    );
}

/// Asserts that two files with the same bytes, a copy and a hard link among them, are packed
/// once and name the same key and offset, and that two copies of a large file are one object.
/// Catches bytes stored twice.
#[test]
fn two_files_with_the_same_bytes_are_packed_once_at_the_same_key_and_offset() {
    let dir = scratch("same-bytes");
    let same = bytes(7, 3000);
    put(&dir, "a", &same);
    put(&dir, "b-other", &bytes(8, 500));
    put(&dir, "c/copy", &same);
    fs::hard_link(dir.join("a"), dir.join("d-link")).unwrap();
    let large = bytes(9, 4 * MIB + 1);
    put(&dir, "e-large", &large);
    put(&dir, "f-large-copy", &large);
    let tree = tree(&dir);
    let seen = seen(&tree);
    let place = |path: &str| match &seen[path] {
        Seen::File { key, offset, .. } => (key.clone().expect("a key"), *offset),
        other => panic!("{path}: {other:?}"),
    };
    assert_eq!(place("c/copy"), place("a"));
    assert_eq!(place("d-link"), place("a"));
    assert_eq!(place("f-large-copy"), place("e-large"));
    assert_eq!(place("b-other").1, 3000);
    let planned: Vec<(ObjectKind, u64, Vec<&str>)> = tree
        .objects
        .iter()
        .map(|object| {
            let paths = object.files.iter().map(|file| file.path.as_str()).collect();
            (object.kind, object.size, paths)
        })
        .collect();
    let packed = planned
        .iter()
        .find(|(kind, ..)| *kind == ObjectKind::Pack)
        .expect("a pack");
    assert_eq!(packed.1, 3500);
    assert_eq!(packed.2, vec!["a", "b-other"]);
    assert_eq!(
        planned
            .iter()
            .filter(|(kind, ..)| *kind == ObjectKind::Whole)
            .count(),
        1
    );
}

/// Makes `count` files of `size` bytes, then changes one file's bytes at the same size, then its
/// size, then adds a file after it, then removes it, and asserts after each step that only its
/// pack changed (the bytes), or at most its pack and the one after it (the rest). The file
/// changed is the first of the second pack when there are three packs or more, so its pack has
/// packs before and after it.
fn changes_stay_local(name: &str, size: usize, count: u64, least_packs: usize) {
    let dir = scratch(name);
    for n in 0..count {
        put(&dir, &format!("f{n:04}"), &bytes(100 + n, size));
    }
    let mut before = packs(&tree(&dir));
    assert!(before.len() >= least_packs, "{} packs", before.len());
    let target = |packs: &[(String, Vec<String>)]| {
        let pack = if packs.len() >= 3 { 1 } else { 0 };
        packs[pack].1[0].clone()
    };
    let path = target(before.as_slice());
    let at = pack_of(&before, &path);
    put(&dir, &path, &bytes(9_000, size));
    let after = packs(&tree(&dir));
    let changed: Vec<usize> = (0..before.len())
        .filter(|n| after.get(*n).map(|pack| &pack.0) != Some(&before[*n].0))
        .collect();
    assert_eq!(changed, vec![at], "the bytes of {path}");
    let paths = |packs: &[(String, Vec<String>)]| -> Vec<Vec<String>> {
        packs.iter().map(|pack| pack.1.clone()).collect()
    };
    assert_eq!(paths(after.as_slice()), paths(before.as_slice()));
    before = after;
    for step in ["size", "add", "remove"] {
        let path = target(before.as_slice());
        let at = pack_of(&before, &path);
        match step {
            "size" => drop(put(&dir, &path, &bytes(9_001, size + 1000))),
            "add" => drop(put(&dir, &format!("{path}-added"), &bytes(9_002, size))),
            _ => fs::remove_file(dir.join(&path)).unwrap(),
        }
        let after = packs(&tree(&dir));
        let kept: BTreeSet<&str> = after.iter().map(|pack| pack.0.as_str()).collect();
        let gone: Vec<usize> = (0..before.len())
            .filter(|n| !kept.contains(before[*n].0.as_str()))
            .collect();
        assert!(
            gone.iter().all(|n| *n == at || *n == at + 1),
            "{step} of {path} in pack {at} changed packs {gone:?}"
        );
        let was: BTreeSet<&str> = before.iter().map(|pack| pack.0.as_str()).collect();
        let new = after.iter().filter(|pack| !was.contains(pack.0.as_str()));
        assert!(
            new.count() <= 2,
            "{step} of {path} made more than two packs"
        );
        before = after;
    }
}

/// Asserts the locality of the packing in a tree of 1 MiB files (about eight to a pack): a file's
/// new bytes at the same size change its pack's key and no other; its new size, a file added
/// after it or the file removed change at most its pack and the next. Catches a cut that depends
/// on the bytes or on the files before, which would change every pack after the file.
#[test]
fn in_a_tree_of_1_mib_files_a_change_stays_in_its_pack_and_the_next() {
    changes_stay_local("local-mib", MIB, 40, 3);
}

/// The same as for 1 MiB files, in a tree of 1 KiB files, which share one pack.
#[test]
fn in_a_tree_of_1_kib_files_a_change_stays_in_its_pack_and_the_next() {
    changes_stay_local("local-kib", 1024, 300, 1);
}

/// Asserts that a pack ends after a file whose path hash is below its threshold, and not after
/// files whose path hashes are not. Catches a cut on another hash, another bound or the wrong end
/// of the digest.
#[test]
fn a_file_whose_path_hash_is_below_its_threshold_ends_its_pack() {
    let dir = scratch("cut");
    let size = MIB as u64;
    let names = names(
        "p",
        &[(size, false), (size, true), (size, false), (size, false)],
    );
    for (n, name) in names.iter().enumerate() {
        put(&dir, name, &bytes(200 + n as u64, MIB));
    }
    let paths: Vec<Vec<String>> = packs(&tree(&dir)).into_iter().map(|p| p.1).collect();
    assert_eq!(
        paths,
        vec![names[..2].to_vec(), names[2..].to_vec()],
        "{names:?}"
    );
}

/// Asserts that a pack of files whose path hashes never end it stops at 32 MiB: eight files of
/// 4 MiB less one byte and one of 8 bytes fill it to exactly 32 MiB, and the next file starts
/// another. Catches a pack over 32 MiB, and a bound off by one.
#[test]
fn a_pack_never_passes_32_mib() {
    let dir = scratch("cap");
    let big = 4 * MIB as u64 - 1;
    let mut wanted = vec![(big, false); 8];
    wanted.push((8, false));
    wanted.push((big, false));
    let names = names("c", &wanted);
    for (n, (name, (size, _))) in names.iter().zip(&wanted).enumerate() {
        put(&dir, name, &bytes(300 + n as u64, *size as usize));
    }
    let tree = tree(&dir);
    let sizes: Vec<(u64, usize)> = tree
        .objects
        .iter()
        .map(|object| (object.size, object.files.len()))
        .collect();
    assert_eq!(sizes, vec![(32 * MIB as u64, 9), (big, 1)]);
}

/// Asserts that the list reads back with `TreeListV2::open` and `build`, the manifest with
/// `TreeListL2::open`, that the manifest's projection is the list and hashes to the id, and that
/// every object of the plan is its files' bytes end to end, named by their SHA-256, with the
/// manifest's cells of those bytes, its files covering it with no gap. Catches a list or manifest
/// the readers refuse, a manifest of another tree, and a plan that does not match what the list
/// names.
#[test]
fn the_list_and_manifest_read_back_and_the_manifest_hashes_to_the_id() {
    let dir = scratch("read-back");
    mixed(&dir, false);
    let tree = tree(&dir);
    let v2 = TreeListV2::open(&tree.list).expect("the list opens");
    v2.build(&TreeLimits::default(), |_| {})
        .expect("the list builds");
    let l2 = TreeListL2::open(tree.manifest.as_slice()).expect("the manifest opens");
    l2.check_tree_id().expect("the manifest is of its tree");
    assert_eq!(l2.projection(), tree.list);
    assert_eq!(l2.projection_digest(), sha256(&tree.list));
    assert_eq!(*tree.id.as_bytes(), sha256(&tree.list));
    TreeListL2::open_sidecar(Some(tree.manifest.as_slice()), tree.id.as_bytes())
        .expect("the manifest opens as the tree's");
    assert_eq!(l2.pack_count() as usize, tree.objects.len());
    let kinds: Vec<ObjectKind> = tree.objects.iter().map(|object| object.kind).collect();
    assert!(kinds.contains(&ObjectKind::Whole) && kinds.contains(&ObjectKind::Pack));
    for object in &tree.objects {
        let mut joined = Vec::new();
        for file in &object.files {
            let read = fs::read(dir.join(&file.path)).unwrap();
            assert_eq!(*file.sha256.as_bytes(), sha256(&read), "{}", file.path);
            joined.extend_from_slice(&read);
        }
        assert_eq!(object.size, joined.len() as u64);
        assert_eq!(*object.sha256.as_bytes(), sha256(&joined));
        assert_eq!(
            object.key,
            format!(".tierstore/l/{}", hex::encode(sha256(&joined)))
        );
        let pack = (0..l2.pack_count())
            .find(|pack| l2.pack_key(*pack) == Some(object.key.as_str()))
            .expect("the manifest names the object");
        let record = l2.pack_record(pack).expect("a record");
        assert_eq!(record.pack_size, object.size);
        assert_eq!(record.pack_flags & PACK_FULLY_COVERED, PACK_FULLY_COVERED);
        for (cell, bytes) in joined.chunks(MIB).enumerate() {
            assert_eq!(
                l2.cell_digest(pack, cell as u32),
                Some(sha256(bytes)),
                "{} cell {cell}",
                object.key
            );
        }
    }
}

/// Asserts the id of a fixed folder, made here (`mixed`: an entry of each kind, a whole file, a
/// copy and three packs, one of them ended by a file's path hash). Catches any
/// change to what the tree records or to the packing rule, which changes the id of every tree a
/// person has put.
#[test]
fn a_golden_folder_has_a_fixed_id() {
    let dir = scratch("golden");
    mixed(&dir, false);
    let tree = tree(&dir);
    assert_eq!(
        tree.id.to_string(),
        "0000000000000000000000000000000000000000000000000000000000000000"
    );
}
