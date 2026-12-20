#![cfg(test)]

mod common;

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

use simbox_world::WorldStore;

#[test]
fn cleanup_handles_deep_forks_and_multiple_batches_without_following_links() {
    let tmp = common::Fixture::new();
    let app = tmp.path().join("app");
    fs::create_dir(&app).unwrap();
    common::wal_batch(app.join("db"), "CREATE TABLE data(id);");
    let store = WorldStore::open(tmp.path().join("store")).unwrap();
    let snapshot = store.snap_dir(&app, 0).unwrap();
    let fork = store.fork_world(&snapshot.digest, "deep").unwrap();
    let root = fork.path().to_owned();
    let mut leaf = root.clone();
    for _ in 0..300 {
        leaf.push("d");
        fs::create_dir(&leaf).unwrap();
    }
    for n in 0..513 {
        fs::File::create(leaf.join(n.to_string())).unwrap();
    }
    symlink(&app, leaf.join("outside")).unwrap();
    symlink(&app, root.join("sibling-link")).unwrap();
    let app_mode = app.metadata().unwrap().permissions().mode();
    fs::set_permissions(&leaf, fs::Permissions::from_mode(0o300)).unwrap();
    fs::set_permissions(leaf.parent().unwrap(), fs::Permissions::from_mode(0o000)).unwrap();
    fs::write(root.join("sibling"), "still here").unwrap();
    fork.cleanup().unwrap();
    assert!(!root.try_exists().unwrap());
    assert_eq!(app.metadata().unwrap().permissions().mode(), app_mode);
    store
        .fork_world(&snapshot.digest, "deep")
        .unwrap()
        .cleanup()
        .unwrap();
    assert_eq!(store.snap_dir(&app, 0).unwrap(), snapshot);
}
