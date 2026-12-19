#![cfg(test)]

mod common;

use std::{collections::BTreeSet, fs, path::Path};

use rusqlite::Connection;
use simbox_world::{CrashPlan, CrashPrefix, WorldStore};

#[test]
fn wal_cuts_keep_intermediate_commits_and_only_discard_the_matching_shm() {
    let tmp = common::Fixture::new();
    let app = tmp.path().join("app");
    let data = app.join("data");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("accounts-shm"), "unrelated").unwrap();
    let db_path = data.join("accounts-wal");
    common::wal_batch(
        &db_path,
        "PRAGMA page_size=512; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE ledger(value INTEGER); INSERT INTO ledger VALUES(1);
         PRAGMA wal_checkpoint(TRUNCATE);",
    );
    let store = WorldStore::open(tmp.path().join("store")).unwrap();
    let plan = CrashPlan::capture(&store, &app, 0, 12, || {
        common::wal_batch(
            &db_path,
            "INSERT INTO ledger VALUES(2);
             BEGIN; INSERT INTO ledger VALUES(3),(4); COMMIT;",
        );
        Ok(())
    })
    .unwrap();

    let mut counts = BTreeSet::new();
    for (index, prefix) in plan.prefixes().iter().enumerate() {
        let fork = plan.materialize(index, "recovery").unwrap();
        let path = fork.path().join("data");
        if let CrashPrefix::Wal { path: wal, .. } = prefix {
            assert_eq!(wal, Path::new("data/accounts-wal-wal"));
            assert!(!path.join("accounts-wal-shm").exists());
        }
        assert_eq!(fs::read(path.join("accounts-shm")).unwrap(), b"unrelated");
        let recovered = Connection::open(path.join("accounts-wal")).unwrap();
        let n: u32 = recovered
            .query_row("SELECT count(*) FROM ledger", [], |row| row.get(0))
            .unwrap();
        counts.insert(n);
        drop(recovered);
        fork.cleanup().unwrap();
    }
    assert_eq!(counts, BTreeSet::from([1, 2, 4]));
}

#[test]
fn interrupted_upgrade_never_separates_new_database_from_its_sidecars() {
    let tmp = common::Fixture::new();
    let app = tmp.path().join("app");
    fs::create_dir(&app).unwrap();
    let store = WorldStore::open(tmp.path().join("store")).unwrap();
    let before = store.snap_dir(&app, 0).unwrap();
    let db_path = app.join("accounts-wal");
    common::wal_batch(
        &db_path,
        "PRAGMA journal_mode=WAL; CREATE TABLE ledger(value INTEGER);",
    );
    fs::write(app.join("config"), "v2").unwrap();
    let after = store.snap_dir(&app, 1).unwrap();
    let plan = CrashPlan::between(&store, &before.digest, &after.digest, 7).unwrap();
    let mut upgrades = 0;
    for (index, prefix) in plan.prefixes().iter().enumerate() {
        if !matches!(prefix, CrashPrefix::Upgrade { .. }) {
            continue;
        }
        upgrades += 1;
        let fork = plan.materialize(index, "upgrade").unwrap();
        let installed = fork.path().join("accounts-wal").exists();
        assert_eq!(fork.path().join("accounts-wal-wal").exists(), installed);
        assert_eq!(fork.path().join("accounts-wal-shm").exists(), installed);
        assert_ne!(fork.path().join("config").exists(), installed);
        fork.cleanup().unwrap();
    }
    assert_eq!(upgrades, 1);
}

#[test]
fn checkpoint_boundary_never_shortens_a_replaced_wal_generation() {
    let tmp = common::Fixture::new();
    let app = tmp.path().join("app");
    fs::create_dir(&app).unwrap();
    let db_path = app.join("ledger.db");
    common::wal_batch(
        &db_path,
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE ledger(value INTEGER); INSERT INTO ledger VALUES(1);",
    );
    let store = WorldStore::open(tmp.path().join("store")).unwrap();
    let plan = CrashPlan::capture(&store, &app, 0, 2, || {
        common::wal_batch(
            &db_path,
            "PRAGMA wal_checkpoint(TRUNCATE);
             INSERT INTO ledger VALUES(2); INSERT INTO ledger VALUES(3);",
        );
        Ok(())
    })
    .unwrap();

    assert!(
        !plan
            .prefixes()
            .iter()
            .any(|p| matches!(p, CrashPrefix::Wal { .. }))
    );
    assert!(plan.materialize(plan.prefixes().len(), "invalid").is_err());
    assert!(!tmp.path().join("store/forks/invalid").exists());
    for (index, prefix) in plan.prefixes().iter().enumerate() {
        let fork = plan.materialize(index, "checkpoint").unwrap();
        let recovered = Connection::open(fork.path().join("ledger.db")).unwrap();
        let rows: u32 = recovered
            .query_row("SELECT count(*) FROM ledger", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, if *prefix == CrashPrefix::After { 3 } else { 1 });
        drop(recovered);
        fork.cleanup().unwrap();
    }
}
