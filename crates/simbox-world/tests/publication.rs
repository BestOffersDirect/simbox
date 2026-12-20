#![cfg(test)]

mod common;

use std::{fs, io::ErrorKind, sync::Barrier, thread};

use rusqlite::Connection;
use simbox_world::WorldStore;

#[test]
fn competing_publishers_leave_one_complete_fork_and_no_staging_directories() {
    let tmp = common::Fixture::new();
    let root = tmp.path().join("store");
    let store = WorldStore::open(&root).unwrap();
    let parents = [1, 2].map(|id| {
        let app = tmp.path().join(format!("app-{id}"));
        fs::create_dir_all(app.join("nested")).unwrap();
        fs::write(app.join("nested/id"), id.to_string()).unwrap();
        common::wal_batch(
            app.join("state.db"),
            &format!("PRAGMA journal_mode=WAL; CREATE TABLE version AS SELECT {id} AS id;"),
        );
        store.snap_dir(app, id).unwrap()
    });

    // Use independent store handles so the two publishers share only the filesystem.
    let peers = [
        WorldStore::open(&root).unwrap(),
        WorldStore::open(&root).unwrap(),
    ];
    let start = Barrier::new(2);
    let results = thread::scope(|scope| {
        let publish = |index: usize| {
            let peer = &peers[index];
            let parent = &parents[index];
            let start = &start;
            scope.spawn(move || {
                start.wait();
                peer.fork_world(&parent.digest, "shared")
            })
        };
        let workers = [publish(0), publish(1)];
        workers.map(|worker| worker.join().unwrap())
    });
    let [first, second] = results;
    let (fork, conflict, parent) = match first {
        Ok(fork) => (fork, second.err().unwrap(), &parents[0]),
        Err(error) => (second.unwrap(), error, &parents[1]),
    };
    assert_eq!(conflict.kind(), ErrorKind::AlreadyExists);
    assert_eq!(fork.parent_digest, parent.digest);
    assert_eq!(fork.epoch_ms, parent.manifest.epoch_ms);
    assert_eq!(
        fs::read_to_string(fork.path().join("nested/id")).unwrap(),
        fork.epoch_ms.to_string()
    );
    let db = Connection::open(fork.path().join("state.db")).unwrap();
    let id: i64 = db
        .query_row("SELECT id FROM version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(id, fork.epoch_ms);
    drop(db);
    fork.cleanup().unwrap();
    assert!(fs::read_dir(root.join("forks")).unwrap().next().is_none());
    for parent in parents {
        assert_eq!(store.inspect(&parent.digest).unwrap(), parent.manifest);
    }
}

#[test]
fn stale_cleanup_cannot_remove_a_republished_label_or_its_moved_predecessor() {
    let tmp = common::Fixture::new();
    let app = tmp.path().join("app");
    fs::create_dir(&app).unwrap();
    let store = WorldStore::open(tmp.path().join("store")).unwrap();
    let snapshot = store.snap_dir(&app, 0).unwrap();
    let first = store.fork_world(&snapshot.digest, "workspace").unwrap();
    // Plain rename can replace an empty directory. Exclusivity must cover it too.
    let duplicate = store.fork_world(&snapshot.digest, "workspace");
    assert_eq!(duplicate.err().unwrap().kind(), ErrorKind::AlreadyExists);
    let moved = tmp.path().join("moved");
    fs::write(first.path().join("name"), "old").unwrap();
    fs::rename(first.path(), &moved).unwrap();
    let next = store.fork_world(&snapshot.digest, "workspace").unwrap();
    fs::write(next.path().join("name"), "new").unwrap();
    assert!(first.cleanup().is_err());
    assert_eq!(fs::read(moved.join("name")).unwrap(), b"old");
    assert_eq!(fs::read(next.path().join("name")).unwrap(), b"new");
    next.cleanup().unwrap();
    assert!(
        fs::read_dir(tmp.path().join("store/forks"))
            .unwrap()
            .next()
            .is_none()
    );
}
