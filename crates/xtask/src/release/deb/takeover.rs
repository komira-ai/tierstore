//! The files that hand steps placed on hosts before the package provided the same things itself,
//! and the part of the `postinst` ([`super::postinst`]) that removes them.
//!
//! Each entry of [`HAND_FILES`] is one path in `/etc/systemd/system` and the exact text an earlier
//! hand-placed file held there. The package now provides what each one did: its own slice drop-in
//! sets the same CPU weight, its template has the guard's `Wants=` and `After=` lines, its own
//! `tierstore-guard.service` runs the guard, and its cache volume's unit takes over the cache
//! mount, the loop device's direct I/O and the template's order on them. On `configure`, the
//! `postinst` removes the file at each path below `$DPKG_ROOT` when it is a regular file that holds
//! exactly the known bytes, compared byte for byte with `cmp`. A file that holds any other bytes is
//! left in place and its SHA-256 digest is named in the install's output; a link or anything else
//! that is not a regular file is left and named; a path with nothing at it is passed over; a file
//! that cannot be removed is left and named. None of them fails the install: every such file says
//! what the package says, or orders the same units, so a host where one stays runs as it did. No
//! file is edited or replaced, and no directory or link is removed (a `.wants` link that an enable
//! of a removed unit made is left). The removals come before the script's `systemctl
//! daemon-reload`, which then reads the units without them.
//!
//! The guard unit's text has three values of the host's own: the nft program and the family and
//! name of the guard's table. The script takes them from the file, the program from its one
//! `ExecStart=` line (`<nft> -f /etc/tierstore/guard.nft`) and the family and table from its
//! `ExecStop=` line (`-<nft> delete table <family> <table>`, after the same program), holds them to
//! their forms (an absolute path of letters, digits and `._/+-`; `inet`, `ip` or `ip6`; a letter or
//! `_` and then letters, digits and `_`), and compares the whole file with the text
//! [`guard_unit_text`] builds from them. A value that is missing or not of its form, as an
//! `ExecStop=` line with no `-`, another family, a table name with a space or a second line of
//! either, leaves the file as one of other bytes.
//!
//! The first comment lines of the texts are part of the bytes matched: they are kept as the files
//! held them, the names of the scripts that wrote them included.

/// What the `postinst` compares a hand-placed file with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    /// The exact text.
    Text(&'static str),
    /// The guard unit's text, [`guard_unit_text`] of the values the file names.
    GuardUnit,
}

/// One file a hand step placed: its absolute path on the host and the text it held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandFile {
    /// The path, below `$DPKG_ROOT`.
    pub path: &'static str,
    /// The text that marks it as the hand step's.
    pub known: Known,
}

/// The slice drop-in an earlier hand step placed, which the package's own
/// `system-tierstore.slice.d/10-cpu-weight.conf` replaces with the same weight.
const SLICE_RESERVATION: &str = r#"# system-tierstore.slice.d/storage-reservation.conf, written by swfs_node.sh --step reserve (tools/held/seaweedfs): the memory and CPU weight of
# the storage services (deploy/seaweedfs/README.md, "Memory and CPU for the storage services").
[Slice]
CPUWeight=1000
"#;

/// The loop device's direct-I/O unit an earlier hand step placed, which the cache volume's unit
/// replaces (it attaches the image with direct I/O itself).
const CACHE_DIO: &str = r"# tierstore-cache-dio: puts the loop device under the tierstore cache in direct-I/O mode at every boot. A buffered loop turns
# O_DIRECT cache writes into page-cache writes and stalls fdatasync; with direct I/O on, the loop writes reach the SSD.
# Placed by tierstore's L2 rollout (dio_node.sh); its rollback removes it. The stop-gap until the cache has its own partition.
[Unit]
Description=tierstore cache loop device in direct-I/O mode
Requires=var-lib-tierstore\x2dcache.mount
After=var-lib-tierstore\x2dcache.mount
Before=tierstore@a.service tierstore@b.service tierstore-fs@a.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/sbin/losetup --direct-io=on /dev/disk/by-loop-ref/\\x2fvar\\x2flib\\x2ftierstore-cache.img

[Install]
WantedBy=var-lib-tierstore\x2dcache.mount
";

/// The template's guard drop-in an earlier hand step placed: the template has both lines.
const GUARD_DROP_IN: &str = r"# Written by tierstore_adopt.sh: every tierstore@ instance wants the nft guard and starts after it.
[Unit]
Wants=tierstore-guard.service
After=tierstore-guard.service
";

/// The template's cache mount drop-in an earlier hand step placed, which the template's order on
/// the cache volume's unit replaces.
const CACHE_MOUNT_DROP_IN: &str = r"[Unit]
RequiresMountsFor=/var/lib/tierstore-cache
Requires=var-lib-tierstore\x2dcache.mount
After=var-lib-tierstore\x2dcache.mount
";

/// The files the `postinst` removes when they hold their known text, sorted by path. The hand
/// mount unit of the cache, `var-lib-tierstore\x2dcache.mount`, is not among them: no text of it
/// is known.
pub const HAND_FILES: &[HandFile] = &[
    HandFile {
        path: "/etc/systemd/system/system-tierstore.slice.d/storage-reservation.conf",
        known: Known::Text(SLICE_RESERVATION),
    },
    HandFile {
        path: "/etc/systemd/system/tierstore-cache-dio.service",
        known: Known::Text(CACHE_DIO),
    },
    HandFile {
        path: "/etc/systemd/system/tierstore-guard.service",
        known: Known::GuardUnit,
    },
    HandFile {
        path: "/etc/systemd/system/tierstore@.service.d/10-guard.conf",
        known: Known::Text(GUARD_DROP_IN),
    },
    HandFile {
        path: "/etc/systemd/system/tierstore@.service.d/20-cache-mount.conf",
        known: Known::Text(CACHE_MOUNT_DROP_IN),
    },
];

/// The text an earlier hand-placed guard unit held, for the nft program `nft` (an absolute path)
/// and the guard's table `table` of the family `family`.
pub fn guard_unit_text(nft: &str, family: &str, table: &str) -> String {
    format!(
        "# Written by tierstore_adopt.sh: the nft guard tierstore.service's drop-in ran, as a unit of its own, so that an instance of
# tierstore@.service that stops in a hand-off leaves it in place. tierstore@.service.d/10-guard.conf wants it.
[Unit]
Description=nft guard of tierstore (/etc/tierstore/guard.nft)

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart={nft} -f /etc/tierstore/guard.nft
ExecStop=-{nft} delete table {family} {table}

[Install]
WantedBy=multi-user.target
"
    )
}

/// The delimiter of the here-documents that hold the known texts in the script.
pub const DELIMITER: &str = "TIERSTORE_KNOWN";

/// The shell functions of the removal, defined before the script acts.
const FUNCTIONS: &str = r#"# The files earlier hand steps placed, which the package now provides itself: each is removed only
# when it is a regular file that holds exactly the known bytes; any other is left and named.
tierstore_left() {
    echo "tierstore: left $1 in place: $2"
}
tierstore_regular() {
    if [ -L "$DPKG_ROOT$1" ] || { [ -e "$DPKG_ROOT$1" ] && [ ! -f "$DPKG_ROOT$1" ]; }; then
        tierstore_left "$1" "it is not a regular file"
        return 1
    fi
    [ -f "$DPKG_ROOT$1" ]
}
tierstore_other() {
    tierstore_digest=$(sha256sum < "$DPKG_ROOT$1") || tierstore_digest=unreadable
    tierstore_left "$1" "it holds other bytes than the known text, sha256 ${tierstore_digest%% *}"
}
tierstore_judge() {
    if cmp -s - "$DPKG_ROOT$1"; then
        if rm -f -- "$DPKG_ROOT$1"; then
            echo "tierstore: removed $1, which held the text an earlier hand-placed file held"
        else
            tierstore_left "$1" "it could not be removed"
        fi
    else
        tierstore_other "$1"
    fi
}
tierstore_take() {
    if tierstore_regular "$1"; then
        tierstore_judge "$1"
    fi
}
tierstore_guard_values() {
    case $tierstore_nft in /?*) ;; *) return 1 ;; esac
    case $tierstore_nft in *[![:alnum:]._/+-]*) return 1 ;; esac
    case $tierstore_family in inet | ip | ip6) ;; *) return 1 ;; esac
    case $tierstore_table in [[:alpha:]_]*) ;; *) return 1 ;; esac
    case $tierstore_table in *[![:alnum:]_]*) return 1 ;; esac
}
tierstore_take_guard() {
    if tierstore_regular "$1"; then
        tierstore_nft=$(sed -n 's|^ExecStart=\(.*\) -f /etc/tierstore/guard\.nft$|\1|p' "$DPKG_ROOT$1") || tierstore_nft=
        tierstore_stop=$(sed -n 's|^ExecStop=-||p' "$DPKG_ROOT$1") || tierstore_stop=
        tierstore_rest=${tierstore_stop#"$tierstore_nft delete table "}
        tierstore_family=${tierstore_rest%% *}
        tierstore_table=${tierstore_rest#* }
        if tierstore_guard_values; then
            tierstore_guard_text | tierstore_judge "$1"
        else
            tierstore_other "$1"
        fi
    fi
}
"#;

/// The shell functions of the removal, which the script defines before it acts; the guard unit's
/// text among them is [`guard_unit_text`] of the values the script takes from the file. The calls
/// that use them are [`calls`].
pub fn functions() -> String {
    let guard = guard_unit_text("$tierstore_nft", "$tierstore_family", "$tierstore_table");
    format!(
        "{FUNCTIONS}tierstore_guard_text() {{\n    cat <<TIERSTORE_GUARD\n{guard}TIERSTORE_GUARD\n}}\n"
    )
}

/// The calls of the removal, one per entry of [`HAND_FILES`] in its order, each indented by four
/// spaces but for the known text, whose here-document holds it as it is.
pub fn calls() -> String {
    let mut text = String::new();
    for file in HAND_FILES {
        let path = file.path;
        match file.known {
            Known::Text(known) => {
                text.push_str(&format!(
                    "    tierstore_take '{path}' <<'{DELIMITER}'\n{known}{DELIMITER}\n"
                ));
            }
            Known::GuardUnit => text.push_str(&format!("    tierstore_take_guard '{path}'\n")),
        }
    }
    text
}

#[cfg(test)]
mod tests;
