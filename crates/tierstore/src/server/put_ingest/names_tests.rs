//! The names of the put ingest: which strings are one component of a key, which directories under
//! the root are put directories (under the configured prefixes, at any depth up to 32 components)
//! and which are watched, where a file is and its key, which directories are never removed, and
//! what a file's name says.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use super::names::{Layout, Name, is_component, key_of, marker_of, name_of};
use crate::TreeDigest;
use crate::server::treefs::PutDir;

/// 64 lower-case hex digits and the digest they spell.
fn digest() -> (String, TreeDigest) {
    let sha = TreeDigest::of(b"names");
    (sha.to_string(), sha)
}

/// Asserts that an ordinary name, a name of one byte, and names with dots and unicode letters
/// are components.
#[test]
fn ordinary_names_are_components() {
    for name in [
        "pack",
        "a",
        ".hidden",
        "a.b",
        "...",
        "pack.part",
        "caf\u{e9}",
        "\u{65e5}\u{672c}",
    ] {
        assert!(is_component(name), "{name:?}");
    }
}

/// Asserts that the empty name, `.` and `..` are not components.
#[test]
fn empty_and_dot_names_are_not_components() {
    for name in ["", ".", ".."] {
        assert!(!is_component(name), "{name:?}");
    }
}

/// Asserts that a name with a slash, a NUL, white space (ASCII or unicode) or a control character
/// is not a component.
#[test]
fn separators_white_space_and_control_characters_are_not_components() {
    for name in [
        "a/b",
        "/",
        "a\0b",
        "a b",
        " ",
        "a\tb",
        "a\nb",
        "a\u{a0}b",
        "a\u{2003}b",
        "a\u{7f}b",
        "a\u{1b}b",
        "a\u{85}b",
    ] {
        assert!(!is_component(name), "{name:?}");
    }
}

/// Asserts that a name of 255 bytes is a component and one of 256 bytes is not, and that the limit
/// counts bytes, not characters.
#[test]
fn a_component_has_at_most_255_bytes() {
    assert!(is_component(&"a".repeat(255)));
    assert!(!is_component(&"a".repeat(256)));
    assert!(is_component(&"\u{e9}".repeat(127)));
    assert!(!is_component(&"\u{e9}".repeat(128)));
}

/// The layout of the prefixes `cas/b/` and `data/in/`.
fn layout() -> Layout {
    Layout::new(&["cas/b/".to_owned(), "data/in/".to_owned()])
}

/// The put directory `path` under the prefixes of [`layout`].
fn dir(path: &str) -> PutDir {
    PutDir::new(path, &["cas/b/".to_owned(), "data/in/".to_owned()]).unwrap()
}

/// `path` with the directories `d<n>` added under it until it has `depth` components.
fn deep(path: &str, depth: usize) -> String {
    let mut parts: Vec<String> = path.split('/').map(str::to_owned).collect();
    let mut next = parts.len();
    while parts.len() < depth {
        next += 1;
        parts.push(format!("d{next}"));
    }
    parts.join("/")
}

/// Asserts that a put directory is the directory of a prefix or any directory under one, at any
/// depth: `cas/b`, `cas/b/<build>/<nonce>` and deeper, and `data/in/x/y/z`, which is no layout
/// of a build.
#[test]
fn a_put_directory_is_at_or_under_a_prefix_at_any_depth() {
    let layout = layout();
    for path in [
        "cas/b",
        "cas/b/b1",
        "cas/b/b1/n1",
        "cas/b/b1/n1/sub/more",
        "data/in",
        "data/in/x",
        "data/in/x/y/z",
    ] {
        assert_eq!(layout.dir(Path::new(path)), Some(dir(path)), "{path}");
    }
}

/// Asserts that the root, a directory that only leads to a prefix, a directory beside a prefix
/// whose name starts as its does, and one under no prefix are no put directory.
#[test]
fn a_directory_above_beside_or_outside_the_prefixes_is_no_put_directory() {
    let layout = layout();
    for path in [
        "",
        "cas",
        "data",
        "cas/bx",
        "cas/bx/b1",
        "data/inx/y",
        "x",
        "x/b/b1/n1",
        "b/cas",
    ] {
        assert_eq!(layout.dir(Path::new(path)), None, "{path}");
    }
}

/// Asserts that a put directory has at most 32 components: one of 32 is a put directory, one of
/// 33 is not, and is not watched either.
#[test]
fn a_put_directory_has_at_most_32_components() {
    let layout = layout();
    let most = deep("cas/b", 32);
    assert_eq!(layout.dir(Path::new(&most)), Some(dir(&most)));
    assert!(layout.watched(Path::new(&most)));
    let over = format!("{most}/d33");
    assert_eq!(layout.dir(Path::new(&over)), None);
    assert!(!layout.watched(Path::new(&over)));
}

/// Asserts that the root, the directories that lead to a prefix and the put directories are
/// watched, and that a directory beside or outside the prefixes is not.
#[test]
fn the_root_the_ways_to_a_prefix_and_the_put_directories_are_watched() {
    let layout = layout();
    for path in ["", "cas", "data", "cas/b", "cas/b/b1/n1/sub", "data/in/x"] {
        assert!(layout.watched(Path::new(path)), "{path}");
    }
    for path in ["x", "cas/x", "cas/bx", "data/x", "x/b"] {
        assert!(!layout.watched(Path::new(path)), "{path}");
    }
}

/// Asserts that a file directly in a put directory is placed there by its name, the directory of a
/// prefix included, and that its key is its path under the root.
#[test]
fn a_file_of_a_put_directory_is_placed_and_keyed_by_its_path() {
    let layout = layout();
    for (path, parent, name) in [
        ("cas/b/b1/n1/pack", "cas/b/b1/n1", "pack"),
        ("cas/b/pack", "cas/b", "pack"),
        ("data/in/x/y/z/pack", "data/in/x/y/z", "pack"),
    ] {
        let id = layout.file(Path::new(path)).unwrap();
        assert_eq!(id, (dir(parent), name.to_owned()), "{path}");
        assert_eq!(key_of(&id), path);
    }
}

/// Asserts that a file in no put directory (the root, a directory that leads to a prefix, one
/// outside the prefixes), an empty path, and a path that ends in `..` are placed nowhere.
#[test]
fn a_file_outside_the_put_directories_is_placed_nowhere() {
    let layout = layout();
    for path in [
        "",
        "pack",
        "cas/pack",
        "data/pack",
        "x/b/b1/n1/pack",
        "cas/b/..",
    ] {
        assert_eq!(layout.file(Path::new(path)), None, "{path:?}");
    }
}

/// Asserts that a file whose key would be over the 1024 bytes of a key is placed nowhere, and that
/// one whose key is exactly 1024 bytes is placed.
#[test]
fn a_file_whose_key_is_over_1024_bytes_is_placed_nowhere() {
    let layout = layout();
    let parent = format!(
        "cas/b/{}/{}/{}",
        "a".repeat(255),
        "b".repeat(255),
        "c".repeat(255)
    );
    let fits = "n".repeat(1024 - parent.len() - 1);
    let path = format!("{parent}/{fits}");
    assert_eq!(path.len(), 1024);
    let id = layout.file(Path::new(&path)).unwrap();
    assert_eq!(key_of(&id), path);
    let over = format!("{path}x");
    assert_eq!(layout.file(Path::new(&over)), None);
}

/// Asserts that `..`, `.` in the middle, an absolute path and a component that is not a key
/// component make a path no put directory, not watched and no file, wherever they are.
#[test]
fn a_path_with_a_parent_root_or_bad_component_is_placed_nowhere() {
    let layout = layout();
    for path in [
        "..",
        "../cas",
        "cas/../b",
        "cas/b/b1/../n1",
        "/",
        "/cas/b/b1/n1",
        "cas/b/b 1/n1",
        "cas/b/b1/n\t1",
        "cas/b/b1/n1/a\nb",
    ] {
        let path = Path::new(path);
        assert_eq!(layout.dir(path), None, "{path:?}");
        assert!(!layout.watched(path), "{path:?}");
        assert_eq!(layout.file(&path.join("pack")), None, "{path:?}");
    }
    let long = format!("cas/b/b1/n1/{}", "a".repeat(256));
    assert_eq!(layout.dir(Path::new(&long)), None);
    assert_eq!(layout.file(Path::new(&long)), None);
}

/// Asserts that a component that is not valid UTF-8 makes the path placed nowhere, at any depth,
/// as a directory and as a file.
#[test]
fn a_component_that_is_not_utf8_is_placed_nowhere() {
    let layout = layout();
    let bad = OsStr::from_bytes(b"p\xffck");
    for depth in 0..5 {
        let mut path = PathBuf::new();
        for part in ["cas", "b", "b1", "n1"].iter().take(depth) {
            path.push(part);
        }
        path.push(bad);
        assert_eq!(layout.dir(&path), None, "{path:?}");
        assert!(!layout.watched(&path), "{path:?}");
        assert_eq!(layout.file(&path), None, "{path:?}");
    }
}

/// Asserts that the directory of a prefix and a put directory that leads to another prefix hold a
/// prefix (the ingest never removes them), and that the put directories under them do not.
#[test]
fn the_directory_of_a_prefix_and_one_that_leads_to_one_hold_a_prefix() {
    let prefixes = ["cas/b/".to_owned(), "a/".to_owned(), "a/b/c/".to_owned()];
    let layout = Layout::new(&prefixes);
    let put = |path: &str| PutDir::new(path, &prefixes).unwrap();
    for path in ["cas/b", "a", "a/b", "a/b/c"] {
        assert!(layout.holds_prefix(&put(path)), "{path}");
    }
    for path in ["cas/b/b1", "cas/b/b1/n1", "a/x", "a/b/x", "a/b/c/d"] {
        assert!(!layout.holds_prefix(&put(path)), "{path}");
    }
}

/// Asserts that a name without `.part` is committed, whatever else it has.
#[test]
fn a_name_without_part_is_committed() {
    let (hex, _) = digest();
    for name in ["pack", "pack.partial", "part", ".part.x", "a.sha256-x"] {
        assert_eq!(name_of(name), Name::Committed, "{name}");
    }
    assert_eq!(name_of(&format!("pack.sha256-{hex}")), Name::Committed);
}

/// Asserts that `<name>.part` declares nothing, and neither does a bare `.part`.
#[test]
fn a_part_name_without_a_digest_is_part() {
    assert_eq!(name_of("pack.part"), Name::Part);
    assert_eq!(name_of(".part"), Name::Part);
    assert_eq!(name_of("pack.sha256-.part"), Name::Part);
}

/// Asserts that `<name>.sha256-<64 lower-case hex>.part` declares the digest for `<name>`.
#[test]
fn a_part_name_with_a_digest_declares_it() {
    let (hex, sha256) = digest();
    assert_eq!(
        name_of(&format!("pack.sha256-{hex}.part")),
        Name::Declares {
            name: "pack".to_owned(),
            sha256
        }
    );
}

/// Asserts that the marker of a name and a digest is `<name>.sha256-<64 lower-case hex>.part`,
/// spelled exactly, and that it is read back as the declaration of that digest for that name, a
/// name with dots in it included.
#[test]
fn the_marker_of_a_name_declares_its_digest_for_it() {
    let (hex, sha256) = digest();
    assert_eq!(marker_of("pack", sha256), format!("pack.sha256-{hex}.part"));
    for name in ["pack", "L0.bin", "a.sha256-x"] {
        assert_eq!(
            name_of(&marker_of(name, sha256)),
            Name::Declares {
                name: name.to_owned(),
                sha256
            }
        );
    }
}

/// Asserts that upper-case hex, 63 hex digits, 65 hex digits and non-hex characters in the digest
/// do not declare anything.
#[test]
fn a_digest_that_is_not_64_lower_case_hex_digits_declares_nothing() {
    let (hex, _) = digest();
    let upper = hex.to_uppercase();
    assert_ne!(upper, hex);
    for bad in [
        upper,
        hex[1..].to_owned(),
        format!("{hex}0"),
        "g".repeat(64),
    ] {
        assert_eq!(
            name_of(&format!("pack.sha256-{bad}.part")),
            Name::Part,
            "{bad}"
        );
    }
}

/// Asserts that a declaration whose base is empty or is not a component is only a part name.
#[test]
fn a_declaration_for_a_base_that_is_not_a_component_is_part() {
    let (hex, _) = digest();
    for base in ["", "a b", "a\tb", ".", ".."] {
        let name = format!("{base}.sha256-{hex}.part");
        assert_eq!(name_of(&name), Name::Part, "{name:?}");
    }
}

/// Asserts that a declaration whose base itself ends in `.part` is only a part name.
#[test]
fn a_declaration_for_a_part_name_is_part() {
    let (hex, _) = digest();
    assert_eq!(name_of(&format!("pack.part.sha256-{hex}.part")), Name::Part);
}

/// Asserts that a name with several `.sha256-` marks takes the last one for the digest and keeps
/// the earlier ones in the base.
#[test]
fn the_last_digest_mark_of_a_name_counts() {
    let (hex, sha256) = digest();
    let other = "0".repeat(64);
    assert_eq!(
        name_of(&format!("a.sha256-{other}.sha256-{hex}.part")),
        Name::Declares {
            name: format!("a.sha256-{other}"),
            sha256
        }
    );
    assert_eq!(
        name_of(&format!("a.sha256-{hex}.sha256-nothex.part")),
        Name::Part
    );
}
