//! The saved index: what the holder of the cache directory writes of its index, so that a start
//! loads one file instead of reading every object's manifest.
//!
//! ```text
//! <path>/index                JSON lines: a header, one line for each entry, and an end line
//! <path>/index.<prefix>.new   the file being written by one cache, renamed to `index` once whole
//! ```
//!
//! The first line is `{"format":"tierstore-cache-index","version":1}`. Each line after it is one
//! entry, the least recently used first: `{"whole":{...}}` for an object of `obj/` (`hex`, `size`,
//! `tag`, `modified`, `origin` when it is `span`, and `seed`, the time of its data file when a scan
//! found it), or `{"extents":{...}}` for an entry by extents (`hex`, `key`, `size`, `tag`,
//! `modified` and `extents`, the filled ranges as `[offset, length]` pairs). The last line is
//! `{"end":{"entries":<n>,"sha256":"<hex>"}}`: the number of entry lines and the SHA-256 of every
//! byte before the end line. A line of a kind this release does not know is passed over, and a
//! field it does not know is ignored, so a later release can add either.
//!
//! The header also holds `stage`, the stamp of `.stage/` (device, inode, and the seconds and
//! nanoseconds of its last change) read before the entries were taken from the index. Every fill
//! and every keep of a whole object makes and removes a file in `.stage/`, and removes it only after
//! its object is in the index, so a fill whose object the file does not hold changes `.stage/`
//! after the stamp was read. A start that finds `.stage/` with another stamp knows that a fill
//! ran since, by this process after the write or by another (a release that does not write the
//! file, after a roll back), and does not load the file. A system whose times are coarse can give
//! `.stage/` the same time after a fill that ended within its granularity of the read: the object
//! of that fill is then not in the file, and the check behind the serving puts it in the index.
//!
//! The holder writes the file at a tick of its hold when the index changed since the last write
//! (an entry was added, removed or grew; a use alone is not a change) and the last write is at
//! least [`SAVE_EVERY_MS`] old, and once more as it gives the directory up: the end of
//! [`LocalCache::hold`], and the end of its writes when it hands the lock to a successor
//! (`handing.rs`), where nothing changes any more. It writes `index.<prefix>.new`, a name of its
//! own (the prefix of its staging files), and renames it to `index` if it still owns the directory.
//! Nothing is synced: a crash or a power cut leaves the last file whole, a file whose end line is
//! wrong, or a stamp that `.stage/` no longer has, and none of those is loaded. A write that fails
//! (a full disk) removes what it wrote, is said on stderr, and is tried again [`SAVE_EVERY_MS`]
//! later. A read-only cache writes nothing.
//!
//! A cache that holds the directory loads the file at its start, or at its take of the write role,
//! if the file is whole, of version 1, every line of it reads, and `.stage/` has the stamp it says
//! (looked at before `.stage/` is emptied); else it reads the directory as before (`layout::scan`,
//! `extents::scan`, or what changed since a read-only open, `rescan`). A cache that waits for the
//! lock loads the file whatever the stamp, without its entries by extents (it reads none): the
//! holder keeps changing the directory, and a read-only cache checks every hit against the files
//! anyway (`stream::open_believed`). An entry loaded is not trusted before its first use checks it
//! against its files (`loaded`), and a check of the whole directory runs behind the serving after
//! a load (`reconcile`): an object or an entry by extents that the file does not hold is added
//! there, and a loaded entry that no use checked yet is checked. A release that does not know the
//! file reads the directory as it always did and leaves the file where it is.
//!
//! A start that takes the lock and finds a file that reads but whose stamp `.stage/` no longer
//! has ([`behind`]: the holder was stopped before it wrote the file again, after a crash) reads
//! the directory before it returns, unless its caller runs [`LocalCache::hold`] and set
//! `CacheConfig::defer_take`: then it keeps the lock, opens read-only on the file as a cache
//! that waits for the lock does, and its first tick takes the write role with that lock, reading
//! the directory then. Nothing is written to the directory before that read, so no fill meets a
//! file that a fill of the crashed process left and the file does not hold.
//!
//! [`LocalCache::hold`]: super::LocalCache::hold

use std::io::{self, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::extents::map::ExtentMap;
use super::extents::table::Object;
use super::index::Index;
use super::layout::{Origin, Whole, is_digest, stage_dir};
use super::{Inner, locked};

/// The name of the file in the cache directory.
pub(super) const INDEX: &str = "index";

/// What the names of the files being written start with: `index.<prefix>.new`.
const INDEX_NEW: &str = "index.";

/// What the names of the files being written end with.
const NEW: &str = ".new";

/// What the header names the format.
const FORMAT: &str = "tierstore-cache-index";

/// The version this release writes and reads.
const VERSION: u32 = 1;

/// How long after a write of the file the next one may be, while the index keeps changing.
pub(super) const SAVE_EVERY_MS: u64 = 30_000;

/// The stamp of a directory: its device, its inode, and the seconds and nanoseconds of its last
/// change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct DirStamp(pub u64, pub u64, pub i64, pub i64);

/// The stamp of `.stage/` under `root`; none if it cannot be read.
pub(super) fn stage_stamp(root: &Path) -> Option<DirStamp> {
    let meta = std::fs::metadata(stage_dir(root)).ok()?;
    Some(DirStamp(
        meta.dev(),
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
    ))
}

/// The first line.
#[derive(Serialize, Deserialize)]
struct Header {
    format: String,
    version: u32,
    /// The stamp of `.stage/` when the entries were taken; none if it could not be read.
    #[serde(default)]
    stage: Option<DirStamp>,
}

/// An object of `obj/`, as a line holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct WholeLine {
    hex: String,
    size: u64,
    tag: String,
    modified: u64,
    #[serde(default, skip_serializing_if = "is_object")]
    origin: Origin,
    #[serde(default)]
    seed: u64,
}

/// Whether `origin` is the one a line leaves out.
fn is_object(origin: &Origin) -> bool {
    *origin == Origin::Object
}

/// An entry by extents, as a line holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ExtentsLine {
    hex: String,
    key: String,
    size: u64,
    tag: String,
    modified: u64,
    extents: Vec<[u64; 2]>,
}

/// The last line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct End {
    entries: u64,
    sha256: String,
}

/// One line after the header: one of the kinds, or none this release knows.
#[derive(Default, Serialize, Deserialize)]
struct Line {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    whole: Option<WholeLine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extents: Option<ExtentsLine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<End>,
}

/// One entry of the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Saved {
    /// An object of `obj/`.
    Whole(Whole),
    /// An entry by extents.
    Extents {
        hex: String,
        object: Object,
        map: ExtentMap,
    },
}

/// The name of the entry `saved`.
pub(super) fn name_of(saved: &Saved) -> &str {
    match saved {
        Saved::Whole(whole) => &whole.hex,
        Saved::Extents { hex, .. } => hex,
    }
}

/// Whether `saved` is an object of `obj/`.
pub(super) fn is_whole(saved: &Saved) -> bool {
    matches!(saved, Saved::Whole(_))
}

/// A file that reads whole.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct File {
    /// The stamp of `.stage/` it was written with.
    pub stage: Option<DirStamp>,
    /// Its entries, the least recently used first.
    pub entries: Vec<Saved>,
}

/// What a read of the file found.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Loaded {
    /// There is no file.
    Absent,
    /// The file reads whole.
    Read(File),
    /// The file is there and does not read, for the reason given.
    Ignored(String),
}

/// The entries of `index`, each with its place in the order of use, in no order: what is taken
/// under the lock of the index ([`in_order`] sorts them outside it).
pub(super) fn entries_of(index: &Index) -> Vec<(u64, Saved)> {
    let wholes = index.saved_wholes();
    let partials = index.extents_in_order();
    let mut all: Vec<(u64, Saved)> = Vec::with_capacity(wholes.len() + partials.len());
    all.extend(
        wholes
            .into_iter()
            .map(|(used, whole)| (used, Saved::Whole(whole))),
    );
    all.extend(
        partials
            .into_iter()
            .map(|(used, hex, object, map)| (used, Saved::Extents { hex, object, map })),
    );
    all
}

/// `entries`, the least recently used first.
pub(super) fn in_order(mut entries: Vec<(u64, Saved)>) -> Vec<Saved> {
    entries.sort_by_key(|(used, _)| *used);
    entries.into_iter().map(|(_, saved)| saved).collect()
}

/// The line of one entry.
fn line_of(saved: &Saved) -> Line {
    match saved {
        Saved::Whole(whole) => Line {
            whole: Some(WholeLine {
                hex: whole.hex.clone(),
                size: whole.size,
                tag: whole.tag.clone(),
                modified: whole.modified,
                origin: whole.origin,
                seed: whole.used,
            }),
            ..Line::default()
        },
        Saved::Extents { hex, object, map } => Line {
            extents: Some(ExtentsLine {
                hex: hex.clone(),
                key: object.key.clone(),
                size: object.size,
                tag: object.tag.clone(),
                modified: object.modified,
                extents: map.pairs(),
            }),
            ..Line::default()
        },
    }
}

/// The bytes of the file that holds `entries`, written with the stamp `stage` of `.stage/`.
///
/// # Errors
/// What the encoder said (it says nothing of these types).
pub(super) fn encode(stage: Option<DirStamp>, entries: &[Saved]) -> io::Result<Vec<u8>> {
    let mut text = Vec::new();
    let header = Header {
        format: FORMAT.to_owned(),
        version: VERSION,
        stage,
    };
    serde_json::to_writer(&mut text, &header).map_err(io::Error::other)?;
    text.push(b'\n');
    for saved in entries {
        serde_json::to_writer(&mut text, &line_of(saved)).map_err(io::Error::other)?;
        text.push(b'\n');
    }
    let end = Line {
        end: Some(End {
            entries: entries.len() as u64,
            sha256: hex::encode(Sha256::digest(&text)),
        }),
        ..Line::default()
    };
    serde_json::to_writer(&mut text, &end).map_err(io::Error::other)?;
    text.push(b'\n');
    Ok(text)
}

/// The name a cache whose staging files start with `prefix` writes the file under.
fn new_path(root: &Path, prefix: &str) -> PathBuf {
    root.join(format!("{INDEX_NEW}{prefix}{NEW}"))
}

/// Writes `text` as `<root>/index`, by a rename of `index.<prefix>.new`, if `owns` still says yes
/// just before the rename. Nothing is synced. What was written is removed if the write fails.
///
/// # Errors
/// What the system said; `PermissionDenied` if `owns` said no.
pub(super) fn write(
    root: &Path,
    prefix: &str,
    text: &[u8],
    owns: &dyn Fn() -> bool,
) -> io::Result<()> {
    let new = new_path(root, prefix);
    let written = std::fs::File::create(&new).and_then(|mut file| file.write_all(text));
    let renamed = written.and_then(|()| {
        if owns() {
            std::fs::rename(&new, root.join(INDEX))
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the cache no longer owns its directory",
            ))
        }
    });
    if renamed.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    renamed
}

/// Removes what a write of the file that did not end left in `root` (`index.<prefix>.new` of any
/// cache), and `index` itself if `all`: what a cache that holds the directory does when it starts,
/// and when it empties the directory of objects.
pub(super) fn remove_leftovers(root: &Path, all: bool) {
    let entries = std::fs::read_dir(root).into_iter().flatten().flatten();
    for entry in entries {
        let name = entry.file_name();
        let left = name
            .to_str()
            .is_some_and(|name| name.starts_with(INDEX_NEW) && name.ends_with(NEW));
        if left {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    if all {
        let _ = std::fs::remove_file(root.join(INDEX));
    }
}

/// Reads `<root>/index`.
pub(super) fn read(root: &Path) -> Loaded {
    match std::fs::read(root.join(INDEX)) {
        Ok(text) => decode(&text),
        Err(why) if why.kind() == io::ErrorKind::NotFound => Loaded::Absent,
        Err(why) => Loaded::Ignored(format!("it cannot be read: {why}")),
    }
}

/// What the bytes of a file hold, or why they are not loaded.
pub(super) fn decode(text: &[u8]) -> Loaded {
    match file_in(text) {
        Ok(file) => Loaded::Read(file),
        Err(why) => Loaded::Ignored(why),
    }
}

/// What `text` holds, or what is wrong with it.
fn file_in(text: &[u8]) -> Result<File, String> {
    let body = text
        .strip_suffix(b"\n")
        .ok_or("it does not end with a whole line")?;
    let last = body
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    let (before, end_line) = body.split_at(last);
    let end: Line = serde_json::from_slice(end_line).map_err(|_| "its last line does not read")?;
    let end = end.end.ok_or("its last line is not an end line")?;
    if hex::encode(Sha256::digest(before)) != end.sha256 {
        return Err("its end line does not say the SHA-256 of what is before it".to_owned());
    }
    let mut lines = before.split(|byte| *byte == b'\n');
    let header = lines.next().unwrap_or_default();
    let header: Header =
        serde_json::from_slice(header).map_err(|_| "its first line does not read")?;
    if header.format != FORMAT || header.version != VERSION {
        return Err(format!(
            "it is {} version {}, and this release reads {FORMAT} version {VERSION}",
            header.format, header.version
        ));
    }
    let mut entries = Vec::new();
    let mut counted = 0_u64;
    // The split after the newline that ends the last entry line is empty.
    for text in lines.filter(|line| !line.is_empty()) {
        counted += 1;
        let line: Line = serde_json::from_slice(text).map_err(|_| "a line does not read")?;
        if let Some(saved) = saved_of(line)? {
            entries.push(saved);
        }
    }
    if counted != end.entries {
        return Err(format!(
            "it has {counted} entry lines and says {}",
            end.entries
        ));
    }
    Ok(File {
        stage: header.stage,
        entries,
    })
}

/// The entry a line holds; none for a line of a kind this release does not know.
fn saved_of(line: Line) -> Result<Option<Saved>, String> {
    if let Some(whole) = line.whole {
        if !is_digest(&whole.hex) {
            return Err(format!("{:?} is not the name of an object", whole.hex));
        }
        return Ok(Some(Saved::Whole(Whole {
            hex: whole.hex,
            size: whole.size,
            tag: whole.tag,
            modified: whole.modified,
            origin: whole.origin,
            used: whole.seed,
        })));
    }
    if let Some(line) = line.extents {
        let map = ExtentMap::from_pairs(&line.extents, line.size).filter(|map| !map.is_empty());
        let (Some(map), true) = (map, is_digest(&line.hex)) else {
            return Err(format!("the entry by extents {:?} does not read", line.hex));
        };
        let object = Object {
            key: line.key,
            size: line.size,
            tag: line.tag,
            modified: line.modified,
        };
        return Ok(Some(Saved::Extents {
            hex: line.hex,
            object,
            map,
        }));
    }
    Ok(None)
}

/// The index of `entries`, in their order, each unverified (see `loaded`): `partials` says whether
/// the entries by extents are kept (a read-only cache keeps none, as its scan reads none).
pub(super) fn index_of(entries: Vec<Saved>, partials: bool) -> Index {
    let mut index = Index::default();
    for saved in entries {
        match saved {
            Saved::Whole(whole) => {
                // An entry by extents of the name is not kept beside the whole object, as the
                // scan keeps none.
                drop(index.extent_take(&whole.hex));
                index.insert_loaded(whole);
            }
            Saved::Extents { hex, object, map } => {
                if partials && index.get(&hex).is_none() {
                    index.extent_loaded(&hex, object, map);
                }
            }
        }
    }
    index
}

/// What a cache that holds the directory loads at its start or its take of the write role: the
/// entries of the file, if it reads whole and `.stage/` has the stamp `stage` it says (`stage` is
/// read before `.stage/` is emptied); else why it is not loaded.
pub(super) fn load_held(root: &Path, stage: Option<DirStamp>) -> Result<Vec<Saved>, String> {
    match read(root) {
        Loaded::Absent => Err("there is none".to_owned()),
        Loaded::Ignored(why) => Err(why),
        Loaded::Read(file) if file.stage.is_some() && file.stage == stage => Ok(file.entries),
        Loaded::Read(_) => Err("a fill ran since it was written".to_owned()),
    }
}

/// Whether the directory at `root` has a saved index that reads but that [`load_held`] does not
/// load, as a fill ran since it was written: what a cache whose holder was stopped without its
/// last write of the file finds. A read-only open loads such a file ([`read`]).
pub(super) fn behind(root: &Path) -> bool {
    let stage = stage_stamp(root);
    matches!(read(root), Loaded::Read(file) if file.stage.is_none() || file.stage != stage)
}

/// When the file was last written and what the index was then, for [`Inner::save_index`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Written {
    /// The cache's clock at the last write, or the last try, in milliseconds; none before the
    /// first.
    pub at: Option<u64>,
    /// [`Index::stamp`] at the last write.
    pub stamp: u64,
    /// The stamp of `.stage/` the file was written with, or loaded with: a file whose stamp
    /// `.stage/` no longer has is not loaded, so a change of `.stage/` is a change to write.
    pub stage: Option<DirStamp>,
    /// Whether the cache wrote the file as it handed its lock over: it writes it once only, as
    /// the successor holds the directory from then on.
    pub handed: bool,
}

impl Inner {
    /// Writes the saved index if it is due (see the module docs), or now if `force`. A cache that
    /// is read-only writes nothing.
    pub(super) fn save_index(&self, force: bool) {
        if self.read_write() {
            self.write_index(force, self.generation());
        }
    }

    /// The write of the saved index of a cache that handed its lock over and whose writes have
    /// ended: nothing changes the directory any more, and the successor loads the file at its
    /// take of the write role. A cache that handed no lock over writes nothing, and one that wrote
    /// it at the hand-over does not write it again (its writes are waited for once more when the
    /// successor is gone, when the directory may be the successor's).
    pub(super) fn save_index_handed(&self) {
        if !self.handed_a_lock() || std::mem::replace(&mut locked(&self.saved).handed, true) {
            return;
        }
        let generation = self.generation();
        self.write_index(true, generation);
    }

    /// The write itself, if the index changed since the last write and the last write is old
    /// enough or `force`; the rename only if the generation is still `generation`.
    fn write_index(&self, force: bool, generation: u64) {
        let now = self.clock.now();
        let mut written = locked(&self.saved);
        let root = &self.config.path;
        // Read before the entries are taken: see the module docs.
        let stage = stage_stamp(root);
        let (entries, stamp) = {
            let index = locked(&self.index);
            let stamp = index.stamp();
            let changed = written.at.is_none() || stamp != written.stamp || stage != written.stage;
            let waited = written
                .at
                .is_none_or(|at| now.saturating_sub(at) >= SAVE_EVERY_MS);
            if !(changed && (force || waited)) {
                return;
            }
            (entries_of(&index), stamp)
        };
        let owns = || self.generation() == generation;
        let entries = in_order(entries);
        let wrote =
            encode(stage, &entries).and_then(|text| write(root, &self.stage_prefix, &text, &owns));
        match wrote {
            Ok(()) => {
                written.at = Some(now);
                written.stamp = stamp;
                written.stage = stage;
            }
            Err(why) => {
                // Tried again once the wait is over, not at every tick.
                written.at = Some(now);
                tracing::warn!("tierstore: local cache: the saved index was not written: {why}");
            }
        }
    }
}

#[cfg(test)]
#[path = "saved_index_tests.rs"]
mod tests;
