//! What a first install waits for: the programs the units of the package will run, `mkfs.xfs`
//! for a cache image still to be made and `nft` for a host with the guard's ruleset.

use crate::server::update_hook::{Reason, Step, VOLUME_UNIT_IN_RELEASE};

use super::fake::{
    NEW, OLD, SystemdFake, WITH_SOCKET, assert_deferred, assert_ok, detail, params, params_with,
};

use Step::Prepare;

/// The image of [`WITH_IMAGE`].
const IMAGE: &str = "/var/lib/tierstore-cache.img";

/// A configuration whose `[local_cache.volume]` names an image.
const WITH_IMAGE: &str = "[server]\nhandoff_socket = \"/var/lib/tierstore/handoff.sock\"\n\n\
     [local_cache]\npath = \"/var/lib/tierstore-cache/cas\"\n\n\
     [local_cache.volume]\nmount = \"/var/lib/tierstore-cache\"\n\
     image = \"/var/lib/tierstore-cache.img\"\nsize = \"210GiB\"\n";

/// The guard's ruleset, which the guard unit loads with `nft`.
const GUARD: &str = "/etc/tierstore/guard.nft";

/// How long hostkeeper is told to wait before it asks again.
const RETRY: u64 = 60;

/// The cache volume's unit in the release of [`NEW`], a release of the Debian or RPM package.
fn volume_unit() -> String {
    format!("{NEW}/{VOLUME_UNIT_IN_RELEASE}")
}

/// A host with nothing installed, whose configuration is `text`, and whose staged release ([`NEW`])
/// has the cache volume's unit.
fn host(text: &str) -> SystemdFake {
    let fake = SystemdFake::empty();
    fake.set_config(Some(text));
    fake.add_file(&volume_unit());
    fake
}

/// Asserts that a first install whose configuration names a cache image that is not there yet,
/// on a host without `mkfs.xfs`, defers with `host_not_ready`, naming the program and the image,
/// and changes nothing: no record, no unit, no marker, no binary, and no release asked anything;
/// and that the same `prepare` passes once `mkfs.xfs` is there. Catches a first install that
/// fails (and so stops the roll of a whole host group) or goes on to a unit that cannot format
/// its image.
#[test]
fn a_first_install_without_mkfs_xfs_for_an_image_to_make_defers_and_changes_nothing() {
    let fake = host(WITH_IMAGE);
    let before = fake.snapshot();
    let done = fake.run(Prepare, &params(NEW, None));
    assert_deferred(&done, Reason::HostNotReady, RETRY);
    assert_eq!(
        detail(&done),
        format!(
            "a first install waits for mkfs.xfs, which formats the cache image {IMAGE} that \
             [local_cache.volume] names: it goes on once it is installed"
        )
    );
    assert_eq!(fake.snapshot(), before);
    assert_eq!(before.record, None);
    assert!(
        fake.log()
            .iter()
            .all(|line| !line.starts_with("host.capabilities") && !line.starts_with("state.save")),
        "{:?}",
        fake.log()
    );

    fake.add_program("mkfs.xfs");
    assert_ok(&fake.run(Prepare, &params(NEW, None)));
    assert!(fake.record().updating);
}

/// Asserts that a first install does not wait for `mkfs.xfs` when the image is there already
/// (it is attached as it is, never formatted again), nor when the volume is a mount of the
/// host's own (no image), nor when the file has no volume, nor when its volume does not load
/// (the release's check of the file says so, later in the step), nor when the staged release
/// has no cache volume's unit to format it (hostkeeper's archive package); and that it does not
/// look for the program in those cases.
#[test]
fn a_first_install_needs_mkfs_xfs_only_for_an_image_to_make() {
    let fake = host(WITH_IMAGE);
    fake.add_file(IMAGE);
    assert_ok(&fake.run(Prepare, &params(NEW, None)));
    assert!(!fake.lookups().contains(&"program mkfs.xfs".to_owned()));

    // A release without the unit (hostkeeper's archive package) formats nothing, and its first
    // install reads no configuration for it.
    let fake = SystemdFake::empty();
    fake.set_config(Some(WITH_IMAGE));
    assert_ok(&fake.run(Prepare, &params(NEW, None)));
    assert_eq!(
        fake.lookups(),
        [
            format!("exists {}", volume_unit()),
            format!("exists {GUARD}")
        ]
    );
    assert_eq!(fake.config_paths(), Vec::<String>::new());

    let own_mount = WITH_IMAGE.replace(
        "image = \"/var/lib/tierstore-cache.img\"\nsize = \"210GiB\"\n",
        "",
    );
    assert_ne!(own_mount, WITH_IMAGE);
    let broken = WITH_IMAGE.replace("size = \"210GiB\"\n", "");
    for text in [
        own_mount.as_str(),
        WITH_SOCKET,
        broken.as_str(),
        "[server\n",
    ] {
        let fake = host(text);
        assert_ok(&fake.run(Prepare, &params(NEW, None)));
        assert_eq!(
            fake.lookups(),
            [
                format!("exists {}", volume_unit()),
                format!("exists {GUARD}")
            ],
            "{text:?}"
        );
    }
}

/// Asserts that a host with no `guard.nft` does not need `nft`, and that one with it and no
/// `/usr/sbin/nft` defers a first install naming the program and the file, and passes once the
/// program is there. Catches a first install whose guard unit fails at boot for want of `nft`,
/// and one that waits for a program a host without a guard never runs.
#[test]
fn a_first_install_needs_nft_only_on_a_host_with_the_guards_ruleset() {
    let fake = host(WITH_SOCKET);
    assert_ok(&fake.run(Prepare, &params(NEW, None)));
    assert!(!fake.lookups().contains(&"exists /usr/sbin/nft".to_owned()));

    let fake = host(WITH_SOCKET);
    fake.add_file(GUARD);
    let before = fake.snapshot();
    let done = fake.run(Prepare, &params(NEW, None));
    assert_deferred(&done, Reason::HostNotReady, RETRY);
    assert_eq!(
        detail(&done),
        "a first install waits for /usr/sbin/nft, which loads /etc/tierstore/guard.nft \
         (tierstore-guard.service): it goes on once it is installed"
    );
    assert_eq!(fake.snapshot(), before);
    fake.add_program("nft");
    assert_ok(&fake.run(Prepare, &params(NEW, None)));
}

/// Asserts that a first install that lacks both programs names both in one deferral.
#[test]
fn a_first_install_that_lacks_both_programs_names_both() {
    let fake = host(WITH_IMAGE);
    fake.add_file(GUARD);
    let done = fake.run(Prepare, &params(NEW, None));
    assert_deferred(&done, Reason::HostNotReady, RETRY);
    assert_eq!(
        detail(&done),
        format!(
            "a first install waits for mkfs.xfs, which formats the cache image {IMAGE} that \
             [local_cache.volume] names; and for /usr/sbin/nft, which loads \
             /etc/tierstore/guard.nft (tierstore-guard.service): it goes on once they are \
             installed"
        )
    );
}

/// Asserts that an update (a previous release in the params) never waits for a program: the
/// host it runs on has run the package's units already, and nothing is looked for.
#[test]
fn an_update_looks_for_no_program() {
    let fake = SystemdFake::installed();
    fake.set_config(Some(WITH_IMAGE));
    fake.add_file(GUARD);
    assert_ok(&fake.run(Prepare, &params(NEW, Some(OLD))));
    assert!(fake.lookups().is_empty(), "{:?}", fake.lookups());
}

/// Asserts that a first install whose params name no configuration file, or name one that is not
/// on the host, waits for no program: there is no image to make. The step goes on to what it says
/// of such params (not `host_not_ready`), and `mkfs.xfs` is not looked for.
#[test]
fn a_first_install_without_a_file_waits_for_no_program() {
    for (config, p) in [
        (Some(WITH_IMAGE), params_with(NEW, None, "")),
        (None, params(NEW, None)),
    ] {
        let fake = SystemdFake::empty();
        fake.add_file(&volume_unit());
        fake.set_config(config);
        let done = fake.run(Prepare, &p);
        assert!(
            !detail(&done).starts_with("a first install waits"),
            "{}",
            detail(&done)
        );
        assert!(!fake.lookups().contains(&"program mkfs.xfs".to_owned()));
    }
}
