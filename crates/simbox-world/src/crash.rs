//! Model possible persistence boundaries from two quiescent observations.
//! This cannot infer the actual syscall or fsync order from final file contents.
//! Each candidate is an independent writable branch for the caller's recovery test.

use std::{
    collections::BTreeSet,
    io::{self, Read},
    path::{Path, PathBuf},
};

use rand::{Rng, SeedableRng, seq::SliceRandom};
use rand_chacha::ChaCha8Rng;
use serde::Serialize;

use crate::{
    WorldFork, WorldStore, invalid,
    world::{Entry, Image},
};

const MAX_PREFIXES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum CrashPrefix {
    Before,
    /// Incomplete WAL frame or a complete frame boundary. SQLite reconstructs shm.
    Wal {
        path: PathBuf,
        bytes: u64,
    },
    /// The new bytes reached a temporary file, but the rename did not persist.
    PendingRename {
        path: PathBuf,
        temp: PathBuf,
    },
    /// A seeded order of top-level replacements. SQLite sidecars stay together.
    Upgrade {
        completed: usize,
    },
    After,
}

pub struct CrashPlan<'a> {
    store: &'a WorldStore,
    before: Image,
    after: Image,
    before_id: String,
    after_id: String,
    groups: Vec<PathBuf>,
    prefixes: Vec<CrashPrefix>,
}

fn group(path: &Path) -> PathBuf {
    let top = path.iter().next().unwrap_or_default().to_string_lossy();
    // A database itself can end with one or more SQLite sidecar suffixes.
    // Keep the whole equivalence class together even if names are ambiguous.
    let mut base = top.as_ref();
    while let Some(stem) = ["-wal", "-shm", "-journal"]
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix))
    {
        base = stem;
    }
    PathBuf::from(base)
}

fn lookup<'a>(image: &'a Image, path: &Path) -> Option<&'a Entry> {
    let entries = &image.manifest.entries;
    entries
        .binary_search_by(|e| e.path.as_path().cmp(path))
        .ok()
        .and_then(|i| entries.get(i))
}

impl<'a> CrashPlan<'a> {
    pub fn capture(
        store: &'a WorldStore,
        path: impl AsRef<Path>,
        epoch_ms: i64,
        seed: u64,
        operation: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Self> {
        let before = store.snap_dir(&path, epoch_ms)?;
        operation()?;
        let after = store.snap_dir(&path, epoch_ms)?;
        Self::between(store, &before.digest, &after.digest, seed)
    }

    pub fn between(
        store: &'a WorldStore,
        before: &str,
        after: &str,
        seed: u64,
    ) -> io::Result<Self> {
        let mut plan = Self {
            store,
            before: store.image(before)?,
            after: store.image(after)?,
            before_id: before.into(),
            after_id: after.into(),
            groups: Vec::new(),
            prefixes: vec![CrashPrefix::Before],
        };
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let mut groups = BTreeSet::new();
        for entry in &plan.before.manifest.entries {
            if lookup(&plan.after, &entry.path) != Some(entry) {
                groups.insert(group(&entry.path));
            }
        }
        for entry in &plan.after.manifest.entries {
            let path = &entry.path;
            if lookup(&plan.before, path) == Some(entry) {
                continue;
            }
            groups.insert(group(path));
            if entry.sha256.is_none() {
                continue;
            }
            let name = path.to_string_lossy();
            if let Some(db) = name.strip_suffix("-wal") {
                wal_prefixes(
                    &plan.before,
                    &plan.after,
                    db,
                    entry,
                    &mut rng,
                    &mut plan.prefixes,
                )?;
            } else if !name.ends_with("-shm")
                && !name.ends_with("-journal")
                && lookup(&plan.after, Path::new(&format!("{name}-wal"))).is_none()
                && path.parent().is_some_and(|parent| {
                    parent.as_os_str().is_empty()
                        || lookup(&plan.before, parent).is_some_and(|e| e.sha256.is_none())
                })
            {
                let temp = path.with_file_name(format!(".simbox-{:016x}.tmp", rng.random::<u64>()));
                if lookup(&plan.before, &temp).is_none() && lookup(&plan.after, &temp).is_none() {
                    plan.prefixes.push(CrashPrefix::PendingRename {
                        path: path.clone(),
                        temp,
                    });
                }
            }
            if plan.prefixes.len() > MAX_PREFIXES {
                return Err(invalid("too many crash prefixes"));
            }
        }
        if groups.len() + plan.prefixes.len() > MAX_PREFIXES {
            return Err(invalid("too many crash prefixes"));
        }
        plan.groups = groups.into_iter().collect();
        plan.groups.shuffle(&mut rng);
        plan.prefixes
            .extend((1..plan.groups.len()).map(|completed| CrashPrefix::Upgrade { completed }));
        plan.prefixes.push(CrashPrefix::After);
        Ok(plan)
    }

    pub fn prefixes(&self) -> &[CrashPrefix] {
        &self.prefixes
    }

    pub fn snapshots(&self) -> (&str, &str) {
        (&self.before_id, &self.after_id)
    }

    pub fn materialize(&self, index: usize, label: &str) -> io::Result<WorldFork> {
        let prefix = self
            .prefixes
            .get(index)
            .ok_or_else(|| invalid("unknown prefix"))?;
        let mut before = self.before.layout();
        let mut after = self.after.layout();
        let (layout, source, id) = match prefix {
            CrashPrefix::Before => (before, &self.before, &self.before_id),
            CrashPrefix::After => (after, &self.after, &self.after_id),
            CrashPrefix::PendingRename { path, temp } => {
                let file = after
                    .remove(path)
                    .ok_or_else(|| invalid("missing replacement"))?;
                before.insert(temp.clone(), file);
                (before, &self.before, &self.before_id)
            }
            CrashPrefix::Wal { path, bytes } => {
                let wal = after.get_mut(path).ok_or_else(|| invalid("missing WAL"))?;
                wal.truncate = Some(*bytes);
                let name = path.to_string_lossy();
                let db = name
                    .strip_suffix("-wal")
                    .ok_or_else(|| invalid("missing WAL suffix"))?;
                let shm = format!("{db}-shm");
                after.remove(Path::new(&shm));
                (after, &self.after, &self.after_id)
            }
            CrashPrefix::Upgrade { completed } => {
                let applied: BTreeSet<_> = self.groups.iter().take(*completed).collect();
                before.retain(|p, _| !applied.contains(&group(p)));
                before.extend(
                    after
                        .into_iter()
                        .filter(|(p, _)| applied.contains(&group(p))),
                );
                (before, &self.before, &self.before_id)
            }
        };
        self.store
            .branch(id, label, source.manifest.epoch_ms, layout)
    }
}

// Only append-compatible WAL generations with an unchanged main database are
// eligible. Never synthesize a truncation that discards a pre-operation commit.
fn wal_prefixes(
    before: &Image,
    after: &Image,
    db: &str,
    wal: &Entry,
    rng: &mut ChaCha8Rng,
    prefixes: &mut Vec<CrashPrefix>,
) -> io::Result<()> {
    let db = Path::new(db);
    let Some(main) = lookup(after, db) else {
        return Ok(());
    };
    if main.sha256.is_none() || lookup(before, db) != Some(main) || wal.size < 32 {
        return Ok(());
    }
    let mut header = [0; 32];
    after.file(&wal.path)?.read_exact(&mut header)?;
    if !matches!(&header[..4], [0x37, 0x7f, 0x06, 0x82 | 0x83]) {
        return Ok(());
    }
    let page = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    if !page.is_power_of_two() || !(512..=65_536).contains(&page) {
        return Ok(());
    }
    let frame = u64::from(page) + 24;
    let mut offset = 32;
    if let Some(old) = lookup(before, &wal.path).filter(|e| e.size > 0) {
        if old.size < 32 || old.size >= wal.size || !(old.size - 32).is_multiple_of(frame) {
            return Ok(());
        }
        let mut left = before.file(&wal.path)?;
        let mut right = after.file(&wal.path)?;
        let mut a = [0; 8192];
        let mut b = [0; 8192];
        let mut remaining = old.size;
        while remaining > 0 {
            let n = remaining.min(8192) as usize;
            left.read_exact(&mut a[..n])?;
            right.read_exact(&mut b[..n])?;
            if a[..n] != b[..n] {
                return Ok(());
            }
            remaining -= n as u64;
        }
        offset = old.size;
    }
    while offset + frame <= wal.size {
        if prefixes.len() + 2 >= MAX_PREFIXES {
            return Err(invalid("too many WAL prefixes"));
        }
        for bytes in [offset, offset + rng.random_range(1..frame)] {
            prefixes.push(CrashPrefix::Wal {
                path: wal.path.clone(),
                bytes,
            });
        }
        offset += frame;
    }
    Ok(())
}
