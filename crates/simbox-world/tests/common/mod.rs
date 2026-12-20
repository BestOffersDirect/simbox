use std::{fs, os::unix::fs::PermissionsExt, path::Path};

// Read-only CAS directories deliberately prevent TempDir's default cleanup.
// Restore owner access only within this private test fixture, without following links.
pub struct Fixture(tempfile::TempDir);

impl Fixture {
    pub fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fn writable(path: &Path) -> std::io::Result<()> {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    writable(&entry.path())?;
                }
            }
            Ok(())
        }
        let _ = writable(self.path());
    }
}

// Keep real WAL and shm bytes after closing this process's SQLite handles.
pub fn wal_batch(path: impl AsRef<Path>, sql: &str) {
    use rusqlite::{Connection, config::DbConfig};
    let db = Connection::open(path).unwrap();
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap();
    db.execute_batch(sql).unwrap();
}
