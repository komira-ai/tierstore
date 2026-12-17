//! `tierstore mount` and `tierstore unmount` for a process without `CAP_SYS_ADMIN`, against the
//! node's real mount provider: the fake mounter says it may not bind (and refuses a bind as
//! mount(2) does), and the path is made a link to the tree's directory, said so, and removed at the
//! stop, by `tierstore unmount`, or from another shell.

use super::*;

/// The fake mounter of a process without `CAP_SYS_ADMIN`, and a stop given at the first look at
/// the path, after the link there is read into `seen`.
fn linked_until_the_first_look(
    at: &Path,
    seen: &Arc<Mutex<Option<PathBuf>>>,
) -> (Steps, Arc<Notify>) {
    let steps = Steps::default();
    let stop = Arc::new(Notify::new());
    let (told, seen, path) = (Arc::clone(&stop), Arc::clone(seen), at.to_owned());
    steps.at(1, move || {
        *seen.lock().unwrap() = std::fs::read_link(&path).ok();
        told.notify_one();
    });
    (steps, stop)
}

/// Asserts that without `CAP_SYS_ADMIN` the mount asks for no bind: it makes the path, where
/// nothing was, a link to the directory the provider answers, says it is a link and why, and at the
/// stop removes the link and releases the source.
#[tokio::test]
async fn without_cap_sys_admin_the_tree_is_linked_said_so_and_unlinked_at_the_stop() {
    let served = Served::start("mount-link").await;
    let id = served.id();
    let at = served.dir.path().join("link");
    let fake = Fake::without_admin();
    let seen = Arc::new(Mutex::new(None));
    let (steps, stop) = linked_until_the_first_look(&at, &seen);
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &fake, &steps, stop).await;
    assert_eq!(said.done, Ok(()));
    assert_eq!(*seen.lock().unwrap(), Some(dir_of(&at)));
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: unmounted {}\n",
            linked_line(&id, &at),
            at.display()
        )
    );
    assert!(
        std::fs::symlink_metadata(&at).is_err(),
        "the link is removed"
    );
    assert_eq!(fake.calls(), []);
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that without `CAP_SYS_ADMIN` a path where something is (an empty directory, a file, a
/// link to a directory that is no tree's) is refused naming the path, asking the service nothing
/// (the socket here is nobody's) and leaving it; that a path that cannot be looked at is refused
/// with the system's error; and that a path that is the link of a tree mounted already is refused
/// naming its tree, releasing nothing, also for a process that may bind.
#[tokio::test]
async fn without_cap_sys_admin_a_path_where_something_is_is_refused() {
    let served = Served::start("mount-link-path").await;
    let id = served.id();
    let fake = Fake::without_admin();
    let mut nobody = served.node(Duration::from_secs(3600));
    nobody.socket = served.dir.path().join("nobody.sock");
    let file = served.dir.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let elsewhere = served.dir.path().join("elsewhere");
    std::os::unix::fs::symlink(served.dir.path(), &elsewhere).unwrap();
    for there in [served.at(), file.clone(), elsewhere.clone()] {
        let said = mounting(
            &nobody,
            id,
            &there,
            &fake,
            &Steps::default(),
            Arc::default(),
        )
        .await;
        assert_eq!(
            said.done,
            Err(format!(
                "{} exists; without CAP_SYS_ADMIN the tree is shown by a link, which is made only where nothing is",
                there.display()
            ))
        );
    }
    assert_eq!(std::fs::read_link(&elsewhere).unwrap(), served.dir.path());
    let below = file.join("inner");
    let said = mounting(
        &nobody,
        id,
        &below,
        &fake,
        &Steps::default(),
        Arc::default(),
    )
    .await;
    assert_eq!(
        said.done,
        Err(format!(
            "cannot read {}: Not a directory (os error 20)",
            below.display()
        ))
    );

    let at = served.dir.path().join("link");
    let first = served.placed(&at).await;
    std::os::unix::fs::symlink(&first, &at).unwrap();
    let node = served.node(Duration::from_secs(3600));
    let occupied = Err(format!(
        "{} has tree {id} mounted; unmount it first",
        at.display()
    ));
    let said = mounting(&node, id, &at, &fake, &Steps::default(), Arc::default()).await;
    assert_eq!(said.done, occupied);
    // So is it for a process that may bind (root, after a person's mount was killed).
    let root = Fake::default();
    let said = mounting(&node, id, &at, &root, &Steps::default(), Arc::default()).await;
    assert_eq!(said.done, occupied);
    assert_eq!(root.calls(), []);
    assert_eq!(
        served.service().mount(&source_of(&at)).await.unwrap(),
        first
    );
    assert_eq!(std::fs::read_link(&at).unwrap(), first);
    assert_eq!(fake.calls(), []);
    served.service().release(&source_of(&at)).await.unwrap();
    served.stop().await;
}

/// Asserts that a link removed from another shell ends the mount: at its next look the path is no
/// longer the tree's link, and the mount releases the source, says so and ends without linking
/// again.
#[tokio::test]
async fn a_link_removed_from_another_shell_ends_the_mount() {
    let served = Served::start("mount-link-elsewhere").await;
    let id = served.id();
    let at = served.dir.path().join("link");
    let (fake, steps) = (Fake::without_admin(), Steps::default());
    let path = at.clone();
    steps.at(1, move || std::fs::remove_file(&path).unwrap());
    let node = served.node(Duration::from_secs(3600));
    let said = mounting(&node, id, &at, &fake, &steps, Arc::default()).await;
    assert_eq!(said.done, Ok(()));
    assert_eq!(
        said.err,
        format!(
            "{}tierstore mount: {} was unmounted; the tree is released\n",
            linked_line(&id, &at),
            at.display()
        )
    );
    assert!(std::fs::symlink_metadata(&at).is_err());
    served.assert_released(&at).await;
    served.stop().await;
}

/// Asserts that `tierstore unmount` of a path that is the link of a tree removes the link and
/// releases the source; that a link to a directory that is no tree's, and a directory, are left as
/// they are while the source of their path is released; and that a path that cannot be looked at
/// is refused with the system's error.
#[tokio::test]
async fn unmount_removes_the_link_of_a_tree_and_leaves_any_other_file() {
    let served = Served::start("unmount-link").await;
    let fake = Fake::default();
    let mut err = Vec::new();
    let mount = Path::new(MOUNTPOINT);
    let at = served.dir.path().join("link");
    let dir = served.placed(&at).await;
    std::os::unix::fs::symlink(&dir, &at).unwrap();
    unmount(&served.service(), &fake, mount, &at, &mut err)
        .await
        .unwrap();
    assert!(
        std::fs::symlink_metadata(&at).is_err(),
        "the link is removed"
    );
    served.assert_released(&at).await;

    let elsewhere = served.dir.path().join("elsewhere");
    std::os::unix::fs::symlink(served.dir.path(), &elsewhere).unwrap();
    served.placed(&elsewhere).await;
    unmount(&served.service(), &fake, mount, &elsewhere, &mut err)
        .await
        .unwrap();
    assert_eq!(std::fs::read_link(&elsewhere).unwrap(), served.dir.path());
    served.assert_released(&elsewhere).await;
    let plain = served.at();
    unmount(&served.service(), &fake, mount, &plain, &mut err)
        .await
        .unwrap();
    assert!(plain.is_dir());
    assert_eq!(fake.calls(), []);
    let line = |path: &Path| format!("tierstore unmount: unmounted {}\n", path.display());
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!("{}{}{}", line(&at), line(&elsewhere), line(&plain))
    );

    let file = served.dir.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let below = file.join("inner");
    assert_eq!(
        unmount(&served.service(), &fake, mount, &below, &mut Vec::new()).await,
        Err(format!(
            "cannot read {}: Not a directory (os error 20)",
            below.display()
        ))
    );
    served.stop().await;
}
