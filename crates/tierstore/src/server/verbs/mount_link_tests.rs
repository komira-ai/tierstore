//! The verbs `tierstore mount` and `tierstore unmount` with a link in place of a bind mount, as on
//! macOS, against the node's real mount provider served on a socket in the test: the link is
//! ordinary file code, so these run on every system. The link points at the directory the provider
//! answered; a path where something is is refused; a link there is taken as a mount; a renewal not
//! answered with the directory links the path again; a link removed from another shell ends the
//! mount; `unmount` removes the link and releases the tree; and on Linux a process without
//! `CAP_SYS_ADMIN` is given the link.

use super::super::super::mount_system::Link;
use super::*;

/// The path a link is made at in `served`'s scratch directory, `name`, made absolute as the verb
/// makes it (a scratch directory may be under a link, as `/var` is on macOS).
fn link_at(served: &Served, name: &str) -> PathBuf {
    absolute(&served.dir.path().join(name)).unwrap()
}

/// The line a mount says once its link is made to `dir`.
fn linked_line(id: &TreeDigest, at: &Path, dir: &Path) -> String {
    let at = at.display();
    format!(
        "tierstore mount: mounted {id} at {at} (read-only, a link to {}); stop with Ctrl-C or `tierstore unmount {at}`\n",
        dir.display()
    )
}

/// Asserts that a mount where nothing is makes the path a link to the directory the mount service
/// answered for its source, says so naming that directory, and at a stop removes the link,
/// releases the source and says that too. Catches a link to another directory (the node's mount
/// point, the tree's ref) or a link left behind at the stop.
#[tokio::test]
async fn a_link_points_at_the_directory_the_mount_service_answered() {
    let served = Served::start("mlink").await;
    let (at, id) = (link_at(&served, "tree"), served.id());
    let steps = Steps::default();
    let seen = Arc::new(Mutex::new(None));
    let (service, source, seen_at) = (served.service(), source_of(&at), Arc::clone(&seen));
    let link = at.clone();
    steps.at_async(1, async move {
        let answered = service.mount(&source).await.unwrap();
        let linked = std::fs::read_link(&link).unwrap();
        *seen_at.lock().unwrap() = Some((linked, answered));
    });
    let stop = stop_at(&steps, 2);
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &Link, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    let dir = dir_of(&at);
    assert_eq!(
        seen.lock().unwrap().take(),
        Some((dir.clone(), dir.clone()))
    );
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: unmounted {}\n",
            linked_line(&id, &at, &dir),
            at.display()
        )
    );
    assert!(std::fs::symlink_metadata(&at).is_err());
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that a path where something is (an empty directory, a file), a path below a file, and
/// a path whose parent does not exist are each refused naming the path, ask the service nothing
/// (the socket here is nobody's), and leave what is there as it was. Catches a link made inside an
/// existing directory, or a file replaced by a link.
#[tokio::test]
async fn a_path_that_exists_is_refused_for_a_link() {
    let served = Served::start("mlink-exists").await;
    let id = served.id();
    let steps = Steps::default();
    let mut nobody = served.node(Duration::from_secs(3600));
    nobody.socket = served.dir.path().join("nobody.sock");
    let refused = |at: &Path| {
        format!(
            "{} exists; name a path where nothing is, which is made a link to the tree",
            at.display()
        )
    };

    let empty = link_at(&served, "mnt");
    let said = mounting(&nobody, id, &empty, &Link, &steps, Arc::default()).await;
    assert_eq!(said.done, Err(refused(&empty)));
    assert_eq!(std::fs::read_dir(&empty).unwrap().count(), 0);

    let file = link_at(&served, "file");
    std::fs::write(&file, b"x").unwrap();
    let said = mounting(&nobody, id, &file, &Link, &steps, Arc::default()).await;
    assert_eq!(said.done, Err(refused(&file)));
    assert_eq!(std::fs::read(&file).unwrap(), b"x");

    let below = file.join("inner");
    let said = mounting(&nobody, id, &below, &Link, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!(
            "{}: Not a directory (os error 20)",
            below.display()
        ))
    );

    let orphan = served.dir.path().join("no/such/tree");
    let said = mounting(&nobody, id, &orphan, &Link, &steps, Arc::default()).await;
    assert_eq!(
        said.done,
        Err(format!(
            "{}: No such file or directory (os error 2)",
            orphan.display()
        ))
    );
    assert_eq!(said.err, "");
    served.stop().await;
}

/// Asserts that a link at the path, whose source holds a tree, is taken as a mount: a mount of
/// another tree there is refused naming the tree the source holds, leaves the link where it
/// points, and releases nothing. Catches a second mount that replaces a running mount's link or
/// releases its tree.
#[tokio::test]
async fn a_link_at_the_path_is_refused_naming_the_tree_it_shows() {
    let served = Served::start("mlink-held").await;
    let (at, id) = (link_at(&served, "tree"), served.id());
    let dir = served.placed(&at).await;
    Link.bind(&dir, &at).unwrap();
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(
        &node,
        unknown(),
        &at,
        &Link,
        &Steps::default(),
        Arc::default(),
    )
    .await;
    assert_eq!(
        said.done,
        Err(format!(
            "{} has tree {id} mounted; unmount it first",
            at.display()
        ))
    );
    assert_eq!(std::fs::read_link(&at).unwrap(), dir);
    assert_eq!(served.service().mount(&source_of(&at)).await.unwrap(), dir);
    served.stop().await;
}

/// Asserts that a tree the service refuses (an id the store has no tree of) is told as for a bind,
/// releases the source and leaves nothing at the path. Catches a link made before the tree is
/// placed, or left after a refusal.
#[tokio::test]
async fn a_refused_tree_leaves_nothing_at_the_path() {
    let served = Served::start("mlink-unknown").await;
    let at = link_at(&served, "tree");
    let node = served.node(Duration::from_secs(3600));
    let id = unknown();
    let said = mounting(&node, id, &at, &Link, &Steps::default(), Arc::default()).await;
    assert_eq!(said.done, Err(format!("no tree {id} in this store")));
    assert!(std::fs::symlink_metadata(&at).is_err());
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that a renewal not answered with the directory (the source released behind the mount's
/// back) removes the link, places the tree again and makes the link again to the directory the
/// service answers, and that the mount goes on until its stop. Catches a link left pointing at a
/// placement that is gone, or a second link refused because the first is still there.
#[tokio::test]
async fn a_renewal_not_answered_with_the_directory_links_the_path_again() {
    let served = Served::start("mlink-again").await;
    let (at, id) = (link_at(&served, "tree"), served.id());
    let steps = Steps::default();
    let (service, source) = (served.service(), source_of(&at));
    steps.at_async(1, async move { service.release(&source).await.unwrap() });
    let relinked = Arc::new(Mutex::new(None));
    let (link, seen) = (at.clone(), Arc::clone(&relinked));
    steps.at(3, move || {
        *seen.lock().unwrap() = Some(std::fs::read_link(&link).unwrap())
    });
    let stop = stop_at(&steps, 4);
    // A third of `trees.ttl_max` is two looks: the renewal after the second fails.
    let node = served.node(3 * 2 * WATCH);
    let said = mounting(&node, id, &at, &Link, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    let dir = dir_of(&at);
    assert_eq!(relinked.lock().unwrap().take(), Some(dir.clone()));
    let shown = at.display();
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: the renewal of {shown} was answered the mount service at {} answered Unavailable: {NOT_PREPARED_HERE}; mounting it again\ntierstore mount: unmounted {shown}\n",
            linked_line(&id, &at, &dir),
            served.socket.display(),
        )
    );
    assert!(std::fs::symlink_metadata(&at).is_err());
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that a link removed from another shell ends the mount at the next look: the source is
/// released and the verb says so. Catches a mount that holds its tree with nothing at its path.
#[tokio::test]
async fn a_link_removed_elsewhere_ends_the_mount_and_releases() {
    let served = Served::start("mlink-gone").await;
    let (at, id) = (link_at(&served, "tree"), served.id());
    let steps = Steps::default();
    let link = at.clone();
    steps.at(1, move || std::fs::remove_file(&link).unwrap());
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &Link, &steps, Arc::default()).await;
    assert_eq!(said.done, Ok(()));
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: {} was unmounted; the tree is released\n",
            linked_line(&id, &at, &dir_of(&at)),
            at.display()
        )
    );
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that `unmount` of a path that is a link removes the link and releases the source; that
/// a second `unmount` there, with nothing left, succeeds; and that `unmount` of a directory, which
/// is no link, releases the source and leaves the directory. Catches a link left after the
/// unmount, a tree left held, or a person's own directory removed.
#[tokio::test]
async fn unmount_removes_the_link_and_releases() {
    let served = Served::start("unmlink").await;
    let at = link_at(&served, "tree");
    let dir = served.placed(&at).await;
    Link.bind(&dir, &at).unwrap();
    let service = served.service();
    let unmounted = |at: &Path| format!("tierstore unmount: unmounted {}\n", at.display());
    for _ in 0..2 {
        let mut err = Vec::new();
        assert_eq!(unmount(&service, &Link, &at, &mut err).await, Ok(()));
        assert_eq!(String::from_utf8(err).unwrap(), unmounted(&at));
        assert!(std::fs::symlink_metadata(&at).is_err());
        served.assert_released(&at).await;
    }

    let kept = link_at(&served, "mnt");
    served.placed(&kept).await;
    let mut err = Vec::new();
    assert_eq!(unmount(&service, &Link, &kept, &mut err).await, Ok(()));
    assert_eq!(String::from_utf8(err).unwrap(), unmounted(&kept));
    assert!(std::fs::metadata(&kept).unwrap().is_dir());
    served.assert_released(&kept).await;
    served.stop().await;
}

/// Asserts that on Linux a process without `CAP_SYS_ADMIN` is given the link and not the bind (its
/// status here has an effective set without it); that its mount makes the path a link to the
/// directory the service answered, says so, and at a stop removes the link and releases the tree;
/// and that `tierstore unmount` with that mounter removes a tree's link at the path and releases
/// the tree. Catches a bind tried without the capability, or a link the stop or `unmount` leaves.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn without_cap_sys_admin_the_mount_is_a_link_and_unmount_removes_it() {
    use super::super::super::mount_system::mounter_of;
    let mounter = mounter_of(&Ok("CapEff:\t0000000000000001\n".to_owned()));
    assert_eq!(mounter.way(), Way::Link);
    let served = Served::start("mlink-noadmin").await;
    let (at, id) = (link_at(&served, "tree"), served.id());
    let steps = Steps::default();
    let seen = Arc::new(Mutex::new(None));
    let (link, seen_at) = (at.clone(), Arc::clone(&seen));
    steps.at(1, move || {
        *seen_at.lock().unwrap() = Some(std::fs::read_link(&link).unwrap())
    });
    let stop = stop_at(&steps, 2);
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, mounter, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    let dir = dir_of(&at);
    assert_eq!(seen.lock().unwrap().take(), Some(dir.clone()));
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: unmounted {}\n",
            linked_line(&id, &at, &dir),
            at.display()
        )
    );
    assert!(std::fs::symlink_metadata(&at).is_err());
    served.assert_released(&at).await;

    let dir = served.placed(&at).await;
    mounter.bind(&dir, &at).unwrap();
    let mut err = Vec::new();
    assert_eq!(
        unmount(&served.service(), mounter, &at, &mut err).await,
        Ok(())
    );
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!("tierstore unmount: unmounted {}\n", at.display())
    );
    assert!(std::fs::symlink_metadata(&at).is_err());
    served.assert_released(&at).await;
    served.stop().await;
}
