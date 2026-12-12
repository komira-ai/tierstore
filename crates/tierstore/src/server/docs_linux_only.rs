//! The TOML files of the pages that load on Linux alone.
//!
//! A file that turns on what this release serves on Linux alone (the put directory, the `put`
//! params of an `fs` interface with `enabled = true`, which the FUSE frontend serves and the NFS
//! frontend does not yet) is found by what it says ([`turns_put_on`]), not by a mark of its fence
//! line, which the docs tools' fence reader would refuse. On Linux it must load like any
//! ```` ```toml ```` file; off Linux the loader must refuse it, and with exactly
//! [`OFF_LINUX_REFUSAL`]: a file it takes there means the page's word that it is Linux's alone is
//! stale, and any other refusal is a fault of the file that Linux would show too.

/// Whether the whole file `body` turns the put directory on: an `[[interface]]` entry whose
/// `params.put.enabled` is `true`. Text that is not TOML turns nothing on.
pub(super) fn turns_put_on(body: &str) -> bool {
    let Ok(file) = toml::from_str::<toml::Table>(body) else {
        return false;
    };
    let entries = file.get("interface").and_then(toml::Value::as_array);
    entries.is_some_and(|entries| {
        entries.iter().any(|entry| {
            let put = entry.get("params").and_then(|params| params.get("put"));
            put.and_then(|put| put.get("enabled"))
                .and_then(toml::Value::as_bool)
                == Some(true)
        })
    })
}

/// What the loader says off Linux of a file that turns the put directory on.
pub(super) const OFF_LINUX_REFUSAL: &str = "interface[1].params.put.enabled: the put directory is \
                                            served by the FUSE frontend (Linux) alone in this \
                                            release";

/// The problem with what the loader made of a whole file, or `None`: `loaded` is the loader's
/// answer, `linux_only` whether the file turns the put directory on ([`turns_put_on`]), and
/// `on_linux` whether this is Linux (`cfg!(target_os = "linux")` in the checker; both values in
/// the tests below).
pub(super) fn judged(
    loaded: Result<(), String>,
    linux_only: bool,
    on_linux: bool,
) -> Option<String> {
    match (loaded, linux_only && !on_linux) {
        (Ok(()), false) => None,
        (Err(why), false) => Some(format!("the loader refuses the file: {why}")),
        (Err(why), true) if why == OFF_LINUX_REFUSAL => None,
        (Err(why), true) => Some(format!(
            "the loader refuses the file that turns the put directory on off Linux, and not for \
             the put directory: {why}"
        )),
        (Ok(()), true) => Some(format!(
            "the loader takes the file that turns the put directory on off Linux, where it must \
             refuse it with: {OFF_LINUX_REFUSAL}"
        )),
    }
}

#[cfg(test)]
#[path = "docs_linux_only_tests.rs"]
mod tests;
