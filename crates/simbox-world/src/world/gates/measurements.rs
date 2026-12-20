//! Ordinary workspace tests run this on each native runner. Use a single
//! stdout write so successful runs also leave evidence in the CI log.
use super::{WorldStore, common, cow, fs, io};
use rand::{RngCore, SeedableRng};
use rand_chacha::ChaCha8Rng;
use std::{cell::Cell, io::Write, os::unix::fs::MetadataExt, path::Path, time::Instant};

#[cfg(target_os = "linux")]
fn filesystem(path: &Path) -> io::Result<String> {
    use nix::sys::statfs::*;
    let id = statfs(path)?.filesystem_type();
    Ok(match id {
        BTRFS_SUPER_MAGIC => "btrfs".into(),
        EXT4_SUPER_MAGIC => "ext".into(),
        TMPFS_MAGIC => "tmpfs".into(),
        _ => format!("{id:?}"),
    })
}

#[cfg(target_os = "macos")]
fn filesystem(path: &Path) -> io::Result<String> {
    Ok(nix::sys::statfs::statfs(path)?
        .filesystem_type_name()
        .into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn filesystem(_: &Path) -> io::Result<String> {
    Ok("unknown".into())
}

#[test]
fn measure_snapshot_and_fork() -> io::Result<()> {
    // Record the actual return value of each transfer. Filesystem type
    // alone cannot tell us whether an attempted clone succeeded.
    thread_local! {
        static TRANSFER: Cell<cow::Transfer> = const { Cell::new(cow::clone_into) };
        static METHODS: Cell<Vec<cow::CloneMethod>> = const { Cell::new(Vec::new()) };
    }
    let mut data = vec![0; 4 * 1024 * 1024];
    ChaCha8Rng::seed_from_u64(91).fill_bytes(&mut data);
    for round in 0..3 {
        for full in [round % 2 == 1, round % 2 == 0] {
            let tmp = common::Fixture::new();
            let app = tmp.path().join("source");
            let root = tmp.path().join("store");
            fs::create_dir(&app)?;
            fs::write(app.join("data"), &data)?;
            let mut store = WorldStore::open(&root)?;
            if full {
                store = store.with_full_copy();
            }
            TRANSFER.set(store.transfer);
            store.transfer = |src, dest, name, accelerate| {
                let result = TRANSFER.get()(src, dest, name, accelerate)?;
                let mut methods = METHODS.take();
                methods.push(result.1);
                METHODS.set(methods);
                Ok(result)
            };
            let start = Instant::now();
            let snapshot = store.snap_dir(&app, 17)?;
            let snap_us = start.elapsed().as_micros();
            let start = Instant::now();
            let fork = store.fork_world(&snapshot.digest, "bench")?;
            let fork_us = start.elapsed().as_micros();
            let methods = METHODS.take();
            assert_eq!(methods.len(), 2);
            if full {
                assert_eq!(methods, [cow::CloneMethod::Copy; 2]);
            }
            let parent = root.join(format!("snapshots/{}.simworld/data/data", snapshot.digest));
            let child = fork.path().join("data");
            assert_ne!(parent.metadata()?.ino(), child.metadata()?.ino());
            assert_eq!(fs::read(&child)?, data);
            fs::write(child, b"changed")?;
            assert_eq!(fs::read(parent)?, data);
            assert_eq!(fs::read(app.join("data"))?, data);
            fork.cleanup()?;
            let report = serde_json::json!({
                "filesystem":filesystem(tmp.path())?, "arch":std::env::consts::ARCH,
                "bytes": data.len(), "round":round, "full_copy":full,
                "snap":format!("{:?}", methods[0]), "snap_us":snap_us,
                "fork":format!("{:?}", methods[1]), "fork_us":fork_us,
                "debug": cfg!(debug_assertions)
            });
            writeln!(io::stdout().lock(), "simbox-world-measure {report}")?;
        }
    }
    Ok(())
}
