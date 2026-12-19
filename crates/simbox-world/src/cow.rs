//! Descriptor-relative, no-clobber cloning for Linux and macOS.
//! Source trees must be quiescent. Symlinks and special files are rejected.

use std::{
    ffi::{OsStr, OsString},
    fs::{File, Permissions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
};

use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};
use sha2::{Digest, Sha256};

use crate::{invalid, open_files::OpenFiles};

pub(crate) const MAX_ENTRIES: usize = 100_000;
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);
const DIR: OFlags = READ.union(OFlags::DIRECTORY);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneMethod {
    Reflink,
    Copy,
}

pub(crate) fn directory(path: &Path, create: bool) -> io::Result<File> {
    // Darwin exposes the system temp directories through root-owned aliases.
    // Open their real locations directly so O_NOFOLLOW stays enabled everywhere.
    #[cfg(target_os = "macos")]
    let expanded = ["/tmp", "/var"].into_iter().find_map(|prefix| {
        path.strip_prefix(prefix)
            .ok()
            .map(|tail| PathBuf::from(format!("/private{prefix}")).join(tail))
    });
    #[cfg(target_os = "macos")]
    let path = expanded.as_deref().unwrap_or(path);
    let mut dir = File::open(if path.is_absolute() { "/" } else { "." })?;
    for part in path.components() {
        match part {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(name) => {
                if create {
                    match fs::mkdirat(&dir, name, Mode::RWXU) {
                        Ok(()) => dir.sync_all()?,
                        Err(rustix::io::Errno::EXIST) => (),
                        Err(e) => return Err(e.into()),
                    }
                }
                dir = subdir(&dir, name)?;
            }
            _ => return Err(invalid("use a path without parent components")),
        }
    }
    Ok(dir)
}

pub(crate) fn subdir(dir: &File, name: &OsStr) -> io::Result<File> {
    Ok(fs::openat(dir, name, DIR, Mode::empty())?.into())
}

pub(crate) fn mkdir(dir: &File, name: &OsStr) -> io::Result<File> {
    fs::mkdirat(dir, name, Mode::RWXU)?;
    subdir(dir, name).inspect_err(|_| {
        let _ = fs::unlinkat(dir, name, AtFlags::REMOVEDIR);
    })
}

pub(crate) fn regular(dir: &File, name: &OsStr) -> io::Result<File> {
    open_source(dir, name, &OpenFiles::default())
}

pub(crate) fn open_source(dir: &File, name: &OsStr, protected: &OpenFiles) -> io::Result<File> {
    let prior = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    protected.check(&prior)?;
    if FileType::from_raw_mode(prior.st_mode) != FileType::RegularFile {
        return Err(invalid("expected a regular file"));
    }
    let file: File = fs::openat(dir, name, READ, Mode::empty())?.into();
    let opened = fs::fstat(&file)?;
    if FileType::from_raw_mode(opened.st_mode) != FileType::RegularFile
        || opened.st_dev != prior.st_dev
        || opened.st_ino != prior.st_ino
    {
        return Err(invalid("file changed during open"));
    }
    Ok(file)
}

pub(crate) fn create_file(dir: &File, name: &OsStr) -> io::Result<File> {
    Ok(fs::openat(
        dir,
        name,
        OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::RUSR | Mode::WUSR,
    )?
    .into())
}

pub(crate) fn set_mode(file: &File, mode: u32) -> io::Result<()> {
    file.set_permissions(Permissions::from_mode(mode & 0o777))?;
    file.sync_all()
}

pub(crate) fn names(dir: &File) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in fs::Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            if names.len() == MAX_ENTRIES {
                return Err(invalid("directory exceeds entry limit"));
            }
            names.push(OsStr::from_bytes(name).to_owned());
        }
    }
    names.sort();
    Ok(names)
}

pub(crate) fn kind(dir: &File, name: &OsStr) -> io::Result<FileType> {
    let stat = fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(FileType::from_raw_mode(stat.st_mode))
}

fn unique() -> OsString {
    format!(".simbox-{:032x}", rand::random::<u128>()).into()
}

pub(crate) fn ensure_owned(parent: &File, name: &OsStr, file: &File) -> io::Result<()> {
    let stat = fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let held = file.metadata()?;
    if stat.st_dev as u64 != held.dev() || stat.st_ino as u64 != held.ino() {
        return Err(invalid("directory entry replaced"));
    }
    Ok(())
}

// Keep a handle to the original inode. Cleanup never follows a path supplied by
// the caller or a symlink created by an app running inside a fork.
fn remove_contents(dir: &File, depth: usize) -> io::Result<()> {
    if depth > 260 {
        return Err(invalid("cleanup tree too deep"));
    }
    dir.set_permissions(Permissions::from_mode(0o700))?;
    for name in names(dir)? {
        if kind(dir, &name)? == FileType::Directory {
            let child = subdir(dir, &name)?;
            if child.metadata()?.dev() != dir.metadata()?.dev() {
                return Err(invalid("refusing to clean another filesystem"));
            }
            remove_contents(&child, depth + 1)?;
            ensure_owned(dir, &name, &child)?;
            fs::unlinkat(dir, &name, AtFlags::REMOVEDIR)?;
        } else {
            fs::unlinkat(dir, &name, AtFlags::empty())?;
        }
    }
    Ok(())
}

pub(crate) struct Stage {
    parent: File,
    name: OsString,
    pub dir: File,
    remove: bool,
}

impl Stage {
    pub fn new(parent: &File) -> io::Result<Self> {
        let parent = parent.try_clone()?;
        let name = unique();
        let dir = mkdir(&parent, &name)?;
        Ok(Self {
            parent,
            name,
            dir,
            remove: true,
        })
    }

    pub fn publish(&mut self, name: &OsStr) -> io::Result<()> {
        self.publish_with(name, File::sync_all)
    }

    fn publish_with(
        &mut self,
        name: &OsStr,
        sync_parent: impl FnOnce(&File) -> io::Result<()>,
    ) -> io::Result<()> {
        self.dir.sync_all()?;
        ensure_owned(&self.parent, &self.name, &self.dir)?;
        publish(&self.parent, &self.name, &self.parent, name, true)?;
        self.name = name.into();
        // Keep cleanup armed across parent fsync. A failed publish must not
        // leave an inaccessible fork behind under the requested label.
        sync_parent(&self.parent)?;
        self.remove = false;
        Ok(())
    }

    pub fn cleanup(&mut self) -> io::Result<()> {
        ensure_owned(&self.parent, &self.name, &self.dir)?;
        remove_contents(&self.dir, 0)?;
        ensure_owned(&self.parent, &self.name, &self.dir)?;
        fs::unlinkat(&self.parent, &self.name, AtFlags::REMOVEDIR)?;
        self.remove = false;
        self.parent.sync_all()
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if self.remove {
            let _ = self.cleanup();
        }
    }
}

fn publish(from: &File, old: &OsStr, to: &File, new: &OsStr, directory: bool) -> io::Result<()> {
    use rustix::io::Errno;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    match fs::renameat_with(from, old, to, new, fs::RenameFlags::NOREPLACE) {
        Ok(()) => return Ok(()),
        Err(Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP) => (),
        Err(e) => return Err(e.into()),
    }
    if !directory {
        fs::linkat(from, old, to, new, AtFlags::empty())?;
        return Ok(());
    }
    // A check followed by rename can clobber another publisher's empty
    // directory. A lock cannot exclude non-cooperating writers.
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "filesystem lacks atomic no-replace directory rename",
    ))
}

pub(crate) fn clone_into(
    src: &File,
    dest: &File,
    name: &OsStr,
    accelerate: bool,
) -> io::Result<(File, CloneMethod)> {
    #[cfg(target_os = "macos")]
    if accelerate && fs::fclonefileat(src, dest, name, fs::CloneFlags::NOOWNERCOPY).is_ok() {
        return Ok((regular(dest, name)?, CloneMethod::Reflink));
    }
    let mut out = create_file(dest, name)?;
    #[cfg(target_os = "linux")]
    if accelerate && fs::ioctl_ficlone(&out, src).is_ok() {
        return Ok((out, CloneMethod::Reflink));
    }
    let size = src.metadata()?.len();
    let space = fs::fstatvfs(dest)?;
    if size > space.f_bavail.saturating_mul(space.f_frsize) {
        return Err(io::ErrorKind::StorageFull.into());
    }
    out.set_len(0)?;
    if io::copy(&mut src.take(size.saturating_add(1)), &mut out)? != size {
        return Err(invalid("source changed while copying"));
    }
    Ok((out, CloneMethod::Copy))
}

fn split(path: &Path) -> io::Result<(File, &OsStr)> {
    let name = path
        .file_name()
        .ok_or_else(|| invalid("expected a file name"))?;
    Ok((
        directory(
            path.parent().ok_or_else(|| invalid("missing parent"))?,
            false,
        )?,
        name,
    ))
}

/// Atomically publish a new, independent inode. Existing destinations are errors.
pub fn clone_file_cow(source: impl AsRef<Path>, dest: impl AsRef<Path>) -> io::Result<CloneMethod> {
    let (src_dir, src_name) = split(source.as_ref())?;
    let src = open_source(&src_dir, src_name, &OpenFiles::current()?)?;
    let prior = src.metadata()?;
    let (parent, name) = split(dest.as_ref())?;
    let stage = Stage::new(&parent)?;
    let tmp = OsStr::new("data");
    let (out, method) = clone_into(&src, &stage.dir, tmp, true)?;
    let current = src.metadata()?;
    if prior.len() != current.len()
        || prior.ctime() != current.ctime()
        || prior.ctime_nsec() != current.ctime_nsec()
    {
        return Err(invalid("source changed during clone"));
    }
    set_mode(&out, prior.mode())?;
    stage.dir.sync_all()?;
    ensure_owned(&stage.dir, tmp, &out)?;
    publish(&stage.dir, tmp, &parent, name, false)?;
    parent.sync_all()?;
    Ok(method)
}

pub(crate) fn reject_overlap(a: &Path, b: &Path) -> io::Result<()> {
    let a = a.canonicalize()?;
    let b = b.canonicalize()?;
    if a.starts_with(&b) || b.starts_with(&a) {
        return Err(invalid("source and destination overlap"));
    }
    Ok(())
}

pub(crate) fn hash(file: &File) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut bytes = [0; 64 * 1024];
    let mut reader = file.take(file.metadata()?.len().saturating_add(1));
    loop {
        let n = reader.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        hasher.update(&bytes[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub(crate) fn descend(root: &File, relative: &Path) -> io::Result<File> {
    let mut dir = root.try_clone()?;
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return Err(invalid("expected a relative path"));
        };
        dir = subdir(&dir, name)?;
    }
    Ok(dir)
}

pub(crate) fn parent(root: &File, path: &Path) -> io::Result<File> {
    descend(
        root,
        path.parent()
            .ok_or_else(|| invalid("expected a child path"))?,
    )
}

/// Publish a complete tree, including SQLite journals and sidecars, in one rename.
pub fn clone_tree_cow(source: impl AsRef<Path>, dest: impl AsRef<Path>) -> io::Result<()> {
    let src = directory(source.as_ref(), false)?;
    let (out, name) = split(dest.as_ref())?;
    let target: PathBuf = std::path::absolute(dest.as_ref())?
        .parent()
        .ok_or_else(|| invalid("missing parent"))?
        .canonicalize()?
        .join(name);
    if target.starts_with(source.as_ref().canonicalize()?) {
        return Err(invalid("destination inside source"));
    }
    let mut stage = Stage::new(&out)?;
    let mut budget = MAX_ENTRIES;
    clone_children(&src, &stage.dir, 0, &mut budget, &OpenFiles::current()?)?;
    set_mode(&stage.dir, src.metadata()?.mode())?;
    stage.publish(name)
}

fn clone_children(
    src: &File,
    out: &File,
    depth: usize,
    budget: &mut usize,
    protected: &OpenFiles,
) -> io::Result<()> {
    if depth > 256 {
        return Err(invalid("tree too deep"));
    }
    for name in names(src)? {
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| invalid("tree exceeds entry limit"))?;
        match kind(src, &name)? {
            FileType::Directory => {
                let dir = subdir(src, &name)?;
                let child = mkdir(out, &name)?;
                clone_children(&dir, &child, depth + 1, budget, protected)?;
                set_mode(&child, dir.metadata()?.mode())?;
            }
            FileType::RegularFile => {
                let file = open_source(src, &name, protected)?;
                let (child, _) = clone_into(&file, out, &name, true)?;
                set_mode(&child, file.metadata()?.mode())?;
            }
            _ => return Err(invalid("symlink or special file in tree")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_parent_sync_removes_only_the_just_published_stage() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = directory(tmp.path(), false).unwrap();
        let name = OsStr::new("fork");
        let mut stage = Stage::new(&parent).unwrap();
        let entry = create_file(&stage.dir, "entry".as_ref()).unwrap();
        set_mode(&entry, 0o400).unwrap();
        set_mode(&stage.dir, 0o500).unwrap();
        let error = stage
            .publish_with(name, |_| {
                assert!(tmp.path().join(name).exists());
                Err(io::ErrorKind::StorageFull.into())
            })
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        drop(stage);
        assert!(names(&parent).unwrap().is_empty());
    }

    #[test]
    fn forced_copy_is_independent_even_on_reflink_filesystems() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = directory(tmp.path(), false).unwrap();
        std::fs::write(tmp.path().join("src"), b"prior").unwrap();
        let src = regular(&parent, "src".as_ref()).unwrap();
        let (out, method) = clone_into(&src, &parent, "copy".as_ref(), false).unwrap();
        assert_eq!(method, CloneMethod::Copy);
        assert_eq!(std::fs::read(tmp.path().join("copy")).unwrap(), b"prior");
        out.set_len(1).unwrap();
        assert_eq!(src.metadata().unwrap().len(), 5);
    }
}
