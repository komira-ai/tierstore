//! The file of the saved index: what it holds, what is not loaded, and when a cache writes it.

use super::super::extents::map::ExtentMap;
use super::super::extents::table::Object;
use super::super::layout::{Whole, stage_dir};
use super::super::testing::{Rig, until};
use super::{
    DirStamp, File, INDEX, Loaded, SAVE_EVERY_MS, Saved, decode, encode, entries_of, in_order,
    index_of, load_held, read, remove_leftovers, stage_stamp, write,
};

/// A 64-digit name that starts with `first`.
fn hex_of(first: &str) -> String {
    format!("{first}{}", "0".repeat(64 - first.len()))
}

/// An object of `size` bytes named `hex_of(first)`.
fn whole(first: &str, size: u64) -> Saved {
    Saved::Whole(Whole {
        hex: hex_of(first),
        size,
        tag: format!("\"tag-{first}\""),
        modified: 1_790_000_000_000,
        used: 7,
    })
}

/// An entry by extents named `hex_of(first)` of a 100-byte object with the ranges `pairs`.
fn extents(first: &str, pairs: &[[u64; 2]]) -> Saved {
    Saved::Extents {
        hex: hex_of(first),
        object: Object {
            key: format!("bucket/{first}"),
            size: 100,
            tag: "\"obj\"".to_owned(),
            modified: 5,
        },
        map: ExtentMap::from_pairs(pairs, 100).unwrap(),
    }
}

/// A stamp to write.
const STAMP: DirStamp = DirStamp(1, 2, 3, 4);

/// The text of a file of `lines` (each a line without its newline) with a right end line.
fn file_of(lines: &[&str]) -> Vec<u8> {
    let mut text = Vec::new();
    for line in lines {
        text.extend_from_slice(line.as_bytes());
        text.push(b'\n');
    }
    let entries = lines.len().saturating_sub(1);
    let sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&text));
    text.extend_from_slice(
        format!(r#"{{"end":{{"entries":{entries},"sha256":"{sha}"}}}}"#).as_bytes(),
    );
    text.push(b'\n');
    text
}

/// What `text` reads as, if it is not loaded.
fn ignored(text: &[u8]) -> String {
    match decode(text) {
        Loaded::Ignored(why) => why,
        other => panic!("loaded: {other:?}"),
    }
}

/// Asserts that a file holds its objects and entries by extents, in order, with the stamp it was
/// written with.
#[test]
fn a_file_reads_back_what_was_written() {
    let entries = vec![
        whole("aa", 3),
        extents("cc", &[[0, 10], [50, 5]]),
        whole("bb", 9),
    ];
    let text = encode(Some(STAMP), &entries).unwrap();
    let file = File {
        stage: Some(STAMP),
        entries,
    };
    assert_eq!(decode(&text), Loaded::Read(file));
    let empty = encode(None, &[]).unwrap();
    let file = File {
        stage: None,
        entries: Vec::new(),
    };
    assert_eq!(decode(&empty), Loaded::Read(file));
}

/// Asserts that the bytes this release writes of an object and of an entry by extents are the
/// lines the release before it wrote (an object line leaves `origin` out), so that either release
/// reads the other's file: the header, one line for each entry in order, and the end line.
#[test]
fn the_file_is_written_in_the_format_of_the_release_before() {
    let (aa, bb) = (hex_of("aa"), hex_of("bb"));
    let header = r#"{"format":"tierstore-cache-index","version":1,"stage":[1,2,3,4]}"#;
    let object = format!(
        r#"{{"whole":{{"hex":"{aa}","size":3,"tag":"\"tag-aa\"","modified":1790000000000,"seed":7}}}}"#
    );
    let partial = format!(
        r#"{{"extents":{{"hex":"{bb}","key":"bucket/bb","size":100,"tag":"\"obj\"","modified":5,"extents":[[0,10],[50,5]]}}}}"#
    );
    let entries = vec![whole("aa", 3), extents("bb", &[[0, 10], [50, 5]])];
    let text = encode(Some(STAMP), &entries).unwrap();
    assert_eq!(text, file_of(&[header, &object, &partial]));
    let Loaded::Read(file) = decode(&file_of(&[header, &object, &partial])) else {
        panic!("not loaded");
    };
    assert_eq!(file.entries, entries);
}

/// Asserts that a file of objects only, as this release wrote it before it kept entries by
/// extents again, loads whole with its objects in their order, and that an object of origin `span`
/// (an entry that is no more kept) is passed over and is not in the index.
#[test]
fn a_file_of_objects_only_loads_and_an_object_of_origin_span_is_passed_over() {
    let header = r#"{"format":"tierstore-cache-index","version":1,"stage":[1,2,3,4]}"#;
    let line = |hex: &str, more: &str| {
        format!(r#"{{"whole":{{"hex":"{hex}","size":3,"tag":"t","modified":2{more},"seed":4}}}}"#)
    };
    let (aa, bb, cc) = (hex_of("aa"), hex_of("bb"), hex_of("cc"));
    let only = file_of(&[header, &line(&aa, ""), &line(&cc, r#","origin":"object""#)]);
    let kept = |hex: &str| {
        Saved::Whole(Whole {
            hex: hex.to_owned(),
            size: 3,
            tag: "t".to_owned(),
            modified: 2,
            used: 4,
        })
    };
    let Loaded::Read(file) = decode(&only) else {
        panic!("not loaded");
    };
    assert_eq!(file.entries, vec![kept(&aa), kept(&cc)]);
    assert_eq!(file.stage, Some(DirStamp(1, 2, 3, 4)));
    let with_span = file_of(&[
        header,
        &line(&aa, ""),
        &line(&bb, r#","origin":"span""#),
        &line(&cc, ""),
    ]);
    let Loaded::Read(file) = decode(&with_span) else {
        panic!("not loaded");
    };
    assert_eq!(file.entries, vec![kept(&aa), kept(&cc)]);
    let index = index_of(file.entries, true);
    assert_eq!(index.len(), 2);
    assert!(index.get(&bb).is_none());
}

/// Asserts (T13) that a file cut short, one whose end line does not say the SHA-256 of what is
/// before it, one whose end line says another number of entries, and one with no end line are
/// not loaded, each with its reason.
#[test]
fn a_torn_or_changed_file_is_not_loaded() {
    let text = encode(Some(STAMP), &[whole("aa", 3), whole("bb", 4)]).unwrap();
    let cut = &text[..text.len() - 1];
    assert_eq!(ignored(cut), "it does not end with a whole line");
    let cut = &text[..text.len() / 2];
    assert!(matches!(decode(cut), Loaded::Ignored(_)));
    let mut changed = text.clone();
    let at = changed.iter().position(|byte| *byte == b'3').unwrap();
    changed[at] = b'5';
    assert_eq!(
        ignored(&changed),
        "its end line does not say the SHA-256 of what is before it"
    );
    let header = r#"{"format":"tierstore-cache-index","version":1}"#;
    let line = format!(
        r#"{{"whole":{{"hex":"{}","size":1,"tag":"t","modified":0}}}}"#,
        hex_of("aa")
    );
    let mut miscounted = file_of(&[header, &line]);
    let sha = String::from_utf8(miscounted.clone()).unwrap();
    let sha = sha.replace(r#""entries":1"#, r#""entries":2"#);
    miscounted = sha.into_bytes();
    assert_eq!(ignored(&miscounted), "it has 1 entry lines and says 2");
    let no_end = format!("{header}\n{line}\n");
    assert_eq!(
        ignored(no_end.as_bytes()),
        "its last line is not an end line"
    );
    assert_eq!(ignored(b"\n"), "its last line does not read");
}

/// Asserts (T13) that a header of another version or format, or one that does not read, and a
/// line that does not read or names no object, are not loaded.
#[test]
fn a_file_of_another_version_or_with_a_bad_line_is_not_loaded() {
    let v2 = file_of(&[r#"{"format":"tierstore-cache-index","version":2}"#]);
    assert_eq!(
        ignored(&v2),
        "it is tierstore-cache-index version 2, and this release reads tierstore-cache-index \
         version 1"
    );
    let other = file_of(&[r#"{"format":"other","version":1}"#]);
    assert!(ignored(&other).starts_with("it is other version 1"));
    assert_eq!(
        ignored(&file_of(&["not json"])),
        "its first line does not read"
    );
    let header = r#"{"format":"tierstore-cache-index","version":1}"#;
    assert_eq!(ignored(&file_of(&[header, "{"])), "a line does not read");
    let short = r#"{"whole":{"hex":"abc","size":1,"tag":"t","modified":0}}"#;
    assert_eq!(
        ignored(&file_of(&[header, short])),
        "\"abc\" is not the name of an object"
    );
    let hex = hex_of("aa");
    let empty = format!(
        r#"{{"extents":{{"hex":"{hex}","key":"k","size":10,"tag":"t","modified":0,"extents":[]}}}}"#
    );
    assert_eq!(
        ignored(&file_of(&[header, &empty])),
        format!("the entry by extents {hex:?} does not read")
    );
    let past = format!(
        r#"{{"extents":{{"hex":"{hex}","key":"k","size":10,"tag":"t","modified":0,"extents":[[5,9]]}}}}"#
    );
    assert!(matches!(
        decode(&file_of(&[header, &past])),
        Loaded::Ignored(_)
    ));
}

/// Asserts that a line of a kind this release does not know is passed over, and a field it does
/// not know is ignored: what a later release may add.
#[test]
fn a_later_release_may_add_lines_and_fields() {
    let header = r#"{"format":"tierstore-cache-index","version":1,"written_by":"later"}"#;
    let hex = hex_of("aa");
    let line = format!(
        r#"{{"whole":{{"hex":"{hex}","size":3,"tag":"t","modified":2,"seed":4,"more":true}}}}"#
    );
    let text = file_of(&[header, r#"{"tombstone":{"hex":"x"}}"#, &line]);
    let Loaded::Read(file) = decode(&text) else {
        panic!("not loaded");
    };
    let whole = Whole {
        hex,
        size: 3,
        tag: "t".to_owned(),
        modified: 2,
        used: 4,
    };
    assert_eq!(file.entries, vec![Saved::Whole(whole)]);
    assert_eq!(file.stage, None);
}

/// Asserts the reads of the file in a directory: none there, one that reads, one that cannot be
/// read (a directory at its name).
#[test]
fn a_read_says_whether_there_is_a_file() {
    let rig = Rig::new("tscache-index-read");
    let root = &rig.config.path;
    assert_eq!(read(root), Loaded::Absent);
    write(
        root,
        "p",
        &encode(None, &[whole("aa", 1)]).unwrap(),
        &|| true,
    )
    .unwrap();
    assert!(matches!(read(root), Loaded::Read(_)));
    std::fs::remove_file(root.join(INDEX)).unwrap();
    std::fs::create_dir(root.join(INDEX)).unwrap();
    assert!(matches!(read(root), Loaded::Ignored(why) if why.starts_with("it cannot be read")));
}

/// Asserts that a write renames a file of the writer's own name into place, that a writer that
/// no longer owns the directory renames nothing and leaves no file of its own, and that what a
/// write that did not end left is removed (and the file itself, when asked).
#[test]
fn a_write_is_a_rename_of_the_writers_own_file() {
    let rig = Rig::new("tscache-index-write");
    let root = &rig.config.path;
    let first = encode(None, &[whole("aa", 1)]).unwrap();
    write(root, "one", &first, &|| true).unwrap();
    assert_eq!(std::fs::read(root.join(INDEX)).unwrap(), first);
    assert!(!root.join("index.one.new").exists());
    let second = encode(None, &[whole("bb", 2)]).unwrap();
    let refused = write(root, "two", &second, &|| false).unwrap_err();
    assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(std::fs::read(root.join(INDEX)).unwrap(), first);
    assert!(!root.join("index.two.new").exists());
    std::fs::write(root.join("index.three.new"), b"half").unwrap();
    std::fs::write(root.join("index.keep"), b"other").unwrap();
    remove_leftovers(root, false);
    assert!(!root.join("index.three.new").exists());
    assert!(root.join("index.keep").exists());
    assert!(root.join(INDEX).exists());
    remove_leftovers(root, true);
    assert!(!root.join(INDEX).exists());
    let missing = rig.dir.path().join("gone");
    assert!(write(&missing, "p", &first, &|| true).is_err());
}

/// Asserts that a cache that holds the directory loads the file only if `.stage/` has the stamp
/// the file says, and says why not otherwise.
#[test]
fn a_holder_loads_the_file_only_with_the_stamp_of_the_stage() {
    let rig = Rig::new("tscache-index-stamp");
    let root = &rig.config.path;
    let now = stage_stamp(root);
    assert!(now.is_some());
    assert_eq!(load_held(root, now), Err("there is none".to_owned()));
    let entries = vec![whole("aa", 1)];
    write(root, "p", &encode(now, &entries).unwrap(), &|| true).unwrap();
    assert_eq!(load_held(root, now), Ok(entries.clone()));
    assert_eq!(
        load_held(root, Some(STAMP)),
        Err("a fill ran since it was written".to_owned())
    );
    assert_eq!(
        load_held(root, None),
        Err("a fill ran since it was written".to_owned())
    );
    write(root, "p", &encode(None, &entries).unwrap(), &|| true).unwrap();
    assert_eq!(
        load_held(root, None),
        Err("a fill ran since it was written".to_owned())
    );
    std::fs::write(root.join(INDEX), b"x").unwrap();
    assert_eq!(
        load_held(root, now),
        Err("it does not end with a whole line".to_owned())
    );
    assert_eq!(stage_stamp(&rig.dir.path().join("none")), None);
    assert!(stage_dir(root).is_dir());
}

/// Asserts that the index of a file keeps the order of the file, marks every entry unverified,
/// keeps an object whole over an entry by extents of the same name (either way round), and keeps
/// no entry by extents when asked not to.
#[test]
fn the_index_of_a_file_is_unverified_and_in_its_order() {
    let entries = vec![
        whole("aa", 3),
        extents("bb", &[[0, 10]]),
        extents("cc", &[[0, 10]]),
        whole("cc", 100),
        whole("bb", 100),
        extents("aa", &[[0, 10]]),
    ];
    let index = index_of(entries.clone(), true);
    assert_eq!(index.len(), 3);
    assert_eq!(index.partials.len(), 0);
    let oldest: Vec<String> = index
        .oldest_first()
        .into_iter()
        .map(|(hex, _)| hex)
        .collect();
    assert_eq!(oldest, vec![hex_of("aa"), hex_of("cc"), hex_of("bb")]);
    let mut names = index.unverified_names();
    names.sort();
    assert_eq!(names, vec![hex_of("aa"), hex_of("bb"), hex_of("cc")]);
    let index = index_of(vec![whole("aa", 3), extents("bb", &[[0, 10]])], true);
    assert_eq!(index.partials.unverified_names(), vec![hex_of("bb")]);
    assert_eq!(in_order(entries_of(&index)).len(), 2);
    let read_only = index_of(vec![whole("aa", 3), extents("bb", &[[0, 10]])], false);
    assert_eq!((read_only.len(), read_only.partials.len()), (1, 0));
}

/// Asserts when a cache that holds the directory writes the file: at its first tick after a
/// start that read the directory, not again while nothing changes (a use is no change), at a tick
/// once the index changed and `SAVE_EVERY_MS` passed since the last write, not before, and at once
/// when forced.
#[tokio::test]
async fn the_holder_writes_the_file_when_it_changed_and_the_wait_is_over() {
    let rig = Rig::new("tscache-index-due");
    let root = rig.config.path.clone();
    let keep = |key: &'static str| {
        let rig = &rig;
        async move {
            rig.put(key, key.as_bytes()).await;
            let _ = rig.get(key).await.unwrap();
            // The fill's staging file is gone: `.stage/` changes no more.
            until("the stage is empty", || rig.staged_files() == 0).await;
        }
    };
    keep("cas/b/one").await;
    let modified = || std::fs::read(root.join(INDEX)).ok();
    assert_eq!(modified(), None);
    rig.cache.tick().unwrap();
    let first = modified().unwrap();
    rig.cache.tick().unwrap();
    assert_eq!(modified().unwrap(), first);
    // A use is not a change, however long after the write.
    let _ = rig.get("cas/b/one").await.unwrap();
    rig.clock.advance(SAVE_EVERY_MS);
    rig.cache.tick().unwrap();
    assert_eq!(modified().unwrap(), first);
    // A change after the wait is written at the next tick.
    keep("cas/b/two").await;
    rig.cache.tick().unwrap();
    let second = modified().unwrap();
    assert_ne!(second, first);
    let Loaded::Read(file) = read(&root) else {
        panic!("not read");
    };
    assert_eq!(file.entries.len(), 2);
    // A change within the wait is not, until the wait is over.
    keep("cas/b/three").await;
    rig.clock.advance(SAVE_EVERY_MS - 1);
    rig.cache.tick().unwrap();
    assert_eq!(modified().unwrap(), second);
    rig.clock.advance(1);
    rig.cache.tick().unwrap();
    let third = modified().unwrap();
    assert_ne!(third, second);
    keep("cas/b/four").await;
    rig.cache.inner.save_index(true);
    assert_ne!(modified().unwrap(), third);
}

/// Asserts (T13) that a write that fails is tried again only once the wait is over, and that a
/// read-only cache writes nothing.
#[tokio::test]
async fn a_failed_write_waits_and_a_read_only_cache_writes_nothing() {
    let rig = Rig::new("tscache-index-fail");
    let root = rig.config.path.clone();
    std::fs::create_dir(root.join(INDEX)).unwrap();
    std::fs::create_dir(root.join(INDEX).join("x")).unwrap();
    rig.cache.tick().unwrap();
    assert!(root.join(INDEX).is_dir());
    std::fs::remove_dir_all(root.join(INDEX)).unwrap();
    rig.cache.tick().unwrap();
    assert!(!root.join(INDEX).exists());
    rig.clock.advance(SAVE_EVERY_MS);
    rig.cache.tick().unwrap();
    assert!(root.join(INDEX).is_file());
    std::fs::remove_file(root.join(INDEX)).unwrap();
    let holder = rig.locked();
    let reader = rig.locked();
    assert_eq!(reader.mode(), super::super::Mode::ReadOnly);
    reader.inner.save_index(true);
    reader.inner.save_index_handed();
    assert!(!root.join(INDEX).exists());
    drop(holder);
}
