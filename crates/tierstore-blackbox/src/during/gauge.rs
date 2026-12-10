//! The kernel's count of the requests of a FUSE connection that wait for an answer: those no
//! server has read, and those a server read and did not answer. It is the file `waiting` of the
//! connection's directory under the FUSE control file system (`/sys/fs/fuse/connections/<n>/`),
//! where `<n>` is the minor number of the mount's device, which `/proc/self/mountinfo` names
//! without a request to the mount (a stat of a mount nobody reads would wait with it).

use std::path::Path;

/// The directory of the FUSE control file system.
pub const CONNECTIONS: &str = "/sys/fs/fuse/connections";

/// The mount table of the process's mount namespace.
pub const MOUNTINFO: &str = "/proc/self/mountinfo";

/// A path of the mount table with its escapes (`\040` for a space, and the like) undone.
fn unescaped(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let octal = bytes
            .get(i + 1..i + 4)
            .filter(|digits| bytes[i] == b'\\' && digits.iter().all(|d| (b'0'..=b'7').contains(d)))
            .map(|digits| digits.iter().fold(0u32, |n, d| n * 8 + u32::from(d - b'0')));
        match octal.and_then(|n| u8::try_from(n).ok()) {
            Some(byte) => {
                out.push(byte);
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The connection number of the FUSE mount at `mountpoint` in the mount table `mountinfo`: the
/// minor number of the last (the topmost) mount there whose type is FUSE's; none when there is
/// none.
#[must_use]
pub fn connection_of(mountinfo: &str, mountpoint: &Path) -> Option<u32> {
    let want = mountpoint.to_string_lossy();
    mountinfo
        .lines()
        .filter_map(|line| {
            let (mount, after) = line.split_once(" - ")?;
            let fields: Vec<&str> = mount.split(' ').collect();
            let (device, point) = (fields.get(2)?, fields.get(4)?);
            let fuse = after.split(' ').next()?.starts_with("fuse");
            (fuse && unescaped(point) == want)
                .then(|| device.split_once(':')?.1.parse().ok())
                .flatten()
        })
        .next_back()
}

/// The count of `waiting` of the connection `number` under the control file system at
/// `connections`.
///
/// # Errors
/// Text: the file cannot be read, or is not a count.
pub fn waiting_in(connections: &Path, number: u32) -> Result<u64, String> {
    let path = connections.join(number.to_string()).join("waiting");
    let text =
        std::fs::read_to_string(&path).map_err(|why| format!("{}: {why}", path.display()))?;
    text.trim()
        .parse()
        .map_err(|_| format!("{}: {text:?} is not a count", path.display()))
}

#[cfg(test)]
#[path = "gauge_tests.rs"]
mod tests;
