//! A restart of the process under a mount that goes on: what a client holds (handles) is answered
//! by the next start, from the table of tree numbers the first left; what a client resends is
//! answered as it was; a mount that is there is not made again. All of it over real loopback
//! sockets and the protocol, with a fake mount command.

use std::net::SocketAddr;

use tierstore_testkit::port::Lent;

use super::super::config::NfsSettings;
use super::super::fixtures::{EPOCH, attached, loopback, settings};
use super::super::watch::Looked;
use super::super::wire_client::{Client, Cred, Dec, Enc, GETATTR, LOOKUP, NFS, READ};
use super::tests::{Recorder, closed, euid};
use super::{Leaving, Running};
use crate::server::treefs::testing::{PACK, Rig, file, sha};

fn me() -> Cred {
    Cred::Sys(euid(), 0)
}

/// The status and the rest of the reply of a call as the user of the process.
async fn call(client: &mut Client, procedure: u32, args: Enc) -> (u32, Vec<u8>) {
    let reply = client.call(NFS, procedure, me(), args).await;
    assert_eq!(reply.accepted, 0);
    (Dec::new(&reply.body).u32(), reply.body[4..].to_vec())
}

/// The handle `name` has in `dir`.
async fn lookup(client: &mut Client, dir: &[u8], name: &str) -> Vec<u8> {
    let args = Enc::default().opaque(dir).opaque(name.as_bytes());
    let (code, body) = call(client, LOOKUP, args).await;
    assert_eq!(code, 0, "lookup of {name}");
    Dec::new(&body).opaque()
}

/// Starts over a fake mount command that has not mounted anything, in the boot `epoch`: the
/// running process, the address it serves on, and a client that has the handle of the root.
async fn started(
    rig: &Rig,
    epoch: u32,
) -> (
    Running,
    SocketAddr,
    Client,
    Vec<u8>,
    std::sync::Arc<Recorder>,
) {
    let runner = Recorder::new(true);
    let running = Running::start(
        (&settings(rig, loopback()), &rig.calls()),
        runner.clone(),
        euid(),
        None,
        epoch,
    )
    .await
    .unwrap();
    let address = running.address;
    let mut client = Client::connect(address).await;
    let root = client.mount("/").await;
    (running, address, client, root, runner)
}

/// The handle of `bin/tool` of the tree `digest`, from the root handle.
async fn tool_of(client: &mut Client, root: &[u8], digest: &str) -> Vec<u8> {
    let trees = lookup(client, root, "trees").await;
    let tree = lookup(client, &trees, digest).await;
    let bin = lookup(client, &tree, "bin").await;
    lookup(client, &bin, "tool").await
}

/// The attributes and the first bytes of a file, as replies carry them.
async fn attrs_and_bytes(client: &mut Client, handle: &[u8]) -> ((u32, Vec<u8>), (u32, Vec<u8>)) {
    let attrs = call(client, GETATTR, Enc::default().opaque(handle)).await;
    let read = Enc::default().opaque(handle).u64(0).u32(100);
    (attrs, call(client, READ, read).await)
}

/// Asserts that handles a client got before a restart are answered after it with the same entries:
/// the mount is made again by nothing (the clients' hard mount waits), the table of tree numbers is
/// the one the first start left, so the handle of `bin/tool` names `bin/tool`, and reads give its
/// bytes.
#[tokio::test]
async fn handles_issued_before_a_restart_are_answered_after_it_with_the_same_entries() {
    let (rig, digest) = attached("nfs-restart-handles");
    let (first, address, mut client, root, _) = started(&rig, EPOCH).await;
    let tool = tool_of(&mut client, &root, &digest).await;
    let before = attrs_and_bytes(&mut client, &tool).await;
    assert_eq!(before.0.0, 0);
    drop(client);
    first.leave(Leaving::Signal).await.unwrap();
    closed(address).await;

    let (second, _, mut again, new_root, _) = started(&rig, EPOCH).await;
    assert_eq!(new_root, root, "the root's handle is the same");
    assert_eq!(attrs_and_bytes(&mut again, &tool).await, before);
    assert_eq!(tool_of(&mut again, &root, &digest).await, tool);
    drop(again);
    second.leave(Leaving::Signal).await.unwrap();
}

/// Asserts that a handle of a mount of another epoch (a boot that is gone) is `NFS3ERR_STALE`
/// after a start in the new boot, and that the new boot's own handles are served.
#[tokio::test]
async fn a_handle_of_another_mount_id_is_stale() {
    let (rig, digest) = attached("nfs-restart-stale");
    let (first, address, mut client, root, _) = started(&rig, EPOCH).await;
    let tool = tool_of(&mut client, &root, &digest).await;
    drop(client);
    first.leave(Leaving::Signal).await.unwrap();
    closed(address).await;

    let (second, _, mut again, new_root, _) = started(&rig, EPOCH + 1).await;
    assert_ne!(new_root, root);
    let (code, _) = call(&mut again, GETATTR, Enc::default().opaque(&tool)).await;
    assert_eq!(code, 70);
    let (code, _) = call(&mut again, GETATTR, Enc::default().opaque(&root)).await;
    assert_eq!(code, 70);
    let fresh = tool_of(&mut again, &new_root, &digest).await;
    assert_eq!(
        call(&mut again, GETATTR, Enc::default().opaque(&fresh))
            .await
            .0,
        0
    );
    drop(again);
    second.leave(Leaving::Signal).await.unwrap();
}

/// Asserts that the table of tree numbers is reopened and not made again when the epoch matches,
/// and not before the first start has none: with the attachments file gone, so that nothing
/// attaches the tree again, the handle of `bin/tool` is still answered, by a tree that is read
/// from the table's digest the first time something names it. A start of another epoch has no such
/// table. The first start's restore behind the serving is held until its client is done (a tree of
/// the file whose fill the upstream holds), and is waited for before it leaves: the file it writes
/// when it ends is not written after the removal.
#[tokio::test]
async fn the_table_of_tree_numbers_is_reopened_not_recreated_when_it_matches() {
    let (rig, digest) = attached("nfs-restart-table");
    held_restore(&rig);
    let (first, address, mut client, root, _) = started(&rig, EPOCH).await;
    let core = std::sync::Arc::clone(&first._setup.core);
    let tool = tool_of(&mut client, &root, &digest).await;
    assert!(core.is_restoring(), "the first start's restore is held");
    drop(client);
    // The first start's restore writes the attachments file when it ends, and a leave does not
    // wait for it: it is waited for here (the listing of the attachments returns once the restore
    // behind the serving has ended), so that the file removed below stays removed.
    rig.upstream.permit_manifests(1_000);
    let _ = tokio::task::spawn_blocking(move || core.attachments())
        .await
        .unwrap();
    first.leave(Leaving::Signal).await.unwrap();
    closed(address).await;
    std::fs::remove_file(rig.runtime.join("attachments")).unwrap();

    let (second, address, mut again, _, _) = started(&rig, EPOCH).await;
    assert!(second._setup.reopened);
    assert!(second._setup.core.attachments().is_empty());
    assert_eq!(attrs_and_bytes(&mut again, &tool).await.1.0, 0);
    drop(again);
    second.leave(Leaving::Signal).await.unwrap();
    closed(address).await;

    let (third, _, _, _, _) = started(&rig, EPOCH + 1).await;
    assert!(!third._setup.reopened);
    third.leave(Leaving::Signal).await.unwrap();
}

/// Adds to the attachments file of `rig` a second run's tree whose manifest the upstream holds back,
/// so that the restore behind the serving of the next start is still running when the start returns
/// and until the test permits that fill.
fn held_restore(rig: &Rig) {
    let held = rig
        .upstream
        .built
        .lock()
        .unwrap()
        .add_tree(vec![("f", file(b"held back"))]);
    let path = rig.runtime.join("attachments");
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str(&format!("{held} run-held\n"));
    std::fs::write(&path, text).unwrap();
    rig.upstream.gate_manifests();
}

/// Asserts that a request the client sends again after a restart (its reply was lost with the old
/// process) is answered with the same bytes as the first answer: a LOOKUP, a GETATTR and a READ
/// change nothing, so no record of requests is kept.
#[tokio::test]
async fn a_resent_lookup_or_read_after_restart_is_answered_identically() {
    let (rig, digest) = attached("nfs-restart-resent");
    let (first, address, mut client, root, _) = started(&rig, EPOCH).await;
    let trees = lookup(&mut client, &root, "trees").await;
    let tree = lookup(&mut client, &trees, &digest).await;
    let bin = lookup(&mut client, &tree, "bin").await;
    let lookup_args = || Enc::default().opaque(&bin).opaque(b"tool");
    let first_lookup = call(&mut client, LOOKUP, lookup_args()).await;
    let tool = Dec::new(&first_lookup.1).opaque();
    let first_read = call(
        &mut client,
        READ,
        Enc::default().opaque(&tool).u64(2).u32(5),
    )
    .await;
    assert_eq!(first_read.0, 0);
    drop(client);
    first.leave(Leaving::Signal).await.unwrap();
    closed(address).await;

    let (second, _, mut again, _, _) = started(&rig, EPOCH).await;
    assert_eq!(call(&mut again, LOOKUP, lookup_args()).await, first_lookup);
    let resent = call(&mut again, READ, Enc::default().opaque(&tool).u64(2).u32(5)).await;
    assert_eq!(resent, first_read);
    drop(again);
    second.leave(Leaving::Signal).await.unwrap();
}

/// Fills the blob `content` of the sample tree into the rig's cache, and pins it for `tree` of
/// `mount`.
fn pin_for(rig: &Rig, (mount, tree): (&str, &str), content: &[u8]) {
    let digest = sha(content);
    let offset = rig.upstream.built.lock().unwrap().offsets[&digest];
    let asks = rig.asks();
    asks.fill_blob(
        (digest.as_str(), content.len() as u64),
        (PACK, offset),
        None,
    )
    .unwrap();
    assert_eq!(
        asks.pin(mount, tree, &[digest.as_str()]).unwrap(),
        "ok 1 0 0"
    );
}

/// Asserts that the attachments are restored by a restart from the file, the cache is told the
/// trees attached under the mount's id (the same for both starts of one boot, another for the
/// next boot): what the mount pinned for an attached tree stays pinned, and the pins of a tree that
/// is not attached and of another boot's mount are taken away; and the control socket takes the
/// attachments of the next start.
#[tokio::test]
async fn attachments_and_pins_are_restored_on_restart() {
    let (rig, digest) = attached("nfs-restart-pins");
    let (first, address, client, _, _) = started(&rig, EPOCH).await;
    drop(client);
    first._setup.core.settled().unwrap();
    first.leave(Leaving::Signal).await.unwrap();
    closed(address).await;
    let mount = format!("nfs-{EPOCH:08x}");
    let next_boot = format!("nfs-{:08x}", EPOCH + 1);
    let cc: Vec<u8> = (0..3000u32).map(|i| (i % 241) as u8).collect();
    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    pin_for(&rig, (&mount, &digest), b"int a;");
    pin_for(&rig, (&mount, "not-attached"), &cc);
    pin_for(&rig, (&next_boot, &digest), &big);

    let (second, _, client, _, _) = started(&rig, EPOCH).await;
    drop(client);
    let attached: Vec<String> = second
        ._setup
        .core
        .attachments()
        .into_iter()
        .map(|(tree, run)| format!("{tree} {run}"))
        .collect();
    assert_eq!(attached, [format!("{digest} run-1")]);
    second._setup.core.settled().unwrap();
    // The start told the cache the attached trees: no other pin of the mount, and none of another
    // mount, was left for the cache to take away.
    assert_eq!(
        rig.node
            .pins_live(&mount, std::slice::from_ref(&digest))
            .unwrap(),
        0
    );
    // The pin of the attached tree is the one that stayed.
    assert!(rig.node.unpin(&mount, &digest).unwrap() >= 1);
    second.leave(Leaving::Signal).await.unwrap();
}

/// Asserts that a start finds the mount a restart's predecessor left and makes none, and that a
/// start with nothing mounted at the mount point makes it.
#[tokio::test]
async fn a_mount_that_is_there_is_not_made_again() {
    let (rig, _) = attached("nfs-restart-mounted");
    let runner = Recorder::mounted_at(&rig.mountpoint);
    let running = Running::start(
        (&settings(&rig, loopback()), &rig.calls()),
        runner.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    let programs: Vec<String> = runner
        .calls()
        .into_iter()
        .map(|call| call[0].clone())
        .collect();
    assert_eq!(programs, ["/sbin/mount"]);
    running.leave(Leaving::Signal).await.unwrap();
    let last = runner.calls().pop().unwrap();
    assert_eq!(last[0], "/sbin/umount");

    let runner = Recorder::new(true);
    let running = Running::start(
        (&settings(&rig, loopback()), &rig.calls()),
        runner.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    let programs: Vec<String> = runner
        .calls()
        .into_iter()
        .map(|call| call[0].clone())
        .collect();
    assert_eq!(programs, ["/sbin/mount", "/sbin/mount_nfs"]);
    running.leave(Leaving::Signal).await.unwrap();
}

/// Asserts that a mount is noted with the address it was made from; that a start on the same
/// address goes on with the mount; and that a start in the same boot that serves on another
/// address than the mount at the mount point was made from (a hard mount no one serves, which every
/// process that touches it would wait on forever) unmounts it, by force when it is busy, mounts
/// the export afresh and notes the new address. A start whose clearing fails serves all the same,
/// not ready, with what the three steps of the unmount said, and the watch does not take that mount
/// for its own. Catches a start that keeps, or refuses to replace, a mount to a server that
/// is gone.
#[tokio::test]
async fn a_mount_made_from_another_address_is_cleared_and_made_again() {
    let (rig, _) = attached("nfs-restart-mounted-from");
    let lent = Lent::new();
    let lent_at = NfsSettings {
        listen: lent.addr(),
        ..loopback()
    };
    let first = Running::start(
        (&settings(&rig, lent_at), &rig.calls()),
        Recorder::new(true),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    let was = first.address;
    let noted = std::fs::read_to_string(rig.runtime.join("nfs-mounted")).unwrap();
    assert_eq!(noted, was.to_string());
    first.leave(Leaving::Signal).await.unwrap();
    // The server the stop ended closes its socket when the runtime drops its task: the bind
    // succeeds once that listener is closed, and the lent port keeps other tests off the number.
    while std::net::TcpListener::bind(was).is_err() {
        tokio::task::yield_now().await;
    }

    let same = NfsSettings {
        listen: was,
        ..loopback()
    };
    let kept = Recorder::mounted_at(&rig.mountpoint);
    let again = Running::start(
        (&settings(&rig, same), &rig.calls()),
        kept.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    assert_eq!(kept.programs(), ["/sbin/mount"]);
    again.leave(Leaving::Signal).await.unwrap();

    // Port 0 binds another port than `was`, which the lent port holds.
    let stale = Recorder::mounted_at(&rig.mountpoint);
    let other = Running::start(
        (&settings(&rig, loopback()), &rig.calls()),
        stale.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    assert_eq!(
        stale.programs(),
        [
            "/sbin/mount",
            "/sbin/mount",
            "/sbin/umount",
            "/sbin/mount_nfs"
        ]
    );
    assert_ne!(other.address, was);
    let noted = std::fs::read_to_string(rig.runtime.join("nfs-mounted")).unwrap();
    assert_eq!(noted, other.address.to_string());
    let now = other.address;
    other.leave(Leaving::Signal).await.unwrap();

    let busy = Recorder::busy_at(&rig.mountpoint, true);
    let forced = Running::start(
        (&settings(&rig, loopback()), &rig.calls()),
        busy.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    let cleared = &busy.programs()[..4];
    assert_eq!(
        cleared,
        [
            "/sbin/mount",
            "/sbin/mount",
            "/sbin/umount",
            "/usr/sbin/diskutil"
        ]
    );
    assert_eq!(busy.mounted_port(), Some(forced.address.port()));
    assert_ne!(forced.address, now);
    drop(forced);

    let stuck = Recorder::busy_at(&rig.mountpoint, false);
    let mut uncleared = Running::start(
        (&settings(&rig, loopback()), &rig.calls()),
        stuck.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    let point = rig.mountpoint.display();
    let unmounting = format!(
        "unmounting {point}: umount(mnt): Resource busy -- try 'diskutil unmount'; diskutil \
         unmount force: Unmount failed for mnt; unmount(2) with MNT_FORCE: refused"
    );
    let watch = uncleared.take_watch().unwrap();
    assert_eq!(
        watch.state.problem(),
        Some(format!("not mounted: {point} ({unmounting})"))
    );
    assert!(stuck.has_mount());
    assert!(!stuck.programs().contains(&"/sbin/mount_nfs".to_owned()));
    // The watch does not take the stale mount, an NFS mount of this host, for this instance's: it
    // tries the unmount again, and the node stays not ready.
    assert_eq!(watch.look(), Looked::NotMounted(unmounting.clone()));
    assert_eq!(
        watch.state.problem(),
        Some(format!("not mounted: {point} ({unmounting})"))
    );
    drop(uncleared);
}

/// Asserts that a start touches nothing at the mount point before it serves: under a mount that
/// goes on (no one serves it until this start does, so a `stat` of it would wait for this start's
/// own serving, up to the mount's dead timeout) a mount point under a file, which a `mkdir` or a
/// `stat` fails on, does not stop the start, which serves and lists the mounts and runs nothing
/// else; that a start with nothing mounted makes a mount point that is not there and mounts it;
/// and that one whose mount point cannot be made serves, not ready, naming the key, and mounts
/// nothing. Catches a start that makes the mount point of the mount it takes over.
#[tokio::test]
async fn a_start_under_a_mount_touches_nothing_at_the_mount_point_before_it_serves() {
    let (rig, _) = attached("nfs-restart-untouched");
    let file = rig.dir.path().join("a-file");
    std::fs::write(&file, "x").unwrap();
    let under_file = crate::server::treefs::config::FsSettings {
        mountpoint: file.join("mnt"),
        ..settings(&rig, loopback())
    };
    let runner = Recorder::mounted_at(&under_file.mountpoint);
    let running = Running::start(
        (&under_file, &rig.calls()),
        runner.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    assert_eq!(runner.programs(), ["/sbin/mount"]);
    let mut client = Client::connect(running.address).await;
    let _root = client.mount("/").await;
    drop(client);
    running.leave(Leaving::Signal).await.unwrap();

    let missing = crate::server::treefs::config::FsSettings {
        mountpoint: rig.dir.path().join("made/mnt"),
        ..settings(&rig, loopback())
    };
    let runner = Recorder::new(true);
    let running = Running::start(
        (&missing, &rig.calls()),
        runner.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    assert!(missing.mountpoint.is_dir());
    assert_eq!(runner.programs(), ["/sbin/mount", "/sbin/mount_nfs"]);
    running.leave(Leaving::Signal).await.unwrap();

    let runner = Recorder::new(true);
    let mut running = Running::start(
        (&under_file, &rig.calls()),
        runner.clone(),
        euid(),
        None,
        EPOCH,
    )
    .await
    .unwrap();
    let point = under_file.mountpoint.display();
    let problem = running.take_watch().unwrap().state.problem().unwrap();
    assert!(
        problem.starts_with(&format!("not mounted: {point} (fs.mountpoint {point}: ")),
        "{problem}"
    );
    assert_eq!(runner.programs(), ["/sbin/mount"]);
    running.leave(Leaving::Signal).await.unwrap();
}
